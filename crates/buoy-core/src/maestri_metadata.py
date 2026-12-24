"""Read presentation metadata only; never modify Maestri or tmux state."""
import base64
import json
import os
from pathlib import Path
import re
import stat
import sys
import unicodedata

FILE_CAP = 4 * 1024 * 1024
TOTAL_CAP = 16 * 1024 * 1024
WORKSPACE_CAP = 128
NODE_CAP = 10000
RECORD_CAP = 512
OUTPUT_CAP = 128 * 1024
TEXT_CAP = 80
UUID = re.compile(
    r"(?:[0-9a-fA-F]{32}|[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12})"
)


def uuid(value):
    if isinstance(value, str) and UUID.fullmatch(value):
        return value.replace("-", "").lower()
    return None


def clean(value):
    if not isinstance(value, str):
        return ""
    value = "".join(
        " " if unicodedata.category(c) in ("Cc", "Cf", "Cs") else c
        for c in value
    )
    return " ".join(value.split())[:TEXT_CAP]


def read_workspace(path, remaining):
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    fd = os.open(str(path), flags)
    with os.fdopen(fd, "rb") as stream:
        before = os.fstat(stream.fileno())
        limit = min(FILE_CAP, remaining)
        if not stat.S_ISREG(before.st_mode) or before.st_size > limit:
            return None, 0
        raw = stream.read(limit + 1)
        after = os.fstat(stream.fileno())
    if len(raw) > limit or (before.st_size, before.st_mtime_ns) != (
        after.st_size, after.st_mtime_ns
    ):
        return None, len(raw)
    return raw, len(raw)


def collect():
    return collect_full()[0]


def collect_full():
    """(records, ambiguous ids, complete). `complete` is False whenever a cap or an unreadable
    input may have hidden a terminal, so the caller never concludes "not in Maestri" from it."""
    complete = True
    root = Path.home() / ".maestri/workspaces"
    if root.is_symlink() or root.parent.is_symlink() or not root.is_dir():
        return [], [], False
    folders = []
    try:
        with os.scandir(root) as entries:
            for index, entry in enumerate(entries):
                if index >= WORKSPACE_CAP:
                    complete = False
                    break
                if uuid(entry.name) and entry.is_dir(follow_symlinks=False):
                    folders.append(Path(entry.path))
    except OSError:
        return [], [], False
    records = {}
    ambiguous = set()
    total = 0
    visited = 0

    def add(identity, name, workspace, floor):
        nonlocal complete
        identity = uuid(identity)
        if not identity or identity in ambiguous:
            return
        if not name:
            # A real terminal we cannot title must read as unknown, never as absent from Maestri.
            records.pop(identity, None)
            ambiguous.add(identity)
            return
        record = {"id": identity, "name": name, "workspace": workspace, "floor": floor}
        if identity in records and records[identity] != record:
            records.pop(identity)
            ambiguous.add(identity)
        elif len(records) < RECORD_CAP:
            records[identity] = record
        else:
            complete = False

    for folder in sorted(folders):
        if total >= TOTAL_CAP:
            complete = False
            break
        try:
            raw, size = read_workspace(folder / "workspace.json", TOTAL_CAP - total)
        except OSError:
            # Gone between enumeration and reading (FileNotFoundError included): what it held is
            # unknown, so the listing cannot say a terminal is absent.
            complete = False
            continue
        total += size
        if total > TOTAL_CAP:
            complete = False
            break
        if raw is None:
            complete = False
            continue
        try:
            document = json.loads(raw)
        except (ValueError, RecursionError):
            complete = False
            continue
        if not isinstance(document, dict) or document.get("schemaVersion") != 2:
            complete = False
            continue
        if document.get("type") != "workspace":
            complete = False
            continue
        payload = document.get("payload")
        if not isinstance(payload, dict):
            complete = False
            continue
        workspace = clean(payload.get("name")) or "Maestri"
        levels = [("Ground", payload.get("nodes", []))]
        floors = payload.get("floors", [])
        if isinstance(floors, list):
            for floor in floors[:NODE_CAP]:
                if isinstance(floor, dict):
                    levels.append((clean(floor.get("name")) or "Unnamed floor",
                                   floor.get("nodes", [])))
                else:
                    complete = False
        else:
            complete = False
        for floor, nodes in levels:
            if not isinstance(nodes, list):
                # Terminals may hide in what we cannot read.
                complete = False
                continue
            stack = [(node, 0) for node in nodes[:NODE_CAP]]
            while stack and visited < NODE_CAP:
                node, depth = stack.pop()
                visited += 1
                if depth > 64:
                    # Skipped, and a terminal may sit below it.
                    complete = False
                    continue
                if isinstance(node, dict):
                    content = node.get("content")
                    variant = content.get("terminal") if isinstance(content, dict) else None
                    terminal = variant.get("_0") if isinstance(variant, dict) else None
                    if isinstance(terminal, dict):
                        name = clean(terminal.get("name"))
                        add(terminal.get("id"), name, workspace, floor)
                        add(node.get("id"), name, workspace, floor)
                    elif isinstance(content, dict) and "terminal" in content:
                        # A terminal we cannot read is not an absent one.
                        complete = False
                    for value in node.values():
                        if isinstance(value, (dict, list)):
                            stack.append((value, depth + 1))
                elif isinstance(node, list):
                    stack.extend((value, depth + 1) for value in node[:NODE_CAP])
            if stack:
                complete = False
    result = []
    length = 32
    for identity in sorted(records):
        record = records[identity]
        length += len(json.dumps(record, ensure_ascii=False).encode("utf-8")) + 1
        if length > OUTPUT_CAP:
            complete = False
            break
        result.append(record)
    return result, sorted(ambiguous)[:RECORD_CAP], complete and len(ambiguous) <= RECORD_CAP


def main():
    records, ambiguous, complete = collect_full()
    # A readable listing with zero terminals is still a listing: it is what lets the app flag a
    # `maestri-<uuid>` session whose terminal is gone. Without the directory there is no listing.
    if records or complete:
        raw = json.dumps({"version": 1, "terminals": records, "complete": complete,
                          "ambiguous": ambiguous},
                         ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        if len(raw) <= OUTPUT_CAP:
            sys.stdout.write("BUOY_MAESTRI\t" + base64.b64encode(raw).decode("ascii") + "\n")


if __name__ == "__main__":
    main()
