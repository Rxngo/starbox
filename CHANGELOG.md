# Changelog

StarYard (now StarBox) was built Dec 19–20, 2026. The commit history starts
at v2.3. Versions 1.0–2.2 are summarized below.

## 2.22.0

### Find projects faster

- Press **⌘K** on Mac or **Ctrl+K** elsewhere to open recent projects, search
  the full catalog, jump to a category or collection, and run actions.
- **Pin projects** to keep them in the sidebar even when filters hide their
  cards. Drag the grips or focus one and use the arrow keys to reorder pins.
- Hover over a card to pin it, copy its GitHub URL or clone command, change
  its status, or open GitHub. Touchscreens show these actions directly.

### Pick up where you left off

- StarBox remembers your search, filters, sort order, scroll position, and
  open project. Choose **All Projects** to reset the filters and scroll back
  to the top. Pins, recent projects, and workspace preferences stay local
  to the browser or desktop app at the same server address.
- **Smart Collections** add editable rules, presets, and a live match count
  to saved searches. Combine alternatives with `|`, as in
  `health:stale | is:archived`. Existing collections still work.

### Interface and fixes

- Grouped toolbar controls and more compact project rows make better use of
  narrow windows. Triage now has a **Back** button.
- The GitHub token field has an eye button and a **Save** button. StarBox
  now reports browser storage failures instead of claiming the token was saved.

## 2.21.1

### Catalog and backups

- When two copies edit the same catalog, StarBox pauses the conflicting save.
  Use **Export Edits** to keep your changes before choosing **Load Disk Copy**.
  Reopening the same browser and port can also recover edits pending at close.
- Restores wait for pending saves and stop if another copy changed the catalog.
  A damaged catalog can no longer replace a good backup. StarBox reports failures
  to write the backup or flush a save to disk.
- Invalid imports, incomplete refreshes, and failed username changes leave the
  existing catalog in place. A late refresh cannot undo an import or restore.

### GitHub and search

- **Sync Lists** stops if a matching GitHub list is public. It handles more
  than 1,000 projects in batches and retries only unfinished projects.
- Canceling **Unstar** keeps notes and tags. StarBox now checks which projects
  GitHub confirmed before removing them.
- Fixed GitHub issue counts, alerts for projects becoming stale, and alerts
  for a tracked project's first release. Refreshes now save inbox changes once
  per batch.
- Saved collections and the CLI now agree on projects without a status.
  Search for `no:status` or run `starbox list --status none`.

Source builds require Rust 1.89 or later. Release builds now require a matching
version tag and use the same packaging steps for both Linux architectures.

## 2.21.0

### Updates
**Actions → Updates…** shows the running version and checks GitHub Releases
for a newer one. StarBox also runs one silent check at startup and shows a
toast with a Details button when a newer release exists. New `GET /api/update`
route returns the current version plus the latest release (tag, page URL,
publish date, notes capped at 6,000 characters) and an `error` when GitHub
cannot be reached or no release is published. Only a newer numeric tag counts
as an update; other tags are ignored.

### Fix Categories review queue
"Fix Categories" button (`c`) with a count badge opens a queue of close
category calls, biggest stars first: Keep X, Use Y, Choose another
(including custom categories), Back, Skip, Details, Exit. Any stored
override now confirms a call, even when equal to the auto category, so the
card badge, `is:uncertain` (UI/CLI/MCP), and the queue agree; empty or
malformed overrides are ignored. Choosing Auto clears the override and
brings uncertainty back. Open reviews close when the catalog is reloaded.

### Release checks for all tracked projects
Release checks now rotate through every Want/Using project instead of the
first 60: oldest first, 24-hour refresh per project, groups of 40, one pass
at a time, re-reading the catalog between groups. Check times live only in
this browser (`starbox.releaseCheck`), not in synced state. Without a GitHub
token, checks stop at 50 per day with a note; with a token they cover all
due projects. A fatal GitHub error stops the pass and pauses checks for 30
minutes, then checks resume on their own. Failed or omitted projects do not
stall a pass, and only one tab runs a pass at a time. Release alerts store
the release tag on the inbox row to stop duplicate alerts, inbox saves happen
once per group, and the Changes dialog shows progress and coverage. Removed
the old "first 60" toast. The `/api/releases` reply now includes `auth` and
`stopped` (with a `fatal` flag).

### Restore points
State snapshots live in `<data dir>/backups/` as 0600 files written atomically.
StarBox saves one daily copy on the first write of each UTC day using the
previous good state, plus one extra copy before every restore. Snapshots use
the same key allowlist as state saves so tokens and unknown fields never
enter a copy. Only the newest 14 copies are kept, up to 64 MB total. Restoring
validates the name and file, bumps `updated_at` above the current version,
keeps `.bak`, and works when `state.json` is corrupt or missing. A
shape-invalid primary falls back to `.bak`, pending browser edits are saved
before a UI restore, and pruning today's daily copy does not make StarBox
write a second daily copy that UTC day. New
`GET /api/backups` and `POST /api/backups/restore` routes, an **Actions →
Restore Points…** dialog with date, size, project count, and a confirm that
says the current state is saved first, and CLI commands `starbox backups` and
`starbox restore <name|latest>`.

### Auto-load and toolbar polish
More cards load in batches as you scroll near the end of the grid; Show More
stays as a manual fallback. The Worth Another Look section is removed. Sync
Lists, Markdown, Export, and Import move into an Actions dropdown beside the
search bar, and the ? button now matches the Actions button's 40px height.
Grid/List moves next to the Sort dropdown, triage adds a Close button at the
top right, and README documents manual release starts and links the changelog.

## v2.20 — Categorization confidence
Runner-up category stored as `near_category` when the margin is thin;
"near X" badge on cards; `is:uncertain` operator (UI/CLI/MCP).

## v2.19 — Search: quoted phrases + date operators
`"self hosted"` phrases (negatable), `updated:<90d`, `starred:<30d`,
UI/CLI/MCP parity, help sheet updated.

## v2.18 — Frontend flows
Toast queue with action buttons; load in-flight guard (quick-adds queue
during loads); empty-account state naming its source; first-run chrome
disabled; category override Undo; collection delete confirm; compare
headers link to GitHub; release check after adopt.

## v2.17 — Enrich fail-fast
GraphQL auth/rate failures stop immediately instead of falling through to
hundreds of REST repeats; partial GraphQL kept, REST fills only gaps;
120s GraphQL deadline.

## v2.16 — Backend hardening
Upstream body caps; ETag cache writes outside the lock, 0600 tmp files;
proxy warning can't leak credentials; bind errors reported accurately;
malformed `GITHUB_TOKEN` warns; releases per-repo errors; MCP validation.

## v2.15 — CLI polish
No-results message + exit code; `--status` validation; SIGPIPE restored
so `staryard list | head` exits quietly.

## v2.14 — State validation
Only known keys/types persist; future `updated_at` clamped; auto-refresh
failure backs off; empty stars catalogs auto-refresh.

## v2.13 — Small honesty fixes
Copy fallback no longer lies; final edits beacon-sync on quit;
unknown-operator hint; render cap reset; stale error banner cleared.

## v2.12 — Collections & quick-add
Collections capture the full view (category/language/health/status as
operators) and dedupe; menu shortcuts respect modals; quick-add
"Updated" vs "Added" + hidden-by-filters note; export round-trips
sourceKind/username/list.

## v2.11 — Write-back honesty
GraphQL per-alias error accounting (Lists sync no longer overcounts
partial failures) + 2-minute deadline; unstar in-flight guard and
partial-progress removal; select-mode chips/links pick instead of
filtering/navigating.

## v2.10 — Triage & OAuth races
Triage accounting via Set (no double-count); OAuth double-submit and
stale-poll guards; inbox mark-read on open; bulk tag preserved across
renders; GitHub error messages surfaced (secondary rate limit, SSO).

## v2.9 — Bug/flow/error round
Catalog identity commits only on load success; drawer save guard +
legacy note migration; token-clear race; adopt/sync failure handling;
import confirm; force-refresh ETag revalidation; detail 404;
OAuth/export/MCP hardening.

## v2.8 — Search parity & state recovery
Identical search semantics UI/CLI/MCP; corrupt state recovers from
`.bak`; stale-write guard inside the lock; GraphQL renamed-repo fix;
strict CLI parsing; modal focus trap/inert; `?` help sheet.

## v2.7 — Desktop build checks
`build-desktop.sh` prerequisite checks + 1024px icon; manual
force-refresh bypasses cache; enrich stops only on true rate limit.

## v2.6 — Self-hosted facet
Self-hosted badge + `is:self-hosted`; search negation; `owner:` and
`license:` operators.

## v2.5 — Modal & sync integrity
Modal focus/Escape layering; cross-tab sync; unified search matching;
import/export integrity; Downloads export endpoint; stale-state 409;
partial starred-fetch survival.

## v2.4 — Audit round
Per-card override + legacy migration bugs; private GitHub Lists;
env token barred from write endpoints; categorization overhaul
(16 categories: +Communication, Finance & Business, Learning & Lists);
MCP JSON-RPC errors; desktop external links/Reopen/health-poll.

## v2.3 — GitHub write-back
Sync Lists mirrors categories into native GitHub Lists; unstar
(drawer + bulk, confirm + token gate); auto-refresh if catalog >24h old.

## v2.2 — MCP + CLI
`staryard mcp` (stdio JSON-RPC: search_stars, list_categories,
get_project, catalog_stats, recent_changes) and CLI subcommands
(search/list/show/categories/stats/changes) over the same state.

## v2.1 — Menu bar, Changes inbox, collections
Native macOS menu bar + ⌘ shortcuts; Changes inbox/release feed with
unread badge; GraphQL batch enrich; compare view; saved collections.

## v2.0 — macOS-native redesign
Split-view sidebar with material, integrated toolbar, native empty
state, inspector drawer, sheet triage, grouped list view. White primary
button (amber rejected). AGENTS.md + INSTALL.md added.

## v1.9 — Apple HIG pass
Translucent materials on the functional layer only, contrast lift,
title-case controls, reduced-transparency/contrast support.

## v1.8 — Desktop app
Tauri shell: native window (WKWebView, no Electron) around the same
server + UI + `~/.staryard` state; `build-desktop.sh` builds .app/.dmg.

## v1.7 — Bulk actions
Select mode with shift-click ranges; category/status/tag/Markdown bar;
personal data keyed by stable repo ID; ETag disk cache; one button
system (40/32/24px).

## v1.6 — Triage & rediscovery
Keyboard triage queue (1–4 status); Worth Another Look strip; quick-add
paste-URL merge; search operators; render cap; state backup/quarantine;
CSP; `--version`; 1,000-star truncation notice.

## v1.5 — UI polish
Catalog-first layout, fluid type/padding, category chip rail on small
screens, sticky toolbar, category share bar, Grid/List toggle.

## v1.4 — Refresh diff & OAuth
Diff bar (new/gone/archived/stale since last load); custom categories;
Connect GitHub OAuth device flow (needs `STARYARD_GITHUB_CLIENT_ID`).

## v1.3 — Persistence
Catalog/notes/tags/status/overrides sync to `~/.staryard/state.json`
(atomic, 0600; token never stored server-side).

## v1.2 — Audit fixes
Host/Origin local-request guard; install-command shell-metachar filter;
categorization overhaul (13 categories); save-as-you-type drawer notes;
import/storage hardening; tokenized search; mobile fixes.

## v1.1 — Personal layer
Notes/tags/status (Want to Try / Using It / Reference / Dead to Me);
health badges (Active/Quiet/Stale/Archived); detail drawer (README
excerpt, latest release, install commands); Markdown awesome-list
export; JSON export/import carries personal data.

## v1.0 — Initial build
Username or pasted-list import, enrichment (logo/description/stars/
language/topics/license/homepage), auto-categorization by purpose with
manual override, search/language/sort, JSON export/import, optional
token for rate limits. Single Rust binary, embedded UI, dark +
golden-yellow.
