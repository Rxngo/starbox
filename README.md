# StarBox

StarBox is a local catalog for your GitHub stars. It loads the repositories
you starred, fills in details such as description, stars, language, topics,
license, and health, sorts each project into a category by purpose, and
gives you one place to triage, search, and keep notes on them. Run it as a
desktop app or in your browser. StarBox is MIT licensed.

![StarBox catalog view with categorized GitHub stars](docs/screenshots/preview.png)

*Catalog view with a sample library.*

## Why StarBox

- **Local first.** One Rust binary serves the UI and keeps your catalog in
  `~/.starbox/state.json`, a JSON file you own. There is no account, no
  hosted backend, and no sync service.
- **Organized by purpose.** Keyword rules sort projects into 15 categories
  plus **Other**, mark close calls for review, and let you override any
  category or add your own.
- **Made for triage.** Keyboard triage, bulk edits, a Changes inbox for new
  releases, notes and tags, a detail inspector, and GitHub Lists write-back.
- **Small and scriptable.** Four direct dependencies (`tiny_http`, `ureq`,
  `serde`, `serde_json`) plus Tauri for the desktop shell. No Node, database,
  async runtime, or frontend build step. The same state is readable from the
  CLI and an MCP server.

**When something else fits better:** StarBox handles GitHub stars only,
keeps state in one local file with no built-in sync, uses keyword rules
rather than an AI model (so unusual projects can land in **Other** until you
recategorize them), and ships builds that are not notarized (the macOS app
is ad-hoc signed only) with no automatic updater.

## Quick start

Prebuilt packages for macOS, Windows, and Linux (`.dmg`/`.app.zip`, `x64`
NSIS `.exe`, `amd64`/`arm64` `.deb` and `.AppImage`, plus `SHA256SUMS.txt`)
are attached to GitHub Releases. If no release is listed yet, build from
source with Rust 1.89 or later from `rustup.rs` (desktop needs Rust 1.92+, `python3`, and
platform build tools):

```bash
cargo run --release    # browser UI: prints a launch link with a per-run token
./build-desktop.sh     # desktop app: native window, no browser
./build-macos.sh       # standalone binary; ./build-macos.sh universal builds both Mac chips
```

Open the launch link the browser build prints. The server listens on
`127.0.0.1` only, port `7878` by default, and the local API requires the
token from that link. If `7878` is already in use, the browser build exits
with a hint; choose another port with `cargo run --release -- --port 7879`,
`PORT=7879 cargo run --release`, or `./target/release/starbox --port 7879`.
The desktop app picks an OS-assigned port when `7878` is busy.

The packages are not notarized or signed with a developer certificate. On
macOS, the app is ad-hoc signed only; right-click `StarBox.app` and choose
**Open** on first launch. On Windows, choose **More info**, then **Run
anyway** if SmartScreen warns. Linux steps and the full prerequisite list
are in [INSTALL.md](docs/INSTALL.md).

First run:

1. In **My Stars**, enter a GitHub username and choose **Load My Stars**.
   StarBox loads up to 4,000 starred repositories and needs no GitHub login.
2. Or paste one `owner/repo` or GitHub URL per line in **Paste List** (up to
   500 repos; [repos.example.txt](repos.example.txt) has 20 to try), or
   paste a GitHub URL anywhere in the app to quick-add one project.
3. StarBox sorts each project by purpose. Open any card to set a status, add
   tags, or write a note.

## What it does

### Organize

- **Categories:** StarBox sorts each project into one of 15 categories plus
  **Other**: AI & ML, Emulation, Games, Dev Tools, Web & Frontend, Mobile,
  Security, Data & Databases, Media & Design, System & OS, Automation,
  Productivity, Communication, Finance & Business, and Learning & Lists. You
  can override the category on any card, undo the change, or add custom
  categories.
- **Close calls:** when the top two categories are within one point, the
  card shows a "near X" badge, and `is:uncertain` finds close calls with no
  manual decision yet. **Fix Categories** (`c`) opens a queue of them: keep
  the automatic category, take the close call, or choose another category.
- **Pinned projects** stay in the sidebar even when filters hide their cards.
  Use the pin on a card, then drag the sidebar grip to reorder projects.
  You can also focus a grip and press the up or down arrow.
- **Smart collections** start with your current filters or a preset. Choose
  **+ Smart Collection**, name it, then add rules with **And** or **Or**.
  Preview the live count before saving. The pencil edits or deletes a collection.
  Existing saved searches work in the same editor.
- **Resume your workspace** when you reopen the same catalog. StarBox remembers
  the search, filters, sort, view, scroll position, and any open project.
  Choose **All Projects** to clear filters and return to the top. Pins, recent
  projects, and workspace preferences stay in local browser or desktop storage
  for that server address. Smart collections are part of the catalog.
- **Health and refresh diff:** projects are **Active** (pushed within 180
  days), **Quiet** (up to 2 years), **Stale** (older), or **Archived**. After
  a refresh, StarBox shows what is new, gone, newly archived, or went stale.
- **Auto-refresh:** star catalogs older than 24 hours refresh quietly when
  you open the app.

### Triage and changes

- **Triage (`t`):** a keyboard queue of projects with no status yet, newest
  star first. Keys `1` to `4` set Want to Try, Using It, Reference, or Dead
  to Me; arrow keys move through the queue.
- **Bulk actions:** turn on **Select** and shift-click to select a range.
  Set the category, status, or tags for all selected projects, compare 2 to 4
  side by side, export the selection as Markdown, or unstar it on GitHub.
- **Changes inbox:** shows new releases for Want to Try and Using It
  projects, plus newly starred, archived, and stale events, with an unread
  badge. Release checks rotate through every tracked project oldest first,
  at most once per project every 24 hours, in groups of 40. Without a token,
  checks stop after 50 per day. A fatal GitHub error pauses checks for 30
  minutes. The Changes dialog shows check coverage.

![StarBox triage queue](docs/screenshots/preview-triage.png)

*Triage queue for the same sample library.*

![StarBox Changes inbox with new release entries](docs/screenshots/preview-changes.png)

*Changes inbox with new releases for tracked projects.*

### Search and inspect

- **Quick Open** (⌘K on Mac or Ctrl+K elsewhere) lists recent projects and
  actions. Type a project, category, collection, or action name. Use the arrow
  keys and Enter to open a result, or Escape to dismiss. You can also choose
  **Actions → Quick Open**.
- **Quick actions** appear on hover or keyboard focus and stay visible on
  touchscreens. Pin a project, copy its GitHub URL or clone command, change
  status, or open GitHub directly from a card.

- **Search:** plain words and quoted phrases match name, description,
  topics, category, language, notes, and tags. Operators: `lang:rust`,
  `cat:ai`, `topic:llm`, `owner:torvalds`, `license:mit`, `status:want`,
  `tag:self-host`, `health:active`, `stars:>1000`, `updated:<90d`,
  `starred:<30d`, `is:self-hosted`, `is:uncertain`, `is:archived`,
  `is:fork`, `has:note`, and `no:tag`. Prefix any term with `-` to negate
  it. Spaces combine requirements within each group. Separate alternatives
  with a spaced `|`, as in `health:stale | is:archived`. Use quotes for
  multiword values such as `lang:"Jupyter Notebook"`.
  Press `/` to focus search and `?` for the operator and shortcut sheet.
- **Detail inspector:** open a project to see a README excerpt, its latest
  release, install commands with copy buttons, and your notes, tags, and
  status.
- **Views and filters:** switch between grid and list views, sort by stars,
  recently starred, recently updated, or name, and filter by language,
  health, or status.
- **Large catalogs:** more cards load as you scroll near the end of the
  grid. **Show More** stays as a manual fallback.

![StarBox detail inspector with notes, README, and install commands](docs/screenshots/preview-detail.png)

*Detail inspector with status, tags, notes, README, and install commands.*

![StarBox list view](docs/screenshots/preview-list.png)

*List view for the same sample library.*

### Export, backups, and GitHub

- **Export and import:** save the catalog as JSON or as a Markdown
  awesome-list grouped by category. JSON exports include the catalog and
  your personal layer: notes, tags, statuses, category overrides, custom
  categories, inbox, and collections. Import checks the file before replacing
  your catalog. An incomplete refresh leaves your previous catalog in place.
- **Conflicting edits** — If another copy saves first, StarBox pauses saving
  and keeps your draft. Choose **Export Edits** to keep a separate copy,
  then **Load Disk Copy** to discard the draft and resume from disk.
- **Restore points:** StarBox writes a sanitized copy of the previous good
  state to `~/.starbox/backups/` on the first change of each UTC day, plus
  one copy before each restore. It keeps the newest 14 copies, up to 64 MB.
  Open **Actions > Restore Points...** or use `starbox backups` and
  `starbox restore <name|latest>`. A restore validates the name and file,
  moves the state version forward, keeps the `.bak` copy, and works when
  `state.json` is corrupt or missing.
- **GitHub write-back:** **Sync Lists** mirrors your categories into private
  GitHub Lists. A matching public list stops sync. Rename it or make it private
  before retrying. GitHub replaces each repo's list membership, so a synced
  repo lands in exactly its category list. **Unstar** removes stars on
  GitHub, and **Undo** stars them again with their notes and tags. Sync
  Lists needs a token with the `user` scope; Unstar and Undo need
  `public_repo`.

### Updates

**Actions > Updates...** shows the running version and checks GitHub
Releases for a newer one. StarBox also runs one silent check at startup and
shows a toast with a **Details** button when a newer release exists. Only a
newer version tag counts as an update. The check reads the latest release
of `Rxngo/starbox` through the GitHub API. Without a saved token it counts
against the unauthenticated rate limit.

In the desktop app, choose **Download and Install** to save pending catalog
changes, download the package for your system, verify its signature and
version, and restart StarBox. Keep the app open until it restarts. Your OS
may request permission to install. The browser version uses the release
page. Desktop builds from v2.22.0 and earlier also need a manual upgrade
to the first release that includes the updater.

## CLI and MCP

The binary is `target/release/starbox` after `cargo build --release` (or
`dist/starbox` after `./build-macos.sh universal`). Put it on your `PATH`,
or replace `starbox` in the examples below with its path. These commands
read the same `~/.starbox/state.json` (or `STARBOX_DATA_DIR`) as the app.

```bash
starbox search <query>       # same operators as the UI; prints up to 30 hits
starbox list --category X --status want --limit N   # default limit 50
starbox show <owner/repo>    # project details and your notes
starbox categories           # category counts
starbox stats                # project and triage counts
starbox changes              # recent inbox entries
starbox backups              # list restore points
starbox restore <name|latest>
starbox mcp                  # MCP server over stdio
```

`--status` accepts `want`, `using`, `reference`, `dead`, or `none`.

The MCP server provides five tools: `search_stars`, `list_categories`,
`get_project`, `catalog_stats`, and `recent_changes`. Point any MCP stdio
client at `starbox mcp`.

## Rate limits and tokens

- **No token:** 60 requests per hour per IP address. This is enough for a
  small catalog or a short list.
- **With a token:** 5,000 requests per hour. A full load of 4,000 stars
  takes 40 requests, so add a token before loading a large catalog.

In the sidebar, open **GitHub Token** and choose **Create a token on
GitHub**. GitHub opens with the name StarBox and the `user` (Sync Lists) and
`public_repo` (Unstar and Undo) boxes ticked; untick both if you only need
the higher rate limit. Use a classic token, not a fine-grained token.
StarBox checks the token when you paste it. A token can also come from the
optional Connect GitHub flow (OAuth device flow; needs
`STARBOX_GITHUB_CLIENT_ID` set to an OAuth app client ID with device flow
enabled) or from the `GITHUB_TOKEN` environment variable.

Tokens stay on your machine and are sent only to `api.github.com`; the
`GITHUB_TOKEN` environment variable is never used for write actions. StarBox
fetches pages four at a time, and ETag caching makes repeat refreshes cheap.
An app launched from Finder does not receive shell environment variables; to
use a token there, paste it in the UI instead.

## How it works

```text
src/main.rs            backend: fetch/enrich, categorization, state, OAuth, HTTP server, CLI, MCP
src/lib.rs             exposes serve()/serve_with_ready() for the desktop shell
static/index.html.tmpl the whole UI, embedded in the binary
static/starbox.svg     the logo, embedded in the binary and served at /logo.svg
desktop/               Tauri shell around the same server and UI
docs/                  install guide and README screenshots
.github/workflows/     manually started Release workflow (macOS universal, Windows x64, Linux amd64 and arm64)
build-desktop.sh       desktop build (macOS .app/.dmg, Linux .deb/.AppImage, Windows NSIS .exe)
build-macos.sh         standalone binary (native or universal)
```

Categorization is scored keyword matching in Rust. An exact topic hit scores
3 points (2 when the keyword is only part of a compound topic), name and
owner hits score 2, and description hits score 1; topic points are capped at
6 per category, and stack or platform topics score 1 so purpose beats
implementation. Ties break by rule order, and a project that scores below 2
goes to **Other**. See `RULES` in `src/main.rs`.

The server binds `127.0.0.1` only. It checks the `Host` and `Origin` headers
and requires the per-launch token for every `/api/*` call. State writes are
atomic, keep a `.bak` copy, and quarantine a corrupt file. Dependencies are
`tiny_http`, `ureq`, `serde`, and `serde_json`, plus Tauri in `desktop/`.
There is no async runtime, no database, and no frontend build step.

Run `cargo test --locked --release` for the Rust tests. To exercise the
embedded UI, run `cargo build --locked` and then `python3 tests/ui.py`
with Python Playwright and Chromium available. These optional browser tests
use temporary catalogs and simulate all GitHub requests.

## Status

StarBox is under active development at version 2.22.0. See
[CHANGELOG.md](CHANGELOG.md) for recent changes. Release packages are built
only when the **Release** workflow is started manually against a version tag
such as `v2.22.0`. The tag must match the version in `Cargo.toml`,
`desktop/src-tauri/Cargo.toml`, and `desktop/src-tauri/tauri.conf.json`.
The workflow builds macOS, Windows, and Linux packages and publishes them
with `SHA256SUMS.txt`. Builds are not notarized or signed with a
developer certificate (the macOS app is ad-hoc signed only).

The desktop updater uses separate Tauri signatures. The release workflow
requires the GitHub Actions secret `TAURI_SIGNING_PRIVATE_KEY` matching the
public key in `desktop/src-tauri/tauri.conf.json`. Keep the private key backed
up outside the repository. Replacing the public key would strand installed
copies that trust the old key. Each versioned release includes `latest.json`
with signed package entries for macOS, Windows, and Linux (AppImage and
Debian). The macOS updater uses the additional `.app.tar.gz` archive.

## License

MIT. See [LICENSE](LICENSE).
