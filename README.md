# ⭐ StarYard

**Your GitHub stars, organized.** StarYard pulls every project you've starred
on GitHub, enriches each one (logo, description, stars, language, topics,
license, health), and sorts them by what they're for: **AI & ML, Emulation,
Games, Dev Tools, Web & Frontend, Mobile, Security, Data & Databases,
Media & Design, System & OS, Automation, Productivity, Communication,
Finance & Business, Learning & Lists, Other** — plus your own custom
categories.

It's a native macOS-style app (split-view sidebar, integrated toolbar) built
in Rust. Local-first: no account, no telemetry, no cloud. Your catalog, notes,
tags, and statuses live in `~/.staryard/state.json` — a file you own.

> Screenshots: `preview.png` (catalog) and `preview-triage.png` (triage mode)
> ship alongside the source zip. (The repo sync is text-only, so images
> aren't committed here.)

## Run it

Installing with an AI agent? See [INSTALL.md](INSTALL.md) for a paste-ready
prompt — it asks standalone app vs browser version first.

**Desktop app (macOS, no browser):**

```bash
./build-desktop.sh
# → desktop/src-tauri/target/release/bundle/macos/StarYard.app
#   desktop/src-tauri/target/release/bundle/dmg/StarYard_*.dmg
```

**Or the single binary + browser UI:**

```bash
cargo run --release        # then open http://127.0.0.1:7878
./build-macos.sh           # standalone binary; `universal` for Intel+ARM via lipo
```

You need [Rust](https://rustup.rs) installed once. Both modes share the same
server, UI, and `~/.staryard` state. The binary isn't installed on your
`PATH` — run it by path (`./target/release/staryard`) or symlink it yourself.

Notes: the desktop bundle is unsigned/unnotarized — fine when you build it
yourself, but a shared `.dmg` will trip Gatekeeper on someone else's Mac.
And a Finder-launched `.app` inherits no shell environment, so env-based
config (`STARYARD_GITHUB_CLIENT_ID` for Connect GitHub, `GITHUB_TOKEN`,
`PORT`) only applies when launched from a terminal; in the app, paste a
token in the UI instead.

## Fill it

1. **My Stars** — type your GitHub username. StarYard pulls everything you've
   starred (up to 1,000, including *when* you starred each one). No login
   needed; starred repos are public.
2. **Paste List** — one `owner/repo` or GitHub URL per line, enriched the
   same way. Or paste any GitHub URL anywhere in the app to quick-add one
   project to your existing catalog.

## What it does

- **Auto-categorization** from topics/name/description, with per-card manual
  override (with Undo) and custom categories — corrections are remembered.
  Borderline calls show a "near X" badge; `is:uncertain` finds them all.
- **Triage mode** (`t`) — keyboard queue through un-annotated projects:
  `1`–`4` set Want to Try / Using It / Reference / Dead to Me.
- **Bulk actions** — Select mode with shift-click ranges; set category,
  status, or tags for many at once, or export the selection.
- **Health badges** — Active / Quiet / Stale / Archived from last-push dates,
  so you can see what's dying. Refresh shows a diff: new, gone, archived,
  went stale since last load.
- **Worth Another Look** — rediscovery strip: want-to-try untouched, starred
  about a year ago, forgotten gems, recently revived.
- **Search operators** — `lang:rust cat:ai cat:dev-tools topic:llm
  owner:torvalds license:mit status:want status:using tag:self-host
  health:active stars:>1000 updated:<90d starred:<30d is:archived is:fork
  is:self-hosted is:uncertain has:note has:tag has:status has:license
  has:homepage no:note no:tag no:status`, combinable with plain words and
  quoted phrases (`"self hosted"`, which also match your tags); prefix any
  operator with `-` to negate it (e.g. `-cat:games`). `/` focuses search,
  `?` opens the operator/shortcut sheet.
- **Detail inspector** — README excerpt, latest release, detected install
  commands with copy buttons, your notes/tags/status.
- **Export** — JSON (full catalog + personal layer, re-importable) and
  Markdown awesome-list grouped by category.
- **Changes inbox** — new releases for projects you marked Want to Try /
  Using It, plus newly starred/archived/stale on refresh, with an unread
  badge. Click an entry to open the project.
- **Saved collections** — pin any search (operators included) in the sidebar
  with a live count.
- **Compare** — select 2–4 projects and compare stars, forks, language,
  license, health, and status side by side.
- **Native menu bar + shortcuts** (desktop) — File/Edit/View/Window menus;
  ⌘F search, ⌘T triage, ⌘R refresh, ⌘E export, ⌘1/⌘2 grid/list. In the
  browser version ⌘F/⌘E work, but ⌘R/⌘T/⌘1/⌘2 are browser-reserved
  (reload / new tab / tab switch) — use `t` for triage there.
- **Agent access (MCP + CLI)** — coding agents can query your library:
  `staryard mcp` serves MCP over stdio (tools: `search_stars`,
  `list_categories`, `get_project`, `catalog_stats`, `recent_changes`), and
  the same binary has CLI subcommands (`search`, `list`, `show`,
  `categories`, `stats`, `changes`) reading `~/.staryard/state.json`
  directly. Add to Claude Code with:
  `claude mcp add staryard -- /path/to/staryard mcp`
- **GitHub write-back** (token with `user` scope) — **Sync Lists** mirrors
  categories into native GitHub Lists, created private (note: GitHub
  replaces each repo's list membership, so synced repos land in exactly
  their category list),
  and **Unstar** (drawer or bulk) removes stars on GitHub for real.
- **Auto-refresh** — a catalog older than 24h refreshes quietly on open.
- **Connect GitHub** — optional OAuth device flow or a pasted token raises
  API limits 60 → 5,000/hr. Tokens stay on your machine, sent only to
  `api.github.com`. ETag caching makes repeat refreshes near-free.

Personal data is keyed by GitHub's stable repo ID, so notes survive repo
renames and transfers.

## GitHub rate limits

Tokenless, GitHub allows 60 API requests/hour per IP — fine for loading your
stars (1 request per 100 repos) or a modest list. A token (pasted, OAuth
device flow, or `GITHUB_TOKEN` env) raises it to 5,000/hour; no scopes needed
for public data. Responses are ETag-cached on disk (`~/.staryard/cache.json`),
so repeat refreshes mostly revalidate with 304s that don't count against the
limit for authorized requests.

## How it works

```
src/main.rs            backend: GitHub fetch/enrich, categorization, state, OAuth
src/lib.rs             exposes serve() for the desktop shell
static/index.html.tmpl the whole UI, embedded into the binary
desktop/               Tauri shell — native window around the same server+UI
```

- `GET  /api/starred?user=NAME` — paginates `api.github.com/users/NAME/starred`
  (with the `star+json` media type, so each repo carries its `starred_at` date)
- `POST /api/enrich` — `{"repos": ["owner/repo", ...]}`, fetched in parallel; with a token, GraphQL batches ~50 repos per request
- `GET  /api/detail?repo=owner/repo` — README excerpt, latest release,
  detected install commands
- `GET/POST /api/state` — catalog + personal layer persisted to
  `~/.staryard/state.json` (atomic writes, backup + corrupt-file quarantine)
- `POST /api/releases` — latest-release check for Want/Using projects
  (feeds the Changes inbox)
- `POST /api/unstar` / `POST /api/lists-sync` — GitHub write-back (token
  with `user` scope; the `GITHUB_TOKEN` env var is never used for writes)
- `GET /api/oauth/status`, `POST /api/oauth/start`, `POST /api/oauth/poll` —
  optional OAuth device flow (needs `STARYARD_GITHUB_CLIENT_ID`)
- `GET  /api/health` — liveness/identity check
- Categorization is scored keyword matching in Rust: exact topics ×3
  (capped), compound-topic word matches ×2, name/owner ×2 (word-boundary,
  camelCase-aware), description ×1, score floor; platform/framework topics
  downweighted so purpose beats implementation (see `RULES` in `main.rs`)

Dependencies are deliberately tiny: `tiny_http`, `ureq`, `serde`, `serde_json`
(+ Tauri for the desktop shell). No async runtime, no database, no frontend
build step. Binds `127.0.0.1` only, with a Host/Origin guard.

## Roadmap

- Release binaries via GitHub Actions
