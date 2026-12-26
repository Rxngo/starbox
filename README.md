# StarBox

StarBox is a local catalog for your GitHub stars. It pulls the projects you
starred, adds details such as description, stars, language, topics, license,
and health, and sorts them by purpose. Run it as a desktop app or in your
browser.

StarBox sorts projects into these categories: AI & ML, Emulation, Games,
Dev Tools, Web & Frontend, Mobile, Security, Data & Databases, Media & Design,
System & OS, Automation, Productivity, Communication, Finance & Business,
Learning & Lists, and Other. You can also add your own categories.

StarBox runs on your machine and needs no account. Your catalog, notes, tags,
and statuses live in `~/.starbox/state.json`, a file you own.

[Download](#download) | [Run it](#run-it) | [Fill it](#fill-it) | [What it does](#what-it-does) | [Rate limits and tokens](#rate-limits-and-tokens) | [How it works](#how-it-works) | [Changelog](CHANGELOG.md)

![StarBox catalog view with categorized GitHub stars](preview.png)

*Catalog view with a sample library.*

![StarBox triage queue](preview-triage.png)

*Triage view for the same sample library.*

## Download

**Get the latest release from [GitHub Releases](../../releases/latest).**

- **macOS (Apple Silicon and Intel):** `StarBox_<version>_universal.dmg` and
  `StarBox_<version>_universal.app.zip`. One universal disk image and a zipped
  app.
- **Windows (x64):** `StarBox_<version>_x64-setup.exe`, an NSIS installer.
- **Linux (x64):** `StarBox_<version>_amd64.deb` and
  `StarBox_<version>_amd64.AppImage`, a `.deb` package and a portable AppImage.
- **Linux (arm64):** `StarBox_<version>_arm64.deb` and
  `StarBox_<version>_arm64.AppImage`, a `.deb` package and a portable AppImage.
- **Checksums:** `SHA256SUMS.txt` lists the SHA-256 hash for each release file.

> **First launch on macOS:** The app is ad-hoc signed, but it is not signed
> with an Apple Developer certificate and is not notarized. macOS blocks the
> first launch. Right-click `StarBox.app` in Applications and choose **Open**.
> On newer macOS versions, open **System Settings**, go to **Privacy &
> Security**, and choose **Open Anyway**. You can also run
> `xattr -dr com.apple.quarantine /Applications/StarBox.app` in Terminal.

> **Windows and Linux:** The packages are not code signed. On Windows,
> SmartScreen may warn on first launch: choose **More info**, then **Run
> anyway**. On Linux, install the `.deb` with
> `sudo apt install ./StarBox_*_amd64.deb`, or make the AppImage executable
> and run it.

Releases are built only when you start the **Release** workflow manually
against a version tag such as `v2.21.0`. The tag must match the version in
`Cargo.toml`, `desktop/src-tauri/Cargo.toml`, and
`desktop/src-tauri/tauri.conf.json`. The workflow builds the macOS, Windows,
and Linux packages and publishes them with `SHA256SUMS.txt`.

## Run it

> **Installing with an AI agent?** Follow [INSTALL.md](INSTALL.md). It asks
> whether you want a prebuilt release, the desktop app from source, or the
> browser version from source first.

```bash
./build-desktop.sh   # desktop app (macOS, Linux, or Windows); output goes to desktop/src-tauri/target/release/bundle/
cargo run --release  # browser UI; open the launch link it prints
./build-macos.sh     # standalone binary; ./build-macos.sh universal builds Intel and ARM together
```

The desktop app opens its own window and starts the same local server. The
browser version prints a launch link for each run. That link contains a
session token, and the local API rejects calls without the token. Open the
link to connect the UI. Use `--port` or the `PORT` environment variable to
change the port (default `7878`).

You need Rust (install from `rustup.rs`) once. The desktop build also needs
`python3`, the Tauri CLI v2 (installed automatically by `build-desktop.sh` on
the first run), and platform build tools. See [INSTALL.md](INSTALL.md) for the
full list: Xcode Command Line Tools on macOS, WebKitGTK 4.1 and related dev
packages on Linux, and Git Bash plus Microsoft C++ Build Tools on Windows. On
Windows, run `./build-desktop.sh` in Git Bash. To build a universal macOS
desktop app, run `./build-desktop.sh universal-apple-darwin`.

Both modes share the same server, UI, and state in `~/.starbox` (or in
`STARBOX_DATA_DIR` if set). An app launched from Finder does not receive shell
environment variables. To use a token there, paste it in the UI instead of
setting `GITHUB_TOKEN` or `STARBOX_GITHUB_CLIENT_ID`.

## Fill it

- **My Stars:** Enter your GitHub username. StarBox loads every project you
  starred, up to 4,000, and records when you starred each one. No GitHub login
  is needed.
- **Paste List:** Paste one `owner/repo` or GitHub URL per line, up to 500
  repos at a time.
- **Quick add:** Paste a GitHub URL anywhere in the app to add that one
  project.

## What it does

### Organize

- **Categories:** StarBox sorts each project by purpose. You can override the
  category on any card, undo the change, or add custom categories. Close calls
  show a "near X" badge, and `is:uncertain` finds projects with no category
  decision yet. **Fix Categories** (`c`) opens a queue of close calls: keep
  the automatic category, switch to the close call, or choose another
  category, including custom ones.
- **Collections:** Save the current search in the sidebar. Each collection
  shows a live count.
- **Auto-refresh:** Star catalogs older than 24 hours refresh quietly when you
  open the app.

### Triage and changes

- **Triage** (`t`): A keyboard queue for the catalog. Keys `1` to `4` set Want
  to Try, Using It, Reference, or Dead to Me. Arrow keys move through the
  queue.
- **Bulk actions:** Turn on Select mode and shift-click to select a range. Set
  the category, status, or tags for all selected projects. Compare 2 to 4
  projects side by side. Export the selection as Markdown, or unstar it on
  GitHub.
- **Health and refresh diff:** Projects show Active, Quiet, Stale, or Archived
  based on their last push and archive state. After a refresh, StarBox shows
  new, gone, newly archived, and stale projects.
- **Changes inbox:** Shows new releases for Want to Try and Using It projects,
  plus starred, archived, and stale events. An unread badge shows the count.
  Release checks rotate through every Want to Try and Using It project, oldest
  first, at most once per project every 24 hours, in groups of 40. Without a
  token, checks stop after 50 per day. A fatal GitHub error pauses checks for
  30 minutes. The Changes dialog shows check coverage.

### Search and inspect

- **Search operators:** Use `lang:rust`, `cat:ai`, `topic:llm`,
  `owner:torvalds`, `license:mit`, `status:want`, `tag:self-host`,
  `health:active`, `stars:>1000`, `updated:<90d`, `starred:<30d`,
  `is:self-hosted`, `is:uncertain`, `has:note`, and `no:tag`. Plain words and
  quoted phrases work too. Prefix any term with `-` to negate it. Press `/` to
  focus search and `?` to open the operator and shortcut sheet.
- **Detail inspector:** Open a project to see a README excerpt, its latest
  release, install commands with copy buttons, and your notes, tags, and
  status.
- **Large catalogs:** More cards load as you scroll near the end of the grid.
  **Show More** stays as a manual fallback.
- **Views and filters:** Switch between grid and list views, sort the catalog,
  and filter by language, health, or status.

### Export and sync

- **Export:** Save the catalog as JSON or as a Markdown awesome-list grouped by
  category. JSON exports include the full catalog and your personal layer:
  notes, tags, statuses, category overrides, custom categories, inbox, and
  collections. Import a JSON export to load it again.
- **Restore points:** StarBox saves a sanitized copy in `~/.starbox/backups/`
  on the first change of each UTC day, using the previous good state. It also
  saves one copy before each restore. It keeps the newest 14 copies, up to
  64 MB. Open **Actions**, then **Restore Points...**, or use the CLI:
  `starbox backups` or `starbox restore <name|latest>`. A restore checks the
  name and file, moves the state version forward, keeps `.bak`, and works
  even when `state.json` is corrupt or missing.
- **GitHub write-back:** Sync Lists needs a token with the `user` scope.
  Unstar and Undo need the `public_repo` scope. **Sync Lists** mirrors your
  categories into private GitHub Lists. GitHub replaces each repo's list
  membership, so a synced repo lands in exactly its category list. **Unstar**
  removes stars on GitHub. **Undo** stars them again and puts them back in the
  catalog with your notes and tags.

### Automation

- **MCP server:** `starbox mcp` serves MCP over stdio. It provides these
  tools: `search_stars`, `list_categories`, `get_project`, `catalog_stats`,
  and `recent_changes`. For Claude Code, run
  `claude mcp add starbox -- /path/to/starbox mcp`.
- **CLI:** `starbox search <query>`, `starbox list` (options `--category X`,
  `--status want`, `--limit N`), `starbox show <owner/repo>`,
  `starbox categories`, `starbox stats`, `starbox changes`,
  `starbox backups`, and `starbox restore <name|latest>` read the same state.

Personal data is keyed by GitHub's stable numeric repo ID, so notes and tags
survive renames.

## Rate limits and tokens

- **No token:** 60 requests per hour per IP address. This is enough for a
  small catalog or a short list.
- **With a token:** 5,000 requests per hour. A full load of 4,000 stars takes
  40 requests. That leaves little room for release checks and pasted lists, so
  use a token for a full catalog.

StarBox fetches pages four at a time to stay clear of GitHub burst limits. In
the sidebar, open **GitHub Token** and click **Create a token on GitHub**.
GitHub opens with the StarBox name filled in and the right boxes ticked:
`user` for Sync Lists, and `public_repo` for Unstar and Undo. Untick both
boxes if you only need the higher rate limit. Use a classic token, not a
fine-grained token. StarBox checks the token when you paste it.

A token from the UI, the OAuth device flow, or the `GITHUB_TOKEN` environment
variable raises the limit to 5,000 requests per hour. The optional Connect
GitHub flow uses OAuth device flow and needs `STARBOX_GITHUB_CLIENT_ID` set to
an OAuth app client ID with device flow enabled. Tokens stay on your machine
and are sent only to `api.github.com`. The `GITHUB_TOKEN` environment variable
is never used for write actions. ETag caching makes repeat refreshes cost few
requests.

## How it works

```text
src/main.rs            backend: fetch/enrich, categorization, state, OAuth, HTTP server, CLI, MCP
src/lib.rs             exposes serve()/serve_with_ready() for the desktop shell
static/index.html.tmpl the whole UI, embedded in the binary
static/starbox.svg     the logo, embedded in the binary and served at /logo.svg
desktop/               Tauri shell around the same server and UI
.github/workflows/     manually started Release workflow (macOS, Windows, Linux)
build-desktop.sh       desktop build (macOS .app/.dmg, Linux .deb/.AppImage, Windows NSIS .exe)
build-macos.sh         standalone binary (native or universal)
```

Categorization is scored keyword matching in Rust. Topic hits score up to 3
each (2 for a compound topic), name and owner hits score 2 at word boundaries,
and description hits score 1. Topic points are capped at 6 per category.
Stack and platform topics score less, so purpose beats implementation. See
`RULES` in `src/main.rs`. Ties break by rule order, and a project with no
strong match goes to **Other**.

Dependencies are small: `tiny_http`, `ureq`, `serde`, and `serde_json`, plus
Tauri in `desktop/`. There is no async runtime, no database, and no frontend
build step. The server binds `127.0.0.1` only. It checks the Host and Origin
headers and requires the per-launch token for `/api/*`.

## License

MIT. See [LICENSE](LICENSE).
