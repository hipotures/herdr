# Install and update the patched Herdr build

This fork builds a custom Linux x86-64 binary. Use the archive built from this
checkout to keep its patches. `herdr update` and `herdr update --handoff`
download official releases and can replace the patched binary. Changing the
update channel can also install an official binary.

## Which branch should I use?

Build and update from **`master`**. This fork keeps its tested changes together
there. Start new work from `master` and merge it back after verification.

| Branch | Purpose |
| --- | --- |
| `master` | Integrated build, including the earlier fork patches and file transfers |
| `fork/improvements` | Historical checkpoint before file transfers |
| `feat/herdr-drop` | File transfer checkpoint for comparisons before performance changes |
| `perf/herdr-runtime` | Runtime optimizations integrated into master |
| `feat/herdr-files` | Two-panel file browser, clipboard and saved machine expansion state |

Switching branches does not update a running server.

## Browse and paste files between panes

Update the Linux desktop client and both participating Herdr servers. Right-click
a pane and choose **Files…** or press the Herdr prefix followed by F2. Use F7
or click a directory panel header to select a connected machine. Tab switches
panels. Shift+Enter adds a file reference to the path history.
Files stays inside the pane where you opened it. Click another pane, tab,
machine or agent and return to resume browsing. Prefix followed by z toggles
pane zoom. Esc closes Files. Opening Files in a different pane replaces the
previous browser in this client.

In the destination pane, use **Clipboard ▶** or prefix followed by F3 and
pick one of the five recent items. Pasting transfers the file if needed, verifies
it and inserts the path without pressing Enter. The receiving agent must support
file paths. F5 copies the selection to the opposite panel.
Read the [file browser instructions](docs/next/website/src/content/docs/connecting-machines.mdx#switch-between-machines)
for limits. This workflow leaves the desktop clipboard unchanged.

Inside Files, **F2 Clipboard** shows the **📋** queue in the active panel.
Press F2 again to return to the same folder and selection. The queue holds
desktop copies of files and is separate from the five recent paths.

Mark files in either panel with Insert, Space or the right mouse button.
Insert advances the cursor. Yellow rows are marked. Without marks,
the command uses the file under the cursor. On the current page, use
`+` to mark all eligible files, `-` to clear marks, and `*` to invert them.
Changing directory or reloading a listing clears its marks.

| Key | Action |
| --- | --- |
| F5 Copy | Copy to the opposite panel. Copying into 📋 takes a private desktop snapshot. Copying out keeps the entry. |
| F6 Move | Save each selected 📋 file to the opposite directory. Remove its entry only after a confirmed save. |
| F7 Machine | Choose a machine for this panel. |
| F8 Delete or Del | Forget the selected 📋 entries immediately. Disk files and the system clipboard stay intact. |

Identical names get receipt numbers in the menu and in Files. A larger
number means a later arrival. These labels do not change filenames.
F5 and F6 first confirm the selection, byte count and target. Press Enter to
start or Esc to cancel. On a name conflict, compare both versions. Choose
Yes to replace this file or No (default) to skip. All and None apply the
same choice to the remaining conflicts in this batch. Abort stops the batch.
Skipped and unfinished files stay marked. A failed transfer stops the batch.
The destination must run an updated Herdr for conflict handling. Older
servers refuse to replace files. These operations leave the system clipboard alone.

Local starts expanded and saved SSH machines start collapsed. The desktop
client remembers each row you manually expand or collapse across reattaches.

## Open GNU Midnight Commander in a pane

Right-click the pane and choose **MC**. The Linux client runs the desktop's
installed `mc` in a private terminal inside that pane. The left side opens the
Herdr clipboard and the right side opens your desktop home directory. The
agent keeps running underneath. You can use other panes, tabs and machines.
Use F10 to quit MC and return to the original terminal. Finish any transfers
before detaching the desktop client or closing its pane.

Hold Alt to show the Herdr shortcuts on the bottom row. F12 toggles the
same strip on terminals that do not report separate Alt presses. Choose
a location for the active side with the mouse, a number or F1–F3.

| Shortcut | Directory |
| --- | --- |
| 1 Clipboard | Shared Herdr history at `herdr://clipboard` |
| 2 Local | Desktop home directory |
| 3 Server | Remote home directory on the clicked pane's SSH machine |

Server uses the desktop machine label in the MC path. For example, a
machine named `gpum` with SSH login `user` opens at `sh://gpum/home/user`.
Spaces become hyphens. Reopen MC after renaming a machine. If you still see
`sh://herdr-server`, save any queued files and quit MC. Install the desktop
package, detach and start the updated desktop client. Each new MC
starts with the standard Linux home path (`/home/<login>` or `/root` for
root), independently of the shell's working directory.

The shortcuts use MC's standard directory hotlist and mouse support.
Use `Ctrl+\` to select an entry manually if the hotlist is clipped or you
customized your keymap. Server uses MC's shell VFS through a new channel on
Herdr's existing OpenSSH master. Keep `remote.manage_ssh_config` enabled.
If the socket is gone, Herdr omits the shortcut or refuses the transfer.
There is no second login or SSHFS mount.

The private extfs helper exposes individual regular files up to 100 MiB.
F5 copies in either direction. A copy into 📋 adds a receipt, including
when you use a name that already exists. F6 out and F8 remove only the
chosen receipt. Duplicate filenames may include a receipt number in MC
and on export. Reopen MC to refresh a cached directory listing.
The ordinary system clipboard stays unchanged.

Herdr creates a temporary profile with attribute preservation off for
extfs. MC settings apply only to this instance. Its keyboard and mouse
input stay on the desktop, separate from the shell running in the pane.

## Send a file over an existing connection

Use an updated server and CLI on the sending machine and an updated Linux
client on the desktop. On the desktop, install `wl-copy` (Wayland) or `xclip`
(X11). Start the client with `HERDR_RECEIVE_FILES=1 herdr`. Only enable this
for trusted machines. Processes on the active machine can send files to the
desktop and replace its clipboard.

Select the machine in Herdr and run `herdr file send "report.pdf"` in its
pane. After the clipboard confirmation, press **Ctrl+V** in an application
that accepts files. Each file can be up to 100 MiB.

Each sending pane has its own **📋** count and menu. Switching focus leaves
the icon on the sender. If its border has no room, the tab bar shows its
icon while the sender has focus. Click **📋** in place of a machine’s green
dot for that machine’s files. Use F2 inside Files for the entire queue.
One file copies immediately. For multiple files, click a name,
**All** (A) for a single multi-file selection, or **ZIP** (Z) for one archive.
The two batch actions use the list as it was opened. Reopen to include later
arrivals. Press **Ctrl+V** in the destination. Some applications, including
Firefox on Linux, may paste only the first file. You can retry individually.

Update the sending CLI, its server and the desktop client for pane routing.
The CLI reads `HERDR_PANE_ID`. A shared Codex daemon can also use a unique
registered thread match. For an external sender with a known pane ID use
`herdr file send --from-pane w9:p14 -- report.pdf` with the actual ID from
`herdr pane list`. Files without a known origin, including legacy transfers,
remain accessible through the machine menu and the full queue.

Click **↓** beside a file or press **D** to save it directly to the desktop
Downloads folder without changing the clipboard. For a single file, right-click
the icon to open the menu. A name collision adds a number before the extension.

Copying or saving from this menu highlights the chosen files in green for
60 seconds. Repeating the action resets their timers. For 60 seconds after
a manual copy to the system clipboard, incoming files wait in the queue and
leave that clipboard alone. Browsing never starts a timer.
After 60 seconds the pane and machine notifications expire. Files keeps the
last 50 entries by default. In **Settings → Clipboard**, choose 10, 25, 50,
100, 200 or 500 files and press Enter. Lowering this limit immediately
forgets the oldest entries. Only the limit persists across desktop sessions. Received shows when the file arrived
in desktop local time. Right-click the icon and use
Delete to forget a file immediately. The queue lasts until the desktop client
exits. You can also reach it with prefix, F3, then r. The numbered items in
**Clipboard ▶** still paste paths into terminals.

ZIP runs on the desktop in the background. The private directory
`/tmp/herdr-zips-<euid>/` holds at most 512 archives or 1 GiB. Creating a ZIP
cleans up archives at least 24 hours old. Save permanent copies elsewhere.

See the [CLI reference](docs/next/website/src/content/docs/cli-reference.mdx#send-files-to-the-desktop)
for cache locations and limits.

The [optional Herdr Drop plugin](plugins/herdr-drop/README.md) provides a
separate GTK window for drag and drop. The native command works without it.

## Build the installation archive

After synchronizing the source and preserving the fork patches, run:

```bash
just build
just package-focus
```

The output is `dist/herdr-focus-linux-x86_64.tar.gz`, with a `.sha256` file
alongside it. `BUILD_INFO.json` inside the archive records the source revision,
binary checksum, architecture, and required glibc version. Check that glibc
requirement before moving a locally built archive to another Linux machine.

## First installation

Copy the archive and its checksum file to the target machine, then run:

```bash
sha256sum --check herdr-focus-linux-x86_64.tar.gz.sha256
tar -xzf herdr-focus-linux-x86_64.tar.gz
bash herdr-focus/install.sh
~/.local/bin/herdr --version
~/.local/bin/herdr
```

The installer verifies the packaged binary and atomically replaces
`~/.local/bin/herdr`. It does not download another binary. Ensure
`~/.local/bin` is on `PATH` when using the shorter `herdr` command.

## Update a running server without stopping pane processes

### Check service supervision first

If systemd or another supervisor runs Herdr, verify its process-lifetime policy
before requesting live handoff. A successful Herdr handoff does not guarantee
that the supervisor will keep the replacement process alive.

For a user service named `herdr.service`, inspect:

```bash
systemctl --user show herdr.service \
  -p Type -p ExitType -p KillMode -p ExecStart -p ExecStartPre
```

Use `systemctl` without `--user` for a system service. With `ExitType=main`
and `KillMode=control-group`, systemd considers the service stopped when the
old main process exits and terminates remaining processes in its cgroup,
including the replacement server and panes. This occurred on `intelitex`:
handoff imported three panes successfully, then the replacement received
`SIGTERM` immediately after the original server exited.

Do not run either handoff procedure below under that configuration. Configure
and verify supervision that supports the replacement process first.
`ExitType=cgroup` (systemd 250 or newer) keeps a service running while processes
remain in its cgroup; validate the intended service configuration in a disposable
test before using it with live panes. Do not restart a live service to apply
changes: restarting it terminates pane processes.

Also inspect `ExecStartPre`: a command such as
`ExecStartPre=-%h/.local/bin/herdr update` can overwrite the patched binary
whenever the service starts. Remove that automatic updater from the service
used for this fork, while preserving any other required preparation commands.

For a unit whose only `ExecStartPre` command runs `herdr update`, the following
drop-in at `~/.config/systemd/user/herdr.service.d/90-patched-herdr-handoff.conf`
keeps the service alive across main-process replacement and clears that updater:

```ini
[Service]
ExitType=cgroup
ExecStartPre=
```

After saving the drop-in, reload the unit definitions and verify the effective
settings with the `systemctl --user show` command above:

```bash
systemctl --user daemon-reload
```

This reload does not restart the server. It also does not move an existing
unmanaged server into the service; leave its live sessions running and let the
corrected service handle the next normal startup when no other server is active.
Update the service template in your provisioning tool as well, so future
deployments retain these settings.

See the systemd documentation for
[service lifetime](https://www.freedesktop.org/software/systemd/man/261/systemd.service.html#ExitType=)
and [process termination](https://www.freedesktop.org/software/systemd/man/261/systemd.kill.html).

### Replace the binary and hand off the selected session

Client and server use the same executable file, but replacing that file leaves
the existing server process running its previous code. `herdr --version`
reports the installed binary's version; `herdr status server` inspects the
running server. Replacing a build with another build of the same version can
still require a handoff to activate changed server code.

For a running default session, extract the new archive and run:

```bash
bash herdr-focus/install.sh --handoff
~/.local/bin/herdr status server
```

For a named session, select it explicitly:

```bash
bash herdr-focus/install.sh --handoff --session work
~/.local/bin/herdr --session work status server
```

The installer first replaces the binary, then requests experimental live
handoff with the installed file explicitly selected as `--import-exe`. This
transfers live panes and their processes to a new local server when supported
and successful. It handles one session per invocation; repeat for other running
sessions that need the new server code. Start a new client to use updated
client code as well.

If handoff fails, inspect the reported error and server log. The new binary
remains installed; the installer never retries by stopping the server. Do not
use `server stop` or `session stop` as an update fallback: those commands end
pane processes.

## The new binary is already installed, but the server is still old

Check the service-supervision requirements above before running these commands.

Use the installed patched binary directly:

```bash
~/.local/bin/herdr server live-handoff --import-exe "$HOME/.local/bin/herdr"
~/.local/bin/herdr status server
```

For a named session:

```bash
~/.local/bin/herdr --session work server live-handoff --import-exe "$HOME/.local/bin/herdr"
~/.local/bin/herdr --session work status server
```

These commands use the local executable and do not run the release updater or
download an official binary. A local handoff affects the selected local session;
it does not upgrade saved SSH machines.

### Why `(deleted)` can appear

After an atomic replacement, the old server can still run from the removed
executable inode. On Linux, its executable path can then appear as:

```text
/home/user/.local/bin/herdr (deleted)
```

Without `--import-exe`, `server live-handoff` defaults to the running server's
own executable path. Trying to start that path can fail with
`failed to spawn handoff import server ... (deleted): No such file or directory`.
Pass the absolute path to the newly installed binary with `--import-exe`, as
shown above. This is why the archive installer always supplies that argument.

`herdr --handoff` alone is not a valid invocation.
`herdr server handoff --binary ...` is also not a supported command. Use
`server live-handoff --import-exe ...` for an already installed custom binary.
