#!/usr/bin/python3 -I
"""Herdr Drop for Linux. Only this file goes on the desktop."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import threading
import unicodedata

MAX_FILES = 10
LIMIT = 50 * 1024 * 1024
MAX_LINE = 8192
REMOTE = "python3 -IB ~/DEV/herdr/plugins/herdr-drop/bridge.py stream"
EXTENSIONS = set("md txt pdf tex bib csv tsv png jpg jpeg webp json jsonl py rs lean ipynb toml zip".split())


def ssh_command(target):
    if not re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.@-]*", target):
        raise ValueError("Use an SSH host alias such as gpu.")
    # This process may join a master, but must never become one for other clients.
    cmd = ["ssh", "-T", "-oBatchMode=yes", "-oControlMaster=no", "-oConnectTimeout=10",
           "-oServerAliveInterval=20", "-oServerAliveCountMax=3",
           "-oClearAllForwardings=yes", "-oForwardAgent=no"]
    # Herdr 0.9.5, src/platform/unix_common.rs shared_ssh_control_path().
    # OpenSSH expands %C using the destination resolved by the user's config.
    folder = Path("/tmp") / f"hssh-{os.geteuid()}"
    config_dir = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
    cfg = Path(os.environ.get("HERDR_CONFIG_PATH") or config_dir / "herdr/config.toml")
    try:
        info = folder.lstat()
    except FileNotFoundError:
        info = None
    if (info and stat.S_ISDIR(info.st_mode) and info.st_uid == os.geteuid()
            and info.st_mode & 0o077 == 0):
        key = hashlib.sha256(os.fsencode(cfg.absolute()) + b"\0" + target.encode()).hexdigest()[:24]
        if any(folder.glob(key + "-*")):
            cmd += ["-S", str(folder / (key + "-%C"))]
    return cmd + ["--", target, REMOTE]


def read_frame(stream, staging):
    line = stream.readline(MAX_LINE + 1)
    if not line:
        raise EOFError("SSH disconnected.")
    if len(line) > MAX_LINE or not line.endswith(b"\n"):
        raise ValueError("Invalid Herdr Drop header.")
    msg = json.loads(line)
    if not isinstance(msg, dict):
        raise ValueError("Invalid Herdr Drop message.")
    if msg == {"ready": 1}:
        return "ready", None
    if isinstance(msg.get("error"), str):
        return "error", msg["error"][:220]
    name, size = msg.get("name"), msg.get("size")
    if (not isinstance(name, str) or name.startswith(".") or "/" in name or "\\" in name
            or any(unicodedata.category(c) in ("Cc", "Cf", "Cs") for c in name)
            or len(os.fsencode(name)) > 255 or Path(name).suffix[1:].lower() not in EXTENSIONS
            or type(size) is not int or not 0 <= size <= LIMIT):
        raise ValueError("Unsafe file name or size.")
    with tempfile.NamedTemporaryFile(dir=staging, prefix=".incoming-") as dest:
        staged = Path(dest.name)
        digest = hashlib.sha256()
        left = size
        while left:
            data = stream.read(min(left, 131072))
            if not data:
                raise EOFError("Transfer interrupted.")
            dest.write(data)
            digest.update(data)
            left -= len(data)
        if stream.read(32) != digest.digest():
            raise ValueError("Incomplete file or SHA-256 mismatch.")
        dest.flush()
        # Publish only verified files. Never overwrite an earlier download.
        original = staging / name
        for i in range(1000):
            final = original if i == 0 else original.with_name(
                f"{original.stem} ({i}){original.suffix}")
            try:
                os.link(staged, final)
                return "file", (final, name, digest.hexdigest())
            except FileExistsError:
                continue
        raise ValueError("Too many files with the same name.")


def parse_paths(text, host):
    paths = []
    if not text or len(text) > MAX_FILES * 4097:
        raise ValueError("Copy one to ten paths, one per line.")
    for line in (text or "").splitlines():
        path = line.strip()
        if path.startswith(host + ":"):
            path = path[len(host) + 1:]
        if not path:
            continue
        if not re.match(r"^(?:file://(?:localhost)?)?/home/[^/]+/(?:DEV|MATH-ARCH)/", path):
            raise ValueError("Copy an absolute path from ~/MATH-ARCH or ~/DEV on the server.")
        if len(path.encode()) > 4096:
            raise ValueError("Path too long.")
        if path not in paths:
            paths.append(path)
    if not 1 <= len(paths) <= MAX_FILES:
        raise ValueError("Copy one to ten paths, one per line.")
    return paths


def install(target):
    ssh_command(target)
    dest = Path.home() / ".local/bin/herdr-drop"
    launcher = Path.home() / ".local/share/applications/herdr-drop.desktop"
    for path in (dest, launcher):
        path.parent.mkdir(parents=True, exist_ok=True)
        if path.is_symlink() or (path.exists() and "Herdr Drop" not in path.read_text()[:250]):
            raise ValueError(f"Unrelated file already exists at {path}")
    if Path(__file__).resolve() != dest:
        shutil.copyfile(__file__, dest)
    dest.chmod(0o755)
    launcher.write_text("[Desktop Entry]\nType=Application\nName=Herdr Drop\n"
                        f'Exec="{dest}" --host {target}\nIcon=folder-download\n'
                        "Terminal=false\nCategories=Utility;Network;\nActions=Paste;\n\n"
                        "[Desktop Action Paste]\nName=Pobierz ścieżkę ze schowka\n"
                        f'Exec="{dest}" --host {target} --paste\n')
    print(f"Installed {dest}. Launch Herdr Drop from Applications.")


def init_gtk():
    global Gdk, Gio, GLib, Gtk, Pango
    try:
        import gi
        gi.require_version("Gtk", "4.0")
        gi.require_version("Gdk", "4.0")
        from gi.repository import Gdk, Gio, GLib, Gtk, Pango
        if Gtk.get_minor_version() < 8:
            raise ValueError("GTK 4.8 or later is required.")
    except (ImportError, ValueError) as err:
        raise SystemExit(f"{err}\nOn Ubuntu/Debian install python3-gi and gir1.2-gtk-4.0 (GTK 4.8+).")
    if Gdk.Display.get_default() is None:
        raise SystemExit("Open this program on your Linux desktop, outside SSH.")


def provider(files):
    uris = [p.as_uri() for p in files]
    typed = Gdk.FileList.new_from_array([Gio.File.new_for_path(str(p)) for p in files])
    return Gdk.ContentProvider.new_union([
        Gdk.ContentProvider.new_for_value(typed),
        Gdk.ContentProvider.new_for_bytes("text/uri-list", GLib.Bytes.new(
            ("\r\n".join(uris) + "\r\n").encode())),
        Gdk.ContentProvider.new_for_bytes("x-special/gnome-copied-files", GLib.Bytes.new(
            ("copy\n" + "\n".join(uris)).encode())),
    ])


class Window:
    def __init__(self, app, host):
        self.host = host
        self.proc = None
        self.connected = False
        self.pending = []
        self.files = {}
        self.paste_on_focus = False
        # A visible, private subfolder works with packaged browsers and file choosers.
        base = GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_DOWNLOAD)
        parent = Path(base or Path.home() / "Downloads") / "Herdr Drop"
        parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        if parent.is_symlink() or parent.stat().st_uid != os.getuid():
            raise ValueError("Unsafe download directory.")
        self.staging = Path(tempfile.mkdtemp(prefix=host + "-", dir=parent))

        self.win = Gtk.ApplicationWindow(application=app, title=f"Herdr Drop  ·  {host}")
        self.win.set_default_size(448, 250)
        self.win.connect("close-request", self.close)
        self.win.connect("notify::is-active", self.on_focus)
        layout = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
        for side in ("top", "bottom", "start", "end"):
            getattr(layout, "set_margin_" + side)(16)
        self.win.set_child(layout)
        self.status = Gtk.Label(xalign=0, wrap=True, wrap_mode=Pango.WrapMode.WORD_CHAR,
                                max_width_chars=52)
        layout.append(self.status)
        panel = Gtk.Frame(vexpand=True)
        layout.append(panel)
        inner = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        inner.set_margin_top(16)
        inner.set_margin_bottom(16)
        panel.set_child(inner)
        self.title = Gtk.Label()
        self.title.add_css_class("title-3")
        inner.append(self.title)
        self.list = Gtk.Label(ellipsize=Pango.EllipsizeMode.MIDDLE, max_width_chars=49)
        inner.append(self.list)
        self.drag = Gtk.DragSource(actions=Gdk.DragAction.COPY)
        self.drag.connect("prepare", lambda *_: provider(self.files.values()) if self.files else None)
        panel.add_controller(self.drag)
        self.panel = panel
        buttons = Gtk.Box(spacing=6)
        layout.append(buttons)
        for text, action in [("Wklej ścieżkę", self.paste), ("Kopiuj ostatni", self.copy),
                             ("Folder", self.folder), ("Wyczyść", self.clear)]:
            button = Gtk.Button(label=text, hexpand=True)
            button.connect("clicked", action)
            if action == self.paste:
                button.add_css_class("suggested-action")
            buttons.append(button)
        self.retry = Gtk.Button(label="Połącz ponownie")
        self.retry.connect("clicked", self.connect)
        layout.append(self.retry)
        self.clear()
        self.connect()

    def connect(self, *_):
        if self.proc is not None:
            return
        self.retry.set_visible(False)
        self.status.set_text("Łączenie przez SSH…")
        try:
            self.proc = subprocess.Popen(ssh_command(self.host), stdin=subprocess.PIPE,
                                         stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        except OSError as err:
            self.status.set_text(str(err))
            self.retry.set_visible(True)
            return
        threading.Thread(target=self.receive, args=(self.proc,), daemon=True).start()

    def receive(self, proc):
        try:
            while True:
                event, value = read_frame(proc.stdout, self.staging)
                GLib.idle_add(self.event, event, value)
        except (OSError, EOFError, ValueError) as exc:
            proc.terminate()
            _, stderr = proc.communicate()
            reason = stderr.decode(errors="replace").strip()[-320:] or str(exc)
            GLib.idle_add(self.event, "disconnected", reason)

    def event(self, event, value):
        if event == "disconnected":
            self.proc = None
            self.connected = False
            self.pending.clear()
            self.status.set_text(value)
            self.retry.set_visible(True)
        elif event == "ready":
            self.connected = True
            self.status.set_text(f"Połączono z {self.host}  ·  Ctrl+V w tym oknie")
            if self.pending:
                self.ask(self.pending)
                self.pending = []
        elif event == "error":
            self.status.set_text(value)
        else:
            path, name, digest = value
            key = (name, digest)
            if key in self.files and self.files[key].is_file():
                path.unlink()
                self.files[key] = self.files.pop(key)
            elif key not in self.files and len(self.files) >= MAX_FILES:
                path.unlink()
                self.status.set_text("Limit 10 plików. Wyczyść listę i spróbuj ponownie.")
                return
            else:
                self.files[key] = path
            self.title.set_text("Przeciągnij do czatu" if len(self.files) == 1
                                else f"Przeciągnij wszystkie do czatu ({len(self.files)})")
            self.list.set_text("\n".join(p.name for p in self.files.values()))
            self.list.set_tooltip_text(self.list.get_text())
            self.panel.set_cursor_from_name("grab")
            self.win.present()
            self.copy()

    def ask(self, paths):
        if not self.connected:
            self.pending = list(dict.fromkeys(self.pending + paths))[:MAX_FILES]
            self.connect()
            return
        try:
            for path in paths:
                self.proc.stdin.write(json.dumps({"path": path}, ensure_ascii=False).encode() + b"\n")
            self.proc.stdin.flush()
            self.status.set_text("Pobieranie…")
        except (OSError, ValueError) as err:
            self.status.set_text(str(err))

    def on_focus(self, *_):
        if self.paste_on_focus and self.win.is_active():
            self.paste()

    def paste(self, *_):
        # On Wayland a newly opened window receives the clipboard on focus.
        self.paste_on_focus = not self.win.is_active()
        if self.paste_on_focus:
            self.status.set_text("Aktywuj okno, aby wkleić ścieżkę.")
            return

        def read(clipboard, result):
            try:
                self.ask(parse_paths(clipboard.read_text_finish(result), self.host))
            except (ValueError, GLib.Error) as err:
                self.status.set_text(str(err))
        self.win.get_clipboard().read_text_async(None, read)

    def copy(self, *_):
        if self.files:
            # Firefox can expose just one pasted file. Dragging sends the entire list.
            last = next(reversed(self.files.values()))
            ok = self.win.get_clipboard().set_content(provider([last]))
            self.status.set_text(f"W schowku  ·  {last.name}" if ok
                                 else "Schowek niedostępny. Przeciągnij pliki do czatu.")

    def folder(self, *_):
        Gio.AppInfo.launch_default_for_uri(self.staging.as_uri(), None)

    def clear(self, *_):
        if self.files and self.win.get_clipboard().is_local():
            self.win.get_clipboard().set_content(None)
        self.files.clear()
        self.title.set_text("Pliki z Herdr")
        self.list.set_text("Ctrl+klik w link terminala lub wklej ścieżkę")
        self.list.set_tooltip_text(None)
        self.panel.set_cursor_from_name("default")
        if self.connected:
            self.status.set_text(f"Połączono z {self.host}  ·  Ctrl+V w tym oknie")

    def close(self, *_):
        if self.proc:
            self.proc.terminate()
        if not any(self.staging.iterdir()):
            self.staging.rmdir()
        return False


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="gpu", help="SSH alias used by the Herdr machine")
    parser.add_argument("--install", action="store_true", help="install per-user launcher and start")
    parser.add_argument("--paste", action="store_true", help="fetch the copied path on activation")
    parser.add_argument("paths", nargs="*", help="absolute file paths on the server")
    args = parser.parse_args()
    ssh_command(args.host)
    init_gtk()
    if args.install:
        install(args.host)
    GLib.set_application_name("Herdr Drop")
    app = Gtk.Application(application_id="io.hipotures.HerdrDrop.h" +
                          hashlib.sha256(args.host.encode()).hexdigest()[:12],
                          flags=Gio.ApplicationFlags.HANDLES_COMMAND_LINE)
    action = Gio.SimpleAction.new("paste", None)
    action.connect("activate", lambda *_: app.ui.paste())
    app.add_action(action)
    app.set_accels_for_action("app.paste", ["<Control>v"])

    def activate(application, command):
        if not hasattr(application, "ui"):
            application.ui = Window(application, args.host)
        application.ui.win.present()
        extra = command.get_arguments()[1:]
        if extra == ["--paste"]:
            application.ui.paste()
        elif extra:
            try:
                application.ui.ask(parse_paths("\n".join(extra), args.host))
            except ValueError as err:
                application.ui.status.set_text(str(err))
        return 0
    app.connect("command-line", activate)
    return app.run([sys.argv[0]] + (["--paste"] if args.paste else args.paths))


if __name__ == "__main__":
    sys.exit(main())
