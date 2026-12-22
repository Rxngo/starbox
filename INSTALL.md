# Installing StarBox with an AI agent

StarBox's source is on GitHub. Clone the repository or use a local source
folder you already have.

Paste the prompt below to your coding agent (Claude Code, Codex, Cursor, …),
adjusting the path. It will ask which version you want, check prerequisites,
build, and verify. It asks before installing a language toolchain; the
desktop build script installs Tauri CLI v2 automatically on its first run.

---

```text
Install StarBox for me from the source at <path to starbox/ folder or git clone>.

First, ask me which version I want — don't build anything until I answer:
  1. Standalone desktop app (native window; macOS .app/.dmg, Linux .deb/.AppImage,
     Windows .exe installer; no browser)
  2. Browser version (single Rust binary; open the launch link it prints)

Then:
- Check prerequisites and report what's missing before installing anything:
  Rust (rustup) for both versions; python3, Tauri CLI v2, and platform build
  tools additionally for the desktop app (Xcode Command Line Tools on macOS;
  WebKitGTK 4.1 and related dev packages on Linux; Git Bash and Microsoft C++
  Build Tools on Windows). build-desktop.sh installs Tauri CLI v2
  automatically on the first desktop build if it is missing. Ask before
  installing a toolchain.
- Read AGENTS.md in the source folder and follow its invariants.
- Build my chosen version:
    Desktop:  ./build-desktop.sh
              (output: desktop/src-tauri/target/release/bundle/ — macOS:
               macos/StarBox.app + dmg/; Linux: deb/ + appimage/; Windows: nsis/)
    Browser:  cargo build --release, then run ./target/release/starbox
              (target\release\starbox.exe on Windows; not on PATH unless
              I symlink it)
- Verify it actually works: launch it and confirm the catalog UI loads.
  For the browser version, open the launch link printed by the server; the
  API requires that link's session token (a bare 7878 response could be
  another process). Tell me exactly how to open it again later.
- Notes to pass on: the desktop bundle is unsigned/unnotarized (fine for
  self-built use; Gatekeeper will block a shared .dmg on another Mac), and
  a Finder-launched .app inherits no shell env, so STARBOX_GITHUB_CLIENT_ID
  / GITHUB_TOKEN only apply from a terminal launch. PORT applies only to
  the browser version.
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

./build-desktop.sh        # standalone desktop app (macOS, Linux, or Windows)
# → desktop/src-tauri/target/release/bundle/ (macOS: macos/StarBox.app + dmg/)
# or
cargo run --release       # browser version; open the launch link it prints
```

Requires [Rust](https://rustup.rs). The desktop build also needs python3
and platform build tools: Xcode Command Line Tools on macOS; WebKitGTK 4.1
plus related dev packages on Linux; Git Bash and Microsoft C++ Build Tools
on Windows. `build-desktop.sh` installs Tauri CLI v2 automatically if it is
missing. The bundle is unsigned/unnotarized — build it on the OS that will
run it.
