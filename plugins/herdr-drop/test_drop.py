"""Small, offline checks. Run python3 -B -m unittest here on Linux."""
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import bridge
import desktop


class DropTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.root = self.home / "DEV"
        self.root.mkdir()
        self.staging = self.home / "downloads"
        self.staging.mkdir()
        roots = patch.object(bridge, "ROOTS", (self.root,))
        roots.start()
        self.addCleanup(roots.stop)
        self.file = self.root / "dowód nr 1.md"
        self.file.write_bytes(b"a\n\x00b\xff" * 28000)

    def transfer(self, path):
        out = io.BytesIO()
        bridge.transfer(bridge.line({"path": path}), out)
        return desktop.read_frame(io.BytesIO(out.getvalue()), self.staging)

    def test_file_uri_and_collision(self):
        data = self.file.read_bytes()
        for i in range(2):
            event, (dest, name, digest) = self.transfer(self.file.as_uri() + "#L7-L9")
            self.assertEqual(event, "file")
            self.assertEqual(dest.name, self.file.name if not i else "dowód nr 1 (1).md")
            self.assertEqual(name, self.file.name)
            self.assertEqual(dest.read_bytes(), data)
            self.assertEqual(digest, hashlib.sha256(data).hexdigest())
            self.assertEqual(dest.stat().st_mode & 0o077, 0)
        self.assertEqual(len(list(self.staging.iterdir())), 2)

    def test_reject_unsafe_paths(self):
        for path in ["/etc/hosts", "http://example.org/a.md", "file://evil" + str(self.file),
                     str(self.root / "../DEV/a.md"), str(self.root / ".config/a.md"),
                     self.root.as_uri() + "/%2E%2E/a.md", self.root.as_uri() + "/a%0Ab.txt",
                     str(self.root / "passwords.txt"), str(self.root / "toKen.json"),
                     str(self.root / "key.pem"), str(self.root / "a\u202e.md")]:
            with self.subTest(path=path), self.assertRaises(ValueError):
                bridge.resolve(path)

    def test_links_fifo_and_size_limit(self):
        link = self.root / "link.md"
        link.symlink_to(self.file)
        folder = self.root / "link"
        folder.symlink_to(self.root)
        fifo = self.root / "pipe.txt"
        os.mkfifo(fifo)
        large = self.root / "large.pdf"
        with large.open("wb") as stream:
            stream.truncate(bridge.LIMIT + 1)
        for path in [link, folder / self.file.name, fifo, large]:
            with self.subTest(path=path):
                self.assertEqual(self.transfer(str(path))[0], "error")
        self.assertEqual(list(self.staging.iterdir()), [])

    def test_reject_invalid_frames(self):
        header = bridge.line({"name": "a.md", "size": 2})
        for payload in [header + b"ab" + bytes(32), header + b"a", header + b"ab",
                        bridge.line({"name": "../x.md", "size": 0}),
                        bridge.line({"name": "x.md", "size": desktop.LIMIT + 1}),
                        bridge.line({"name": "a.sh", "size": 0}),
                        b"x" * desktop.MAX_LINE + b"\n", b'null\n']:
            with self.assertRaises((ValueError, EOFError)):
                desktop.read_frame(io.BytesIO(payload), self.staging)
        self.assertEqual(list(self.staging.iterdir()), [])

    def test_plugin_context(self):
        env = {"HERDR_PLUGIN_CONTEXT_JSON": json.dumps({"selected_text": str(self.file)})}
        with patch.dict(os.environ, env, clear=True):
            self.assertEqual(bridge.plugin_path(), str(self.file))
            os.environ["HERDR_PLUGIN_CLICKED_URL"] = self.file.as_uri()
            self.assertEqual(bridge.plugin_path(), self.file.as_uri())

    def test_clipboard(self):
        a, b = "/home/user/DEV/a b.md", "file:///home/user/MATH-ARCH/b.pdf"
        self.assertEqual(desktop.parse_paths(f"gpu:{a}\r\n{b}\n{a}", "gpu"), [a, b])
        for bad in ["", "hi " + a, "other:" + a, a + "\nhttps://example.org",
                    "\n".join(f"{a}{i}.md" for i in range(11))]:
            with self.assertRaises(ValueError):
                desktop.parse_paths(bad, "gpu")

    def test_fixed_ssh_command(self):
        cmd = desktop.ssh_command("gpu")
        self.assertEqual(cmd[-3:], ["--", "gpu", desktop.REMOTE])
        self.assertIn("-oControlMaster=no", cmd)
        for target in ["-V", "host;exit", "host x", ""]:
            with self.assertRaises(ValueError):
                desktop.ssh_command(target)

    def test_foreground_session(self):
        # Exercise both input channels without touching a running desktop session.
        address = "\0herdr-drop-test-" + self.home.name
        script = f"import bridge; bridge.ADDRESS={address!r}; bridge.serve()"
        with patch.object(bridge, "ADDRESS", address), subprocess.Popen(
            [sys.executable, "-B", "-c", script], cwd=Path(__file__).parent,
            env={"HOME": str(self.home)}, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        ) as proc:
            try:
                self.assertEqual(desktop.read_frame(proc.stdout, self.staging), ("ready", None))
                bridge.send(str(self.file))
                # Finish the socket transfer before requesting more frames on stdin.
                event, (out, _, _) = desktop.read_frame(proc.stdout, self.staging)
                self.assertEqual(event, "file")
                self.assertEqual(out.read_bytes(), self.file.read_bytes())
                requests = bridge.line({"path": "/etc/hosts"}) + bridge.line({"path": str(self.file)})
                data, _ = proc.communicate(requests, timeout=4)
                frames = io.BytesIO(data)
                self.assertEqual(desktop.read_frame(frames, self.staging)[0], "error")
                self.assertEqual(desktop.read_frame(frames, self.staging)[0], "file")
                self.assertEqual(frames.read(), b"")
                self.assertEqual(proc.returncode, 0)
            finally:
                if proc.returncode is None:
                    proc.kill()


if __name__ == "__main__":
    unittest.main()
