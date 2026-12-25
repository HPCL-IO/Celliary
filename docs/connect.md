# Celliary Connect

Use Connect to open an existing private panel from the operator computer. For a first installation or to admit servers, open [Celliary Setup](setup.md).

## Windows

Copy `celliary-connect.exe` to any folder and double-click it. You can rename it, for example to `Celliary.exe`. No installer or background service is required.

## Linux

Extract the Linux archive and run `./celliary-connect` from the extracted folder. You can move the executable anywhere. If the file manager disables launching executables, run `./install-menu.sh` once to put **Celliary Connect** in the applications menu. It copies the client to `~/.local/lib/celliary` and installs a per-user launcher and icon. It requires no root access and does not start the client at login.

On X11 or Wayland the client uses the desktop session bus. File selection uses the desktop portal, with Zenity or KDialog as a fallback. A StatusNotifier tray shows the current voter. On desktops without a tray, keep the Zenity or KDialog window open while connected. On minimal desktops without either dialog tool, use the launcher actions or the following commands to control the running client.

```sh
./celliary-connect --switch-profile
./celliary-connect --disconnect
```

## Open a panel

1. On first launch Connect looks for the saved connection and then the default Setup recovery profile. If neither exists, select a trusted `setup-profile.json` from the recovery folder, a kit's `setup.json` alongside its inventory, or a previously saved `connect.json`.
2. The panel opens in the default browser. To sign in with the initial owner account, enter `owner`, choose **Sign in with a key file**, select `initial/owner.json` and unlock the file. Use the key password only on the expected panel. The root key is separate.
3. Run the client again to reopen the panel through the current connection. Use the tray menu or dialog to switch profiles or choose **Disconnect and exit**. Closing a browser tab leaves the tunnel running. Sign out of the panel before disconnecting.

After a restart, launch the same executable. On a new computer, provision its SSH identity separately. If the original path is missing or belongs to a different OS, the graphical client asks you to select the local operator SSH private key. The imported settings are saved only after successful verification. The owner sign-in file and SSH identity serve different purposes. Keep recovery files and passwords outside the executable folder.

## Connection profile

Connect saves the voter list, host fingerprints, SSH identity path and optional cell ID in `~/.config/celliary/connect.json`. `CELLIARY_HOME` overrides the configuration directory. No owner, root or SSH key contents, account passwords or session tokens are written into this file. Treat its integrity as important because it identifies trusted servers.

A kit import uses `inventory.toml` and, when present, `plan.toml` to select voters. Use an absolute identity path. If the kit inventory changes, choose **Switch profile** to import it again. On startup Connect tries candidates in order. A candidate must accept the operator key as `celliary-admin`, match its pinned host key, and report the expected server and configured cell through the panel health endpoint. The listener binds only to a random port on 127.0.0.1 and forwards to the voter's loopback port 7400. No remote shell or sudo command is required. Each reconnection can have a different port.

## How the client runs

- **One client per desktop session.** On Windows the client finds the window of the running client and asks it to open the panel. On Linux it owns the session bus name `io.hpcl.Celliary.Connect` without allowing replacement. A second launch sends its request to the first one, so the tunnel stays in place.
- **Commands only.** The session bus and window messages carry the actions open, switch and disconnect. Profiles and credentials stay in the client's own process.
- **Direct forwarding.** The SSH session opens TCP channels to the voter's panel port and nothing else. Closing the tunnel closes every forwarded connection with it.
- **Tray and dialogs.** When a tray appears or disappears, the client moves its controls there or back to a dialog window.

## Install or build

Download the archive for Windows or Linux from the [latest release](https://github.com/HPCL-IO/Celliary/releases/latest). The file `SHA256SUMS` there holds the checksums.

The `celliary` package includes Connect for both platforms. Install just the standalone client with `cargo install celliary --locked --bin celliary-connect`. From a checkout, run `cargo build --release --locked -p celliary --bin celliary-connect`. The result is in `target/release`. The Windows build uses the Windows SDK resource compiler to embed the icon. To package a Linux release with the menu installer, run `sh deploy/connect/package-linux.sh` in the workspace root after the release build. The archive appears in `output/`.

To validate a profile and remember it for future launches, run the following command with the appropriate path.

```sh
celliary-connect --profile /path/to/setup-profile.json --remember --check
```

A failed check leaves the saved connection unchanged. Omit `--remember` for a one-time check. Without a graphical Linux session, Connect runs in the foreground until interrupted. For command-line checks the profile must already contain an absolute local SSH key path. Use `--no-open` for a foreground tunnel without browser launch. Connect keeps panel authentication separate from the SSH tunnel.
