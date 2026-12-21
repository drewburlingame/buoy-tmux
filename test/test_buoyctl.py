import importlib.util
import json
import os
from pathlib import Path
import socket
import tempfile
import threading
import unittest
from unittest.mock import patch

SOURCE = Path(__file__).resolve().parents[1] / "scripts/buoyctl.py"
SPEC = importlib.util.spec_from_file_location("buoyctl", SOURCE)
client = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(client)


class ClientTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="bc", dir="/tmp")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.path = self.root / "test.sock"
        self.server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.server.bind(str(self.path))
        self.server.listen(1)
        self.addCleanup(self.server.close)
        self.path.chmod(0o600)

    def respond(self, data):
        received = []

        def run():
            connection, _ = self.server.accept()
            with connection:
                received.append(connection.recv(4096))
                try:
                    connection.sendall(data)
                except OSError:
                    pass

        thread = threading.Thread(target=run, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 2)
        return received

    def test_round_trip(self):
        received = self.respond(b'{"ok":true,"result":{"sessions":[]}}\n')
        result = client.request(self.path, {"command": "inspect"})
        self.assertEqual(result, {"ok": True, "result": {"sessions": []}})
        self.assertEqual(json.loads(received[0]), {"command": "inspect"})

    def test_permissions_and_identity_are_checked(self):
        client.validate_endpoint(self.path)
        self.root.chmod(0o755)
        with self.assertRaisesRegex(ValueError, "directory"):
            client.validate_endpoint(self.path)
        self.root.chmod(0o700)
        self.path.chmod(0o644)
        with self.assertRaisesRegex(ValueError, "socket"):
            client.validate_endpoint(self.path)
        self.path.chmod(0o600)
        with patch.object(client.os, "geteuid", return_value=os.geteuid() + 1):
            with self.assertRaises(ValueError):
                client.validate_endpoint(self.path)

    def test_symlink_and_regular_file_are_refused(self):
        alias = self.root / "alias.sock"
        alias.symlink_to(self.path)
        with self.assertRaises(ValueError):
            client.validate_endpoint(alias)
        regular = self.root / "file.sock"
        regular.write_text("not a socket")
        regular.chmod(0o600)
        with self.assertRaises(ValueError):
            client.validate_endpoint(regular)

    def test_malformed_reply(self):
        self.respond(b'{"ok":true,"result":null}\n')
        with self.assertRaisesRegex(ValueError, "snapshot"):
            client.request(self.path, {"command": "inspect"})

    def test_non_json_reply(self):
        self.respond(b"not json\n")
        with self.assertRaises(ValueError):
            client.request(self.path, {"command": "inspect"})

    def test_oversized_reply(self):
        self.respond(b"x" * (client.CAP + 1) + b"\n")
        with self.assertRaisesRegex(ValueError, "size limit"):
            client.request(self.path, {"command": "inspect"})

    def test_oversized_request_never_connects(self):
        with self.assertRaisesRegex(ValueError, "Request is too large"):
            client.request(self.path, {"command": "set_host", "host": "x" * 5000})


if __name__ == "__main__":
    unittest.main()
