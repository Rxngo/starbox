# Installing StarYard with an AI agent

Paste the prompt below to your coding agent (Claude Code, Codex, Cursor, …).
It will ask which version you want, check prerequisites, build, and verify —
without installing anything behind your back.

---

```text
Install StarYard for me from the source at <path to staryard/ folder or git clone>.

First, ask me which version I want — don't build anything until I answer:
  1. Standalone desktop app (native window, macOS .app/.dmg, no browser)
  2. Browser version (single Rust binary, UI at http://127.0.0.1:7878)

Then:
- Clone the repo (ask me where, or suggest ~/staryard).
- Check prerequisites and report what's missing before installing anything:
  Rust (rustup) for both versions; Xcode Command Line Tools additionally
  for the desktop app on macOS. Ask before installing a toolchain.
- Read AGENTS.md in the repo and follow its invariants.
- Build my chosen version:
    Desktop:  ./build-desktop.sh
              (app lands in desktop/src-tauri/target/release/bundle/)
    Browser:  cargo build --release, then run ./target/release/staryard
- Verify it actually works: launch it (or check http://127.0.0.1:7878
  responds for the browser version) and tell me exactly how to open it
  again later.
- Optional, only if I ask: a GitHub token or OAuth app for higher API
  limits. Never ask me to paste a token into chat; point me to the
  in-app token field instead.
- My data lives in ~/.staryard/state.json — don't touch or delete it.
```

---

## Manual install (no agent)

Clone the repository (or use your local source folder), then:

```bash
cd staryard

./build-desktop.sh        # standalone desktop app (macOS)
# or
cargo run --release       # browser version at http://127.0.0.1:7878
```

Requires [Rust](https://rustup.rs); the desktop build also needs Xcode
Command Line Tools on macOS.
