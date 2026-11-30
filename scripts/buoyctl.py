#!/usr/bin/env python3
"""Drive an explicitly enabled Buoy discovery bridge, never terminal sessions."""
import argparse
import json
import os
from pathlib import Path
import socket
import stat
import sys
import time

CAP = 256 * 1024


def validate_endpoint(path):
    parent = path.parent.lstat()
    endpoint = path.lstat()
    if (not stat.S_ISDIR(parent.st_mode) or parent.st_uid != os.geteuid()
            or stat.S_IMODE(parent.st_mode) != 0o700):
        raise ValueError("Unsafe automation socket directory")
    if (not stat.S_ISSOCK(endpoint.st_mode) or endpoint.st_uid != os.geteuid()
            or stat.S_IMODE(endpoint.st_mode) != 0o600):
        raise ValueError("Unsafe automation socket")


def endpoint(explicit=None):
    if explicit:
        path = Path(explicit)
    else:
        root = Path("/tmp") / ("buoy-automation-" + str(os.geteuid()))
        matches = list(root.glob("*.sock"))
        if len(matches) != 1:
            raise ValueError("Expected one enabled Buoy socket; use --socket if there are several")
        path = matches[0]
    validate_endpoint(path)
    return path


def request(path, message):
    validate_endpoint(path)
    payload = json.dumps(message, separators=(",", ":")).encode() + b"\n"
    if len(payload) > 4096:
        raise ValueError("Request is too large")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.settimeout(8)
        connection.connect(str(path))
        connection.sendall(payload)
        data = bytearray()
        while b"\n" not in data:
            block = connection.recv(min(4096, CAP + 1 - len(data)))
            if not block:
                raise ValueError("Bridge closed without a complete response")
            data.extend(block)
            if len(data) > CAP:
                raise ValueError("Bridge response exceeds size limit")
    result = json.loads(bytes(data).split(b"\n", 1)[0])
    if not isinstance(result, dict) or not isinstance(result.get("ok"), bool):
        raise ValueError("Malformed bridge response")
    if result["ok"] and not isinstance(result.get("result"), dict):
        raise ValueError("Successful response is missing its UI snapshot")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket", help="Explicit per-process Unix socket")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("inspect")
    commands.add_parser("open-import")
    kind = commands.add_parser("set-kind")
    kind.add_argument("kind", choices=("local", "remote"))
    host = commands.add_parser("set-host")
    host.add_argument("host")
    discover = commands.add_parser("discover")
    discover.add_argument("--wait", type=float, default=0, metavar="SECONDS",
                          help="Poll the UI until discovery finishes (maximum 60 seconds)")
    args = parser.parse_args()
    path = endpoint(args.socket)
    message = {"command": args.command.replace("-", "_")}
    if args.command == "set-kind":
        message["kind"] = args.kind
    elif args.command == "set-host":
        message["host"] = args.host
    wait = getattr(args, "wait", 0)
    if not 0 <= wait <= 60:
        raise ValueError("--wait must be between 0 and 60")
    result = request(path, message)
    deadline = time.monotonic() + wait
    while (result.get("ok") and result.get("result", {}).get("busy")
           and time.monotonic() < deadline):
        time.sleep(0.2)
        result = request(path, {"command": "inspect"})
    print(json.dumps(result, ensure_ascii=False, indent=2))
    if not result["ok"]:
        return 1
    if wait and result.get("result", {}).get("busy"):
        print("Discovery is still running after the requested wait", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError) as error:
        print("buoyctl: " + str(error), file=sys.stderr)
        sys.exit(1)
