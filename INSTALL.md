# Installing StarYard with an AI agent

StarYard's source is on GitHub. Clone the repository or use a local source
folder you already have.

Paste the prompt below to your coding agent (Claude Code, Codex, Cursor, …),
adjusting the path. It will ask which version you want, check prerequisites,
build, and verify — without installing anything behind your back.

---

```text
Install StarYard for me from the source at <path to staryard/ folder or git clone>.

First, ask me which version I want — don't build anything until I answer:
  1. Standalone desktop app (native window, macOS .app/.dmg, no browser)
  2. Browser version (single Rust binary, UI at http://127.0.0.1:7878)

Then:
- Check prerequisites and report what's missing before installing anything:
  Rust (rustup) for both versions; Xcode Command Line Tools additionally
  for the desktop app on macOS. Ask before installing a toolchain.
- Read AGENTS.md in the source folder and follow its invariants.
- Build my chosen version:
    Desktop:  ./build-desktop.sh
              (app: desktop/src-tauri/target/release/bundle/macos/StarYard.app,
               dmg: desktop/src-tauri/target/release/bundle/dmg/)
    Browser:  cargo build --release, then run ./target/release/staryard
              (the binary is not on PATH unless I symlink it)
- Verify it actually works: launch it and confirm the catalog UI loads
  (for the browser version, check http://127.0.0.1:7878/api/health returns
  {"app":"staryard",...} — a bare 7878 response could be another process).
  Tell me exactly how to open it again later.
- Notes to pass on: the desktop bundle is unsigned/unnotarized (fine for
  self-built use; Gatekeeper will block a shared .dmg on another Mac), and
  a Finder-launched .app inherits no shell env, so STARYARD_GITHUB_CLIENT_ID
  / GITHUB_TOKEN / PORT only apply from a terminal launch.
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
# → desktop/src-tauri/target/release/bundle/macos/StarYard.app
# or
cargo run --release       # browser version at http://127.0.0.1:7878
```

Requires [Rust](https://rustup.rs); the desktop build also needs Xcode
Command Line Tools on macOS. The bundle is unsigned/unnotarized — build it
on the Mac that will run it.
