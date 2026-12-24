"""Run with python3 -I crates/buoy-core/tests/test_maestri_metadata.py."""
import base64
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

SOURCE = Path(__file__).resolve().parents[1] / "src/maestri_metadata.py"
SPEC = importlib.util.spec_from_file_location("maestri_metadata", SOURCE)
collector = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(collector)
TERMINAL = "AAAAAAAA-1111-2222-3333-BBBBBBBBBBBB"
NODE = "CCCCCCCC-1111-2222-3333-DDDDDDDDDDDD"


def node(name="orch", identity=TERMINAL, node_id=NODE):
    return {"id": node_id, "content": {"terminal": {"_0": {
        "id": identity, "name": name, "prompt": "DO_NOT_TRANSMIT_PROMPT",
    }}}}


def document(nodes=None, floors=None):
    return {"schemaVersion": 2, "type": "workspace", "payload": {
        "name": "Project", "nodes": [node()] if nodes is None else nodes,
        "floors": floors or [], "accounts": "DO_NOT_TRANSMIT_ACCOUNT",
    }}


class MetadataTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.home = Path(self.temp.name)
        self.home_patch = patch.object(collector.Path, "home", return_value=self.home)
        self.home_patch.start()
        self.addCleanup(self.home_patch.stop)
        self.root = self.home / ".maestri/workspaces"
        self.root.mkdir(parents=True)

    def write(self, value, index=1):
        folder = self.root / f"10000000-0000-0000-0000-{index:012d}"
        folder.mkdir(exist_ok=True)
        path = folder / "workspace.json"
        path.write_text(json.dumps(value))
        return path

    def test_ground_and_named_floors_with_both_identity_aliases(self):
        floor_id = "11111111-2222-3333-4444-555555555555"
        self.write(document(floors=[{
            "name": "Jira", "nodes": [node("worker", floor_id, floor_id)],
        }]))
        labels = {item["id"]: item for item in collector.collect()}
        self.assertEqual(len(labels), 3)
        self.assertEqual(labels[TERMINAL.replace("-", "").lower()]["floor"], "Ground")
        self.assertEqual(labels[NODE.replace("-", "").lower()]["name"], "orch")
        self.assertEqual(labels[floor_id.replace("-", "")]["floor"], "Jira")

    def test_reads_nested_nodes_without_exporting_other_data(self):
        self.write(document(nodes=[{"children": [node()]}]))
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            collector.main()
        prefix, encoded = output.getvalue().strip().split("\t")
        self.assertEqual(prefix, "BUOY_MAESTRI")
        decoded = base64.b64decode(encoded)
        data = json.loads(decoded)
        self.assertEqual(len(data["terminals"]), 2)
        self.assertNotIn(b"DO_NOT_TRANSMIT", decoded)
        self.assertEqual(set(data["terminals"][0]), {"id", "name", "workspace", "floor"})

    def test_completeness_and_ambiguity_are_reported(self):
        self.write(document())
        records, ambiguous, complete = collector.collect_full()
        self.assertEqual((len(records), ambiguous, complete), (2, [], True))
        self.write(document(nodes=[node("one"), node("two")]), 2)
        self.assertIn(TERMINAL.replace("-", "").lower(), collector.collect_full()[1])
        with patch.object(collector, "RECORD_CAP", 1):
            self.assertFalse(collector.collect_full()[2])
        broken = self.write(document(), 3)
        broken.write_text("{broken")
        self.assertFalse(collector.collect_full()[2])

    def test_zero_terminals_still_emits_a_complete_empty_frame(self):
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            collector.main()
        prefix, encoded = output.getvalue().strip().split("\t")
        self.assertEqual(prefix, "BUOY_MAESTRI")
        data = json.loads(base64.b64decode(encoded))
        self.assertEqual((data["terminals"], data["complete"], data["ambiguous"]), ([], True, []))

    def test_no_workspaces_directory_emits_nothing(self):
        self.root.rmdir()
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            collector.main()
        self.assertEqual(output.getvalue(), "")

    def test_corrupt_file_does_not_hide_a_healthy_workspace(self):
        path = self.write(document())
        path.write_text("{broken")
        self.write(document(), 2)
        self.assertEqual(len(collector.collect()), 2)

    def test_a_workspace_that_vanishes_before_it_is_read_is_incomplete(self):
        self.write(document())
        # Enumerated as a workspace folder, but its workspace.json is gone by the time it is read.
        (self.root / "10000000-0000-0000-0000-000000000002").mkdir()
        records, ambiguous, complete = collector.collect_full()
        self.assertEqual(len(records), 2)
        self.assertFalse(complete)
        with contextlib.redirect_stdout(io.StringIO()) as output:
            collector.main()
        frame = json.loads(base64.b64decode(output.getvalue().split("\t")[1]))
        self.assertFalse(frame["complete"])

    def test_malformed_nodes_make_the_listing_incomplete(self):
        for bad in (document(nodes="oops"), document(nodes={"a": 1}),
                    document(floors=[{"name": "Jira", "nodes": "oops"}]),
                    document(floors="oops")):
            with self.subTest(bad=bad):
                self.write(bad)
                records, _, complete = collector.collect_full()
                self.assertFalse(complete)
                self.write(document(), 1)

    def test_a_skipped_node_or_terminal_payload_makes_the_listing_incomplete(self):
        deep = node("deep", "EEEEEEEE-1111-2222-3333-FFFFFFFFFFFF", "99999999-1111-2222-3333-FFFFFFFFFFFF")
        for _ in range(70):
            deep = {"child": deep}
        for name, bad in (("too deep", document(nodes=[deep])),
                          ("terminal payload not an object", document(nodes=[{"id": NODE, "content": {"terminal": {"_0": "oops"}}}])),
                          ("terminal variant not an object", document(nodes=[{"id": NODE, "content": {"terminal": "oops"}}]))):
            with self.subTest(name=name):
                self.write(bad)
                self.assertFalse(collector.collect_full()[2])
        self.write(document())
        self.assertTrue(collector.collect_full()[2])

    def test_a_wellformed_workspace_stays_complete(self):
        self.write(document(floors=[{"name": "Jira", "nodes": []}]))
        self.assertTrue(collector.collect_full()[2])

    def test_missing_and_unsupported_metadata_falls_back(self):
        self.assertEqual(collector.collect(), [])
        bad = document()
        bad["schemaVersion"] = 99
        self.write(bad)
        self.assertEqual(collector.collect(), [])

    def test_conflicting_ids_are_omitted(self):
        self.write(document(nodes=[node("one"), node("two")]))
        self.assertEqual(collector.collect(), [])

    def test_duplicate_names_with_different_ids_remain_distinct(self):
        other = "11111111-1111-1111-1111-111111111111"
        self.write(document(nodes=[node(), node("orch", other, other)]))
        self.assertEqual(len(collector.collect()), 3)

    def test_control_characters_and_hostile_text_are_data(self):
        self.write(document(nodes=[node(" worker\t\n<img> $(touch x)\u202e ")]))
        labels = collector.collect()
        self.assertEqual(labels[0]["name"], "worker <img> $(touch x)")
        self.assertFalse(any(ord(c) < 32 for c in labels[0]["name"]))

    def test_blank_and_invalid_ids_are_ignored(self):
        self.write(document(nodes=[node("", "bad", "bad"), node("worker", "bad", "bad")]))
        self.assertEqual(collector.collect(), [])

    def test_unnamed_terminal_is_ambiguous_not_absent(self):
        other = "11111111-1111-1111-1111-111111111111"
        self.write(document(nodes=[node("", TERMINAL, NODE), node("worker", other, other)]))
        records, ambiguous, complete = collector.collect_full()
        self.assertEqual([item["id"] for item in records], [other.replace("-", "")])
        self.assertEqual(ambiguous, sorted([TERMINAL.replace("-", "").lower(), NODE.replace("-", "").lower()]))
        self.assertTrue(complete)

    def test_per_file_and_total_input_caps(self):
        path = self.write(document())
        self.assertEqual(len(collector.collect()), 2)
        with patch.object(collector, "FILE_CAP", path.stat().st_size - 1):
            self.assertEqual(collector.collect(), [])
        with patch.object(collector, "TOTAL_CAP", path.stat().st_size - 1):
            self.assertEqual(collector.collect(), [])

    def test_corrupt_files_consume_the_total_read_budget(self):
        first = self.write(document())
        first.write_bytes(b"{" * 100)
        self.write(document(), 2)
        with patch.object(collector, "TOTAL_CAP", 100):
            self.assertEqual(collector.collect(), [])

    def test_output_and_record_caps(self):
        self.write(document(nodes=[
            node("worker", f"{i:032x}", f"{i:032x}") for i in range(20)
        ]))
        with patch.object(collector, "RECORD_CAP", 2):
            self.assertEqual(len(collector.collect()), 2)
        with patch.object(collector, "OUTPUT_CAP", 10):
            self.assertEqual(collector.collect(), [])

    @unittest.skipUnless(hasattr(os, "symlink"), "symlinks unavailable")
    def test_symlinked_workspace_files_are_not_read(self):
        path = self.write(document())
        outside = self.home / "outside.json"
        path.rename(outside)
        path.symlink_to(outside)
        self.assertEqual(collector.collect(), [])

    @unittest.skipUnless(hasattr(os, "mkfifo"), "FIFO unavailable")
    def test_special_workspace_file_never_blocks(self):
        path = self.write(document())
        path.unlink()
        os.mkfifo(path)
        self.assertEqual(collector.collect(), [])

    def test_unknown_content_and_empty_payload_are_ignored(self):
        self.write({"schemaVersion": 2, "type": "workspace", "payload": []})
        self.write({"schemaVersion": 2, "type": "preferences", "payload": {}}, 2)
        self.assertEqual(collector.collect(), [])


if __name__ == "__main__":
    unittest.main()
