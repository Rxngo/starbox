# Install StarBox

StarBox has a standalone desktop app and a browser version. Install a prebuilt
release, build from source, or give the prompt below to a coding agent.

## With an AI agent

Paste this prompt into your agent (Claude Code, Codex, Cursor, and others) and
fill in the source path:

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
  (README.md#download). On macOS, follow README.md#download if the first
  launch is blocked.
- Source: ./build-desktop.sh (desktop) or cargo build --release (browser).
- Launch it and confirm the catalog UI loads. For the browser version, open
  the launch link it prints and tell me how to start it again.
- Do not touch ~/.starbox/state.json. Never ask me to paste a token into
  chat; point me to the GitHub Token field in the app instead.
```

## Manual install

- **Prebuilt release:** download your OS package from
  [Releases](../../releases/latest). See
  [README.md](README.md#download) for first-launch steps.
- **Desktop app from source:** install Rust from `rustup.rs` and the desktop
  build tools for your OS (see [README.md](README.md#run-it)), then run
  `./build-desktop.sh`. The packages go to
  `desktop/src-tauri/target/release/bundle/`.
- **Browser version from source:** install Rust, then run
  `cargo run --release` and open the launch link it prints.
