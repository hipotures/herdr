# Herdr Drop

This optional Python plugin provides a GTK window for drag and drop.
For clipboard transfers through an existing Herdr connection, use the
[native file command](../../INSTALL-UPDATE.md#send-a-file-over-an-existing-connection).

Move a file from a Linux Herdr host to a Linux desktop. The desktop window
offers the most recent document as a file on the clipboard. Dragging the
center panel drops the entire list into a browser or another application.
There is no web service, browser extension or automatic submission to a chat.

## Set up the host

This layout expects the checkout at `~/DEV/herdr` on the host. It uses
Herdr 0.9.5 with link handlers and Python 3.9 or later. Run once on the host.

```sh
cd ~/DEV/herdr/plugins/herdr-drop
herdr plugin link "$PWD" --enabled
herdr plugin list --plugin hipotures.drop
```

This links the working directory. Keep it available at that path. No build,
server restart, shell startup change or SSH configuration change is needed.

## Set up the desktop

Use a terminal on the graphical desktop. You need an existing OpenSSH alias
for the server, a working SSH key, system Python 3.9+, PyGObject, GTK 4.8+
and a desktop D-Bus session. On recent Debian or Ubuntu releases the GTK
packages are `python3-gi` and `gir1.2-gtk-4.0`.

```sh
d=$(mktemp -d) &&
scp gpu:DEV/herdr/plugins/herdr-drop/desktop.py "$d/" &&
/usr/bin/python3 "$d/desktop.py" --install --host gpu
```

Replace both occurrences of `gpu` with the SSH alias used by the Herdr machine
if needed. The installer writes `~/.local/bin/herdr-drop` and a user application
launcher. It opens the window immediately. You can append absolute remote paths
to the command to fetch them on first launch. Reopen **Herdr Drop** from your
application menu later. Repeat the install step to update the desktop script
after closing the old window.

## Send files

- In the Codex file preview, press **p** to copy the path. Switch to Herdr
  Drop and press **Ctrl+V** or click **Wklej ścieżkę**. A desktop keyboard shortcut
  for `/home/YOURNAME/.local/bin/herdr-drop --host gpu --paste` combines these
  two steps after copying. On Wayland, allow the window to gain focus.
- In Herdr with mouse capture enabled, **Ctrl+click** an explicit OSC 8
  `file:///home/…` hyperlink to send it directly. Markdown previews handled
  internally by a terminal application may never reach Herdr. Use **p** there.
- From the remote shell, you can also send several documents in one command.

```sh
python3 -IB ~/DEV/herdr/plugins/herdr-drop/bridge.py send \
  "$HOME/MATH-ARCH/notes.md" \
  "$HOME/DEV/project/report.pdf"
```

**One file.** Press **Ctrl+V** in a page accepting pasted files. **Kopiuj
ostatni** restores the latest file to the clipboard.

**Several files.** Check the list and drag the center panel into the page.
Firefox can expose only one file per paste. If the page requires its file
picker, **Folder** opens the local copies. A page may start uploading as soon
as you drop or paste. Choose the destination deliberately.

**Wyczyść** clears the list before starting another batch. Downloaded copies
remain in a private session directory under `Herdr Drop` in your Downloads
folder. Remove them when no longer needed.

## Connection and trust

The window opens one SSH channel, tries to reuse the fork's matching SSH
control socket and never becomes the master. An independent connection
can require a security key touch. If authentication fails, check `ssh gpu`
in a local terminal and use **Połącz ponownie**. Closing the window ends
its own channel. The server-side receiver runs only during this connection.

Use this with a trusted host and account. A process running as the same
remote user can request a transfer while the window is open. The receiver
checks Unix peer credentials. It accepts regular, non-hidden files under
`~/MATH-ARCH` and `~/DEV`, refuses symlink traversal and applies a type
allowlist and a sensitive filename filter. That filter cannot detect
secrets in a document. The desktop reads clipboard text on request only.
Each completed transfer replaces the clipboard with the latest local file.
The application accepts up to ten documents per list and 50 MiB per file.
It verifies a SHA-256 digest before exposing each copy and preserves existing
files on name collisions. One desktop may connect per remote Linux user.

## Check and remove

Run `python3 -B -m unittest -v` in this directory for offline transport
and validation tests. The session test uses a separate socket and temporary
files. For a manual end-to-end check, open Herdr Drop, send a harmless file,
and drag the panel to a local file manager or a test page with a file input.

To disconnect, close the desktop window. To remove the plugin, run
`herdr plugin unlink hipotures.drop` on the host. Remove the desktop script
and `~/.local/share/applications/herdr-drop.desktop` on the desktop.
