# ⭐ StarBox

**Your GitHub stars, organized.**

[Download](#download) · [Run it](#run-it) · [Features](#what-it-does) · [Changelog](CHANGELOG.md) · [Rate limits & tokens](#rate-limits--tokens) · [How it works](#how-it-works)

StarBox pulls every project you've starred, enriches each one (logo, description,
stars, language, topics, license, health), and sorts them by what they're for:
AI & ML, Emulation, Games, Dev Tools, Web & Frontend, Mobile, Security,
Data & Databases, Media & Design, System & OS, Automation, Productivity,
Communication, Finance & Business, Learning & Lists, Other — plus your own
categories.

Native, macOS-style Rust app with a split-view sidebar and integrated toolbar.
Local-first: no account, no telemetry, no cloud. Your catalog, notes, tags,
and statuses live in `~/.starbox/state.json` — a file you own.

![StarBox catalog view with categorized GitHub stars](preview.png)

*Catalog view with a sample library.*

![StarBox triage queue](preview-triage.png)

*Triage view for sorting the same sample library by status.*

## Download

**[Get the latest release from GitHub Releases](../../releases/latest)**

- **macOS (Apple Silicon + Intel):** `StarBox_*_universal.dmg` and
  `StarBox_*_universal.app.zip` — universal `.dmg` plus a zipped `.app`.
- **Windows (x64):** `StarBox_*_x64-setup.exe` — NSIS installer.
- **Linux (x64):** `StarBox_*_amd64.deb` and `StarBox_*_amd64.AppImage` —
  `.deb` package and portable `.AppImage`.
- **Checksums:** `SHA256SUMS.txt` lists SHA-256 hashes for every file.

> **macOS first launch:** The build is ad-hoc signed, but not signed with an
> Apple Developer certificate or notarized, so macOS blocks the first launch.
> Right-click `StarBox.app` in Applications and choose **Open**. On newer
> macOS, use **System Settings → Privacy & Security → Open Anyway**. Or run
> `xattr -dr com.apple.quarantine /Applications/StarBox.app` in Terminal.

> **Windows and Linux:** The installer and packages are not code signed. On
> Windows, SmartScreen may warn on first launch: choose **More info** →
> **Run anyway**. On Linux, install the `.deb` with
> `sudo apt install ./StarBox_*_amd64.deb`, or make the AppImage executable
> and run it directly.

Releases are built only when you start the **Release** workflow manually
against a version tag such as `v2.21.0`. The tag must match the version in
`Cargo.toml`, `desktop/src-tauri/Cargo.toml`, and
`desktop/src-tauri/tauri.conf.json`.

## Run it

> **Installing with an AI agent?** See [INSTALL.md](INSTALL.md) — it asks
> standalone app vs browser version first.

```bash
./build-desktop.sh   # desktop app (macOS, Linux, or Windows) → desktop/src-tauri/target/release/bundle/
cargo run --release  # browser UI; open the launch link it prints
./build-macos.sh     # standalone binary; `universal` for Intel+ARM
```

The browser version prints a per-launch launch link that contains a session
token. Open that link to connect the UI. The local API rejects calls without
the token.

Needs [Rust](https://rustup.rs) once, plus platform build tools for the
desktop app (see [INSTALL.md](INSTALL.md)); on Windows, run
`./build-desktop.sh` in Git Bash. Both modes share the same server, UI, and
`~/.starbox` state. A Finder-launched `.app` inherits no shell env — paste a
token in the UI there instead of using `GITHUB_TOKEN` /
`STARBOX_GITHUB_CLIENT_ID`.

## Fill it

- **My Stars** — type your GitHub username; pulls everything you've starred
  (up to 4,000, with *when* you starred each). No login needed.
- **Paste List** — one `owner/repo` or GitHub URL per line. Pasting a
  GitHub URL anywhere in the app quick-adds one project.

## What it does

### Organize

- **Auto-categorization** with per-card override (with Undo) and custom
  categories. Borderline calls show a "near X" badge; `is:uncertain` finds
  calls with no category decision yet. **Fix Categories** (`c`) reviews them
  one by one: keep the auto category, switch to the close call, or choose
  another category (custom ones included).
- **Saved collections** — pin any search in the sidebar with a live count.
- **Auto-refresh** — catalogs older than 24h refresh quietly on open.

### Triage & changes

- **Triage** (`t`) — keyboard queue: `1`–`4` set Want to Try / Using It /
  Reference / Dead to Me.
- **Bulk actions** — Select mode, shift-click ranges; category/status/tags,
  compare 2–4 side by side, export, unstar.
- **Health + refresh diff** — Active / Quiet / Stale / Archived badges;
  refresh shows new, gone, archived, went stale.
- **Changes inbox** — new releases for Want/Using projects, plus
  starred/archived/stale events, with an unread badge. Release checks rotate
  through every tracked project (oldest first, 24-hour refresh per project,
  groups of 40). Without a token they stop at 50 checks per day; a fatal
  GitHub error pauses them for 30 minutes. The Changes dialog shows coverage.

### Search & inspect

- **Search operators** — `lang:rust cat:ai topic:llm owner:torvalds
  license:mit status:want tag:self-host health:active stars:>1000
  updated:<90d is:self-hosted is:uncertain has:note no:tag`, plus plain
  words and quoted phrases; `-` negates. `/` search, `?` help sheet.
- **Detail inspector** — README excerpt, latest release, install commands
  with copy buttons, your notes/tags/status.
- **Large catalogs** — more cards load automatically as you scroll near the
  end of the grid; Show More stays as a manual fallback.

### Export & sync

- **Export** — JSON (re-importable, full personal layer) and Markdown
  awesome-list by category.
- **Restore points** — StarBox saves a sanitized copy in
  `~/.starbox/backups/` on the first change each UTC day (using the previous
  good state) and one extra copy before every restore. It keeps the newest
  14 copies up to 64 MB. Open **Actions → Restore Points…** or run
  `starbox backups` / `starbox restore <name|latest>`. Restoring checks the
  name and file, moves the state version forward, keeps `.bak`, and works
  even when `state.json` is corrupt or missing.
- **GitHub write-back** (`user` scope for Sync Lists, `public_repo` for
  Unstar and Undo) — **Sync Lists** mirrors categories into private native
  GitHub Lists (GitHub replaces each repo's membership, so synced repos land
  in exactly their category list); **Unstar** removes stars for real, and
  **Undo** stars them again on GitHub and puts them back in the catalog
  (with your notes and tags).

### Automation

- **Agent access** — `starbox mcp` serves MCP over stdio
  (`search_stars`, `list_categories`, `get_project`, `catalog_stats`,
  `recent_changes`); CLI subcommands `search|list|show|categories|stats|changes|backups|restore`
  read the same state. Claude Code:
  `claude mcp add starbox -- /path/to/starbox mcp`

*Personal data is keyed by GitHub's stable repo ID, so notes survive renames.*

## Rate limits & tokens

- **No token:** 60 requests/hour per IP — fine for a small catalog or a
  modest list.
- **With token:** 5,000 requests/hour — a full 4,000-star load takes 40
  requests, which leaves little room for release checks and pasted lists; use
  a token for a full catalog.

Pages are fetched four at a time to avoid GitHub's burst limits. In the
sidebar, **GitHub Token → Create a token on GitHub** opens GitHub with the
StarBox name filled in and the right boxes ticked (`user` for Sync Lists,
`public_repo` for Unstar and Undo; untick both boxes if you only want the
higher rate limit).
StarBox checks the token when you paste it. A token (pasted, OAuth device
flow, or `GITHUB_TOKEN`) raises the limit to 5,000/hour. Tokens stay on your
machine, sent only to `api.github.com`, and the env token is never used for
writes. ETag caching makes repeat refreshes near-free.

## How it works

```text
src/main.rs            backend: fetch/enrich, categorization, state, OAuth
src/lib.rs             exposes serve()/serve_with_ready() for the desktop shell
static/index.html.tmpl the whole UI, embedded in the binary
static/starbox.svg     the logo, embedded in the binary and served at /logo.svg
desktop/               Tauri shell around the same server + UI
```

Categorization is scored keyword matching in Rust (topics ×3 capped,
compound topics ×2, name/owner ×2 word-boundary, description ×1; platform
topics downweighted so purpose beats implementation — see `RULES`).
Dependencies are tiny: `tiny_http`, `ureq`, `serde`, `serde_json` (+ Tauri).
No async runtime, database, or frontend build step. Binds `127.0.0.1`
only, with Host/Origin guards.

## License

MIT — see [LICENSE](LICENSE).
