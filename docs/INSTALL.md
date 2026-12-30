# Install StarBox

StarBox runs as a desktop app or in your browser and keeps its catalog in
`~/.starbox/state.json`. Pick one of three ways to install it:

1. Prebuilt release (no compiling)
2. Desktop app from source (native window, no browser)
3. Browser version from source (one Rust binary)

[README.md](../README.md) explains what StarBox does.

## 1. Prebuilt release

Download the package for your OS from [Releases](../../../releases/latest).
`<version>` is the release tag without the leading `v` (tag `v2.22.0` gives
`2.22.0`). `SHA256SUMS.txt` lists the SHA-256 hash of every file.

| Platform | File |
| --- | --- |
| macOS, Apple Silicon and Intel | `StarBox_<version>_universal.dmg` or `StarBox_<version>_universal.app.zip` |
| Windows x64 | `StarBox_<version>_x64-setup.exe` (NSIS installer) |
| Linux x64 | `StarBox_<version>_amd64.deb` or `StarBox_<version>_amd64.AppImage` |
| Linux arm64 | `StarBox_<version>_arm64.deb` or `StarBox_<version>_arm64.AppImage` |

If the Releases page has no files yet, use a source option below.

The packages are not notarized or signed with a developer certificate.

- **macOS:** the app is ad-hoc signed only, so macOS blocks the first launch.
  Right-click `StarBox.app` in Applications and choose **Open**. On newer
  macOS versions, open **System Settings > Privacy & Security** and choose
  **Open Anyway**, or run
  `xattr -dr com.apple.quarantine /Applications/StarBox.app` in Terminal.
- **Windows:** SmartScreen may warn on first launch. Choose **More info**,
  then **Run anyway**.
- **Linux (.deb):** install with
  `sudo apt install ./StarBox_<version>_amd64.deb` (use the `arm64` file on
  arm64).
- **Linux (AppImage):** make it executable with
  `chmod +x StarBox_<version>_amd64.AppImage`, then run it.

### Updating an installed app

Open **Actions → Updates…** and choose **Download and Install**. StarBox
checks the package signature before installing and restarting. If you only
see **Open Release Page** in an older desktop build, install the newer
package from GitHub once to enable in-app updates. Use the DMG or ZIP on
macOS for manual installation. The tar archive is for the updater.

## 2. Desktop app from source

Prerequisites:

- Rust 1.92 or later from `rustup.rs` (`cargo` and `rustc`). The first build downloads the
  crates in `Cargo.lock`.
- `python3`, used to generate the app icon.
- Tauri CLI v2. `build-desktop.sh` installs it on the first run if it is
  missing.
- macOS: Xcode Command Line Tools (`xcode-select --install`).
- Linux (Ubuntu/Debian names): `libwebkit2gtk-4.1-dev`,
  `libayatana-appindicator3-dev`, `librsvg2-dev`, `libssl-dev`,
  `build-essential`, `curl`, `wget`, `file`, `patchelf`, and `libfuse2`.
- Windows: Git Bash and the Microsoft C++ Build Tools. Run the build from
  Git Bash.

Build for this machine:

```bash
./build-desktop.sh
```

To build one universal macOS app for Apple Silicon and Intel:

```bash
./build-desktop.sh universal-apple-darwin
```

The desktop app opens its own window and starts the same local server on
`127.0.0.1`. It uses port `7878`, or an OS-assigned port if `7878` is busy.

Output folders (under `desktop/src-tauri/target/release/bundle/`, or under
`desktop/src-tauri/target/universal-apple-darwin/release/bundle/` for the
universal macOS build):

- macOS: `macos/StarBox.app` and `dmg/`
- Linux: `deb/` and `appimage/`
- Windows: `nsis/`

## 3. Browser version from source

You need Rust 1.89 or later from `rustup.rs`. The first build downloads the crates in
`Cargo.lock`.

```bash
cargo run --release
```

StarBox prints a launch link that contains a per-run session token. Open it
in your browser; the local API rejects calls without the token. The server
listens on `127.0.0.1` only, on port `7878` by default.

To use another port, pass `--port` after `--` or set `PORT`:

```bash
cargo run --release -- --port 7879
PORT=7879 cargo run --release
./target/release/starbox --port 7879   # after cargo build --release
```

If `7878` is already in use (for example by the desktop app), the browser
build prints an error and exits; it does not pick another port. The built
binary is `target/release/starbox`.

## Data and restore points

Both modes share the same server, UI, and state in `~/.starbox` (or in
`STARBOX_DATA_DIR` if set). StarBox keeps up to 14 restore points in
`~/.starbox/backups/` and a `.bak` copy next to `state.json`. Use **Actions >
Restore Points...** or the built binary's `starbox restore <name|latest>` to
go back. Do not edit `state.json` by hand while StarBox is running.

An app launched from Finder does not receive shell environment variables.
Paste a GitHub token in the app sidebar instead of setting `GITHUB_TOKEN` or
`STARBOX_GITHUB_CLIENT_ID` there.

## Installing for an AI agent

Paste this prompt into your agent (Claude Code, Codex, Cursor, and others)
and fill in the source path:

```text
Install StarBox from <path to starbox folder or git clone>.

First ask me which one I want:
  1. Prebuilt release (no compiling)
  2. Desktop app from source (native window, no browser)
  3. Browser version from source (single Rust binary)

Then:
- Read AGENTS.md in the source folder and follow it.
- Detect this computer's OS and install whatever the chosen option needs.
  Do not ask me first; tell me what you installed.
- Release: get the latest package for this OS from the repo's Releases page
  (README.md#quick-start). On macOS, follow docs/INSTALL.md if the first launch
  is blocked.
- Desktop source: ./build-desktop.sh. Browser source: cargo build --release,
  then run ./target/release/starbox and open the launch link it prints.
- Launch it and confirm the catalog UI loads. For the browser version, tell
  me how to start it again.
- Do not touch ~/.starbox/state.json. Never ask me to paste a token into
  chat; point me to the GitHub Token field in the app instead.
```
