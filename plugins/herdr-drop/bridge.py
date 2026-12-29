#!/usr/bin/env python3
"""GPU end of Herdr Drop. The foreground SSH session owns the receiver."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import selectors
import socket
import stat
import struct
import sys
import unicodedata
from urllib.parse import unquote, urlsplit

LIMIT = 50 * 1024 * 1024
MAX_LINE = 8192
ROOTS = (Path.home() / "MATH-ARCH", Path.home() / "DEV")
TYPES = set("md txt pdf tex bib csv tsv png jpg jpeg webp json jsonl py rs lean ipynb toml zip".split())
ADDRESS = "\0herdr-drop-v1-" + str(os.getuid())


def resolve(raw):
    if not isinstance(raw, str) or not raw or len(raw) > 4096:
        raise ValueError("Select one absolute file path.")
    if any(unicodedata.category(c) in ("Cc", "Cf", "Cs") for c in raw):
        raise ValueError("Control characters in path.")
    if raw.startswith("file:"):
        url = urlsplit(raw)
        if url.netloc not in ("", "localhost") or url.query or (
                url.fragment and not re.fullmatch(r"L\d+(-L?\d+)?", url.fragment)):
            raise ValueError("Only local file URLs are accepted.")
        raw = unquote(url.path, errors="strict")
    if any(unicodedata.category(c) in ("Cc", "Cf", "Cs") for c in raw):
        raise ValueError("Control characters in decoded path.")
    path = Path(raw)
    root = next((base for base in ROOTS if path.is_relative_to(base)), None)
    if root is None or any(p.startswith(".") for p in path.parts):
        raise ValueError("Only non-hidden files in ~/MATH-ARCH and ~/DEV are allowed.")
    if path.suffix[1:].lower() not in TYPES:
        raise ValueError("Unsupported file extension.")
    if re.search(r"(^|[._-])(secrets?|credentials?|tokens?|passwords?|private[_-]?key)([._-]|$)",
                 path.name, re.I):
        raise ValueError("Sensitive filename.")
    return root, path


@contextlib.contextmanager
def document(raw):
    root, path = resolve(raw)
    # Open components relative to their parent so swapping in a symlink fails.
    flags = os.O_DIRECTORY | os.O_RDONLY | os.O_NOFOLLOW
    directory = os.open(root, flags)
    try:
        for part in path.relative_to(root).parts[:-1]:
            child = os.open(part, flags, dir_fd=directory)
            os.close(directory)
            directory = child
        fd = os.open(path.name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW, dir_fd=directory)
    finally:
        os.close(directory)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise ValueError("Select a regular file.")
        if info.st_size > LIMIT:
            raise ValueError("File exceeds 50 MiB.")
        yield path.name, stream, info.st_size


def line(message):
    data = json.dumps(message, ensure_ascii=False).encode() + b"\n"
    if len(data) > MAX_LINE:
        raise ValueError("Request too long.")
    return data


def send(raw):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(4)
        try:
            client.connect(ADDRESS)
        except ConnectionRefusedError:
            raise SystemExit("Open Herdr Drop on the desktop first.")
        if peer(client) != os.getuid():
            raise PermissionError("Unexpected receiver.")
        client.sendall(line({"path": raw}))
        client.shutdown(socket.SHUT_WR)
        if client.recv(1) != b"1":
            raise RuntimeError("The desktop bridge did not accept the request.")


def peer(sock):
    return struct.unpack("3i", sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[1]


def transfer(data, out):
    with contextlib.ExitStack() as stack:
        try:
            req = json.loads(data)
            if not isinstance(req, dict):
                raise ValueError("Expected a file request.")
            name, src, size = stack.enter_context(document(req.get("path")))
        except (ValueError, OSError) as exc:
            msg = exc.strerror if isinstance(exc, OSError) else str(exc)
            out.write(line({"error": msg or "Could not read the file."}))
            out.flush()
            return
        # A partial frame must close the stream, never start another header.
        out.write(line({"name": name, "size": size}))
        digest = hashlib.sha256()
        left = size
        while left:
            chunk = src.read(min(left, 131072))
            if not chunk:
                raise EOFError("File truncated while reading.")
            out.write(chunk)
            digest.update(chunk)
            left -= len(chunk)
        out.write(digest.digest())
    out.flush()


def serve():
    out = sys.stdout.buffer
    with socket.socket(socket.AF_UNIX) as server, selectors.DefaultSelector() as sel:
        try:
            server.bind(ADDRESS)
        except OSError:
            raise SystemExit("Another Herdr Drop session is connected on this host.")
        server.listen(10)
        sel.register(server, selectors.EVENT_READ)
        sel.register(sys.stdin, selectors.EVENT_READ)
        out.write(line({"ready": 1}))
        out.flush()
        buffer = b""
        while True:
            for key, _ in sel.select():
                if key.fileobj is sys.stdin:
                    part = os.read(0, MAX_LINE)
                    if not part:
                        return
                    buffer += part
                    while b"\n" in buffer:
                        data, buffer = buffer.split(b"\n", 1)
                        if len(data) > MAX_LINE:
                            raise ValueError("Request too long.")
                        transfer(data, out)
                    if len(buffer) > MAX_LINE:
                        raise ValueError("Request too long.")
                else:
                    conn, _ = server.accept()
                    with conn:
                        if peer(conn) != os.getuid():
                            continue
                        conn.settimeout(2)
                        try:
                            with conn.makefile("rb") as stream:
                                data = stream.readline(MAX_LINE + 1)
                            if not data.endswith(b"\n") or len(data) > MAX_LINE:
                                continue
                            conn.sendall(b"1")
                        except OSError:
                            continue
                    transfer(data, out)


def plugin_path():
    value = os.environ.get("HERDR_PLUGIN_CLICKED_URL")
    if not value:
        ctx = json.loads(os.environ.get("HERDR_PLUGIN_CONTEXT_JSON", "{}"))
        value = ctx.get("clicked_url") or ctx.get("selected_text")
    if not value:
        raise SystemExit("Ctrl-click a file link or select the absolute file path.")
    return value.strip()


if __name__ == "__main__":
    try:
        if sys.argv[1:] == ["stream"]:
            serve()
        elif sys.argv[1:2] == ["send"]:
            for arg in (sys.argv[2:] or [plugin_path()]):
                send(arg)
        else:
            raise SystemExit("Usage: bridge.py send [PATH ...] | stream")
    except (OSError, EOFError, ValueError, RuntimeError) as error:
        raise SystemExit(str(error))
