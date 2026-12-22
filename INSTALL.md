# Installing StarBox with an AI agent

StarBox's source is on GitHub. Clone the repository or use a local source
folder you already have.

Paste the prompt below to your coding agent (Claude Code, Codex, Cursor, …),
adjusting the path. It will ask which version you want, check prerequisites,
build, and verify — without installing anything behind your back.

---

```text
Install StarBox for me from the source at <path to starbox/ folder or git clone>.

First, ask me which version I want — don't build anything until I answer:
  1. Standalone desktop app (native window, macOS .app/.dmg, no browser)
  2. Browser version (single Rust binary; open the launch link it prints)

Then:
- Check prerequisites and report what's missing before installing anything:
  Rust (rustup) for both versions; Xcode Command Line Tools additionally
  for the desktop app on macOS. Ask before installing a toolchain.
- Read AGENTS.md in the source folder and follow its invariants.
- Build my chosen version:
    Desktop:  ./build-desktop.sh
              (app: desktop/src-tauri/target/release/bundle/macos/StarBox.app,
               dmg: desktop/src-tauri/target/release/bundle/dmg/)
    Browser:  cargo build --release, then run ./target/release/starbox
              (the binary is not on PATH unless I symlink it)
- Verify it actually works: launch it and confirm the catalog UI loads.
  For the browser version, open the launch link printed by the server; the
  API requires that link's session token (a bare 7878 response could be
  another process). Tell me exactly how to open it again later.
- Notes to pass on: the desktop bundle is unsigned/unnotarized (fine for
  self-built use; Gatekeeper will block a shared .dmg on another Mac), and
  a Finder-launched .app inherits no shell env, so STARBOX_GITHUB_CLIENT_ID
  / GITHUB_TOKEN / PORT only apply from a terminal launch.
- Optional, only if I ask: a GitHub token or OAuth app for higher API
  limits. Never ask me to paste a token into chat; point me to the
  in-app token field instead.
- My data lives in ~/.starbox/state.json — don't touch or delete it.
```

---

## Manual install (no agent)

Clone the repository (or use your local source folder), then:

```bash
cd starbox

./build-desktop.sh        # standalone desktop app (macOS)
# → desktop/src-tauri/target/release/bundle/macos/StarBox.app
# or
cargo run --release       # browser version; open the launch link it prints
```

Requires [Rust](https://rustup.rs); the desktop build also needs Xcode
Command Line Tools on macOS. The bundle is unsigned/unnotarized — build it
on the Mac that will run it.
