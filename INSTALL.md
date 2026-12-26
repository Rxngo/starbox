# Install StarBox

StarBox has two versions: a standalone desktop app and a browser version. Build
either one yourself, or give the prompt below to a coding agent.

## With an AI agent

Paste this prompt into your agent (Claude Code, Codex, Cursor, and others) and
replace the path:

```text
Install StarBox from the source at <path to starbox folder or git clone>.

First ask me which version I want. Do not build until I answer:
  1. Desktop app (native window, no browser)
  2. Browser version (single Rust binary, open the launch link it prints)

Then:
- Read AGENTS.md in the source folder and follow it.
- Check prerequisites and report what is missing. Ask before installing
  anything. Both versions need Rust from rustup.rs. The desktop app also
  needs python3 and platform build tools: Xcode Command Line Tools on macOS;
  WebKitGTK 4.1 and related dev packages on Linux; Git Bash and Microsoft C++
  Build Tools on Windows. build-desktop.sh installs Tauri CLI v2 on the first
  run.
- Build my chosen version:
    Desktop:  ./build-desktop.sh   (output: desktop/src-tauri/target/release/bundle/)
    Browser:  cargo build --release, then run ./target/release/starbox
- Launch it and confirm the catalog UI loads. For the browser version, open
  the launch link the server prints, then tell me how to open it again later.
- Do not touch ~/.starbox/state.json. Never ask me to paste a token into
  chat; point me to the GitHub Token field in the app instead.
```

## Manual install

Clone the repository or use your local source folder. You need Rust from
`rustup.rs`. For the desktop app, also install `python3` and the platform build
tools listed above. Build on the OS that will run the app.

```bash
cd starbox

./build-desktop.sh    # desktop app; output in desktop/src-tauri/target/release/bundle/
cargo run --release   # browser version; open the launch link it prints
```

- For a universal macOS desktop build (Intel and Apple Silicon), run
  `./build-desktop.sh universal-apple-darwin`.
- The desktop bundle is not signed or notarized, so macOS blocks the first
  launch. See [README.md](README.md#download) for the first-launch steps.
- An app started from Finder does not receive shell environment variables.
  Paste a token in the app instead of setting `GITHUB_TOKEN` or
  `STARBOX_GITHUB_CLIENT_ID`. `PORT` applies only to the browser version.
