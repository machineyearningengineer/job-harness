//! Native SQLite WAL coordinator store shared by the engine and workspace transfers.
use crate::{Error, Result, storage};
use job_harness_domain::{SubmissionLifecycle, SubmissionStatus};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

pub const DB_REL_PATH: &str = "applications/operations/harness.sqlite";
/// Coordinator file of job-harness 0.2.x ledgers. Read never; only detected to explain the mismatch.
const LEGACY_STATE_REL_PATH: &str = "applications/operations/state.json";
const SCHEMA_VERSION: u64 = 1;
const INSTALL: &str = "curl -fsSL https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/scripts/get.sh";

fn sqlite_err(err: rusqlite::Error) -> Error {
    Error::new("io_error", format!("SQLite coordinator error: {err}"))
}

fn db_path(root: &Path) -> Result<PathBuf> {
    let path = storage::safe_path(root, DB_REL_PATH, &["applications"], &[".sqlite"])?;
    storage::reject_symlink_ancestors(&path)?;
    if !path.exists() && root.join(LEGACY_STATE_REL_PATH).exists() {
        return Err(Error::new(
            "unsupported_layout",
            format!(
                "This ledger stores its coordinator in {LEGACY_STATE_REL_PATH}, the job-harness 0.2.x format. job-harness {} needs {DB_REL_PATH}. Open this ledger with job-harness 0.2.0 ({INSTALL} | JOB_HARNESS_VERSION=v0.2.0 sh). There is no automatic conversion; the ledger was not changed.",
                env!("CARGO_PKG_VERSION")
            ),
        ));
    }
    for suffix in ["", "-wal", "-shm"] {
        let candidate = PathBuf::from(format!("{}{suffix}", path.display()));
        if candidate.is_symlink() {
            return Err(Error::new(
                "path_denied",
                "Coordinator SQLite paths must not be symlinks",
            ));
        }
    }
    Ok(path)
}

/// Read schema_version without writing, so a newer ledger is refused before any
/// pragma or DDL touches it.
fn refuse_newer(path: &Path) -> Result<()> {
    let conn =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sqlite_err)?;
    let has_meta = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta'",
            [],
            |_| Ok(()),
        )
        .optional()
        .map_err(sqlite_err)?
        .is_some();
    let found = if has_meta {
        conn.query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sqlite_err)?
    } else {
        None
    };
    match found.and_then(|v| v.parse::<u64>().ok()) {
        Some(found) if found > SCHEMA_VERSION => Err(Error::new(
            "unsupported_layout",
            format!(
                "This ledger uses coordinator schema {found}, written by a newer job-harness; job-harness {} reads schema {SCHEMA_VERSION}. Update job-harness ({INSTALL} | sh) and retry; the ledger was not changed.",
                env!("CARGO_PKG_VERSION")
            ),
        )),
        _ => Ok(()),
    }
}

fn open_connection(path: &Path) -> Result<Connection> {
    if path.is_file() {
        refuse_newer(path)?;
    }
    if let Some(parent) = path.parent() {
        storage::reject_symlink_ancestors(parent)?;
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    let created = !path.exists();
    let conn = Connection::open(path).map_err(sqlite_err)?;
    #[cfg(unix)]
    if created {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    // A commit can grant permission for a single irreversible host action.
    // Sync the WAL before returning, including when another connection keeps it open.
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA fullfsync = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS runs (
             id TEXT PRIMARY KEY,
             operation TEXT NOT NULL,
             status TEXT NOT NULL,
             started_at TEXT NOT NULL,
             payload TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS attempts (
             id TEXT PRIMARY KEY,
             run_id TEXT NOT NULL,
             company TEXT NOT NULL,
             vacancy_url TEXT NOT NULL,
             status TEXT NOT NULL,
             channel TEXT NOT NULL DEFAULT 'portal',
             reserved_at TEXT NOT NULL,
             began_at TEXT,
             payload TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_attempts_status ON attempts(status);
         CREATE INDEX IF NOT EXISTS idx_attempts_began_at ON attempts(began_at);
         CREATE INDEX IF NOT EXISTS idx_attempts_run_id ON attempts(run_id);
         CREATE TABLE IF NOT EXISTS events (
             seq INTEGER PRIMARY KEY AUTOINCREMENT,
             idempotency_key TEXT NOT NULL,
             tool TEXT NOT NULL,
             at TEXT NOT NULL,
             payload TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_events_idempotency ON events(idempotency_key);
         CREATE INDEX IF NOT EXISTS idx_events_tool ON events(tool);
         CREATE INDEX IF NOT EXISTS idx_events_run ON events(json_extract(payload,'$.run_id'));
         CREATE INDEX IF NOT EXISTS idx_events_result_run ON events(json_extract(payload,'$.result.run_id'));
         CREATE TABLE IF NOT EXISTS pending_changes (
             seq INTEGER PRIMARY KEY AUTOINCREMENT,
             path TEXT NOT NULL UNIQUE,
             payload TEXT NOT NULL
         );",
    )
    .map_err(sqlite_err)?;
    Ok(conn)
}

/// SQLite's `-wal`/`-shm`/`-journal` files and the workspace lock change on every
/// read. A change watcher must not count them, or each reload it triggers triggers
/// the next. A write still changes the database itself when it is checkpointed.
pub fn is_read_side_effect(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    name == ".lock"
        || ["-wal", "-shm", "-journal"]
            .iter()
            .any(|s| name.ends_with(s))
}

pub fn init(root: &Path) -> Result<()> {
    let empty = json!({"schema_version":1,"runs":{},"attempts":{},"events":[]});
    save(root, &empty)?;
    checkpoint(root)
}

pub fn checkpoint(root: &Path) -> Result<()> {
    let path = db_path(root)?;
    if !path.is_file() {
        return Ok(());
    }
    let conn = open_connection(&path)?;
    // (busy, WAL frames, frames checkpointed): anything short of a full fold
    // leaves harness.sqlite stale while its -wal file is not committed.
    let (busy, log, done): (i64, i64, i64) = conn
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .map_err(sqlite_err)?;
    if busy != 0 || log != done {
        return Err(Error::new(
            "checkpoint_incomplete",
            format!(
                "Another reader kept the coordinator WAL open ({done} of {log} frames folded); harness.sqlite is not current. Retry when other job-harness processes are idle."
            ),
        ));
    }
    conn.execute_batch("PRAGMA optimize;").map_err(sqlite_err)?;
    Ok(())
}

pub fn parse(root: &Path, value: &Value) -> Result<Value> {
    parse_owned(root, value.clone())
}

fn parse_owned(root: &Path, mut value: Value) -> Result<Value> {
    let invalid = || {
        Error::new(
            "invalid_state",
            "Malformed coordinator record; preserve and repair its exact source",
        )
    };
    if value["schema_version"] != 1
        || !value["runs"].is_object()
        || !value["attempts"].is_object()
        || !value["events"].is_array()
    {
        return Err(invalid());
    }
    for (id, run) in value["runs"].as_object().unwrap() {
        let row = run.as_object().ok_or_else(invalid)?;
        if row.get("id").and_then(Value::as_str) != Some(id.as_str())
            || !row.get("scope").is_some_and(Value::is_object)
        {
            return Err(invalid());
        }
        for key in ["operation", "status", "started_at"] {
            if !row.get(key).is_some_and(Value::is_string) {
                return Err(invalid());
            }
        }
    }
    for (id, attempt) in value["attempts"].as_object().unwrap() {
        let row = attempt.as_object().ok_or_else(invalid)?;
        if row.get("id").and_then(Value::as_str) != Some(id.as_str()) {
            return Err(invalid());
        }
        for key in [
            "run_id",
            "packet_id",
            "record",
            "company",
            "vacancy_url",
            "source",
            "reserved_at",
        ] {
            if !row.get(key).is_some_and(Value::is_string) {
                return Err(invalid());
            }
        }
        SubmissionStatus::parse(&attempt["status"])?;
    }
    for event in value["events"].as_array().unwrap() {
        validate_event(event)?;
    }
    crate::engine::validate_daily_events(&value)
        .map_err(|error| Error::new("invalid_state", error.to_string()))?;
    if let Some(pending) = value.get("pending") {
        if pending.is_null() || pending.as_array().is_some_and(Vec::is_empty) {
            value.as_object_mut().unwrap().remove("pending");
        } else {
            let mut seen = BTreeSet::new();
            for change in pending.as_array().ok_or_else(invalid)? {
                let path = change
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?;
                if !seen.insert(path) {
                    return Err(Error::new(
                        "invalid_state",
                        "Pending journal contains duplicate paths",
                    ));
                }
                journal_path(root, path)?;
                if !change.get("text").is_some_and(Value::is_string)
                    || !change
                        .get("before_sha256")
                        .is_some_and(|v| v.is_null() || v.is_string())
                {
                    return Err(invalid());
                }
            }
        }
    }
    Ok(value)
}

pub fn journal_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = storage::safe_path(
        root,
        relative,
        &["applications", "context"],
        &[".md", ".json"],
    )?;
    storage::reject_symlink_ancestors(&path)?;
    let research = relative
        .strip_prefix("context/companies/")
        .and_then(|name| name.strip_suffix(".json"))
        .is_some_and(|key| {
            key.len() == 64
                && key
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        });
    if research || relative.starts_with("context/intake/") {
        return Ok(path);
    }
    if path.parent() != Some(root.canonicalize()?.join("applications").as_path())
        || path.extension().and_then(|e| e.to_str()) != Some("md")
    {
        return Err(Error::new(
            "path_denied",
            "Journal paths must be canonical vacancy records, company research or explicit intake data",
        ));
    }
    Ok(path)
}

fn validate_event(event: &Value) -> Result<()> {
    if !["idempotency_key", "request_sha256", "tool", "at"]
        .iter()
        .all(|key| event[*key].is_string())
        || !event["result"].is_object()
    {
        return Err(Error::new("invalid_state", "Malformed coordinator event"));
    }
    Ok(())
}

/// Called under the shared workspace lock after header, lifecycle and journal
/// validation. Never use a partial history for mutation or permit checks.
pub(crate) fn event_page(
    root: &Path,
    key: Option<&str>,
    run: Option<&str>,
    after: Option<&str>,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    let stale = || Error::new("stale_cursor", "Event cursor is absent from this history");
    let path = db_path(root)?;
    if !path.is_file() {
        if after.is_some() {
            return Err(stale());
        }
        return Ok(json!({"events":[],"total_matches":0}));
    }
    let conn =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sqlite_err)?;
    let mut predicates = Vec::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(key) = key {
        predicates.push("idempotency_key = ?");
        values.push(key.to_owned().into());
    }
    if let Some(run) = run {
        predicates.push(
            "(json_extract(payload,'$.run_id') = ? OR json_extract(payload,'$.result.run_id') = ?)",
        );
        values.extend([run.to_owned().into(), run.to_owned().into()]);
    }
    if let Some(cursor) = after {
        let seq: i64 = conn
            .query_row(
                "SELECT seq FROM events WHERE idempotency_key = ? ORDER BY seq LIMIT 1",
                [cursor],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_err)?
            .ok_or_else(stale)?;
        predicates.push("seq > ?");
        values.push(seq.into());
    }
    let filter = if predicates.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", predicates.join(" AND "))
    };
    let total: i64 = conn
        .query_row(
            &format!("SELECT count(*) FROM events{filter}"),
            rusqlite::params_from_iter(&values),
            |row| row.get(0),
        )
        .map_err(sqlite_err)?;
    let order = if after.is_some() { "ASC" } else { "DESC" };
    let mut stmt = conn
        .prepare(&format!(
            "SELECT payload FROM events{filter} ORDER BY seq {order} LIMIT ? OFFSET ?"
        ))
        .map_err(sqlite_err)?;
    values.push((limit as i64).into());
    values.push(i64::try_from(offset).unwrap_or(i64::MAX).into());
    let rows = stmt
        .query_map(rusqlite::params_from_iter(&values), |row| {
            row.get::<_, String>(0)
        })
        .map_err(sqlite_err)?;
    let mut events = Vec::new();
    for row in rows {
        let event: Value = serde_json::from_str(&row.map_err(sqlite_err)?)
            .map_err(|_| Error::new("invalid_state", "Malformed event payload"))?;
        validate_event(&event)?;
        events.push(event);
    }
    Ok(json!({"events":events,"total_matches":total}))
}

pub fn load(root: &Path) -> Result<Value> {
    load_inner(root, true)
}

/// Fast read path using SQLite's `idx_events_tool` index to load only mail-lifecycle
/// events (skipping thousands of unrelated historical tool events on read-only queries).
pub fn load_for_read(root: &Path) -> Result<Value> {
    load_inner(root, false)
}

fn load_inner(root: &Path, include_all_events: bool) -> Result<Value> {
    let path = db_path(root)?;
    if !path.is_file() {
        if ["packets", "receipts", "conflicts"]
            .iter()
            .any(|dir| root.join("applications/operations").join(dir).exists())
        {
            return Err(Error::new(
                "invalid_state",
                "Coordinator SQLite database is missing while operational artifacts exist. Restore its exact state backup; never create a fresh coordinator over existing attempts.",
            ));
        }
        return Ok(json!({"schema_version":1,"runs":{},"attempts":{},"events":[]}));
    }
    let conn = open_connection(&path)?;
    let invalid = || {
        Error::new(
            "invalid_state",
            "Malformed SQLite coordinator record; preserve and repair its exact source",
        )
    };

    let mut obj = Map::new();
    let mut stmt = conn
        .prepare("SELECT key, value FROM meta")
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sqlite_err)?;
    for row in rows {
        let (k, v) = row.map_err(sqlite_err)?;
        let parsed: Value = serde_json::from_str(&v).map_err(|_| invalid())?;
        obj.insert(k, parsed);
    }
    // open_connection already refused a newer schema.
    if obj.get("schema_version").and_then(Value::as_u64).is_none() {
        return Err(invalid());
    }

    let mut runs = Map::new();
    let mut stmt = conn
        .prepare("SELECT id, payload FROM runs ORDER BY id")
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sqlite_err)?;
    for row in rows {
        let (id, payload) = row.map_err(sqlite_err)?;
        runs.insert(id, serde_json::from_str(&payload).map_err(|_| invalid())?);
    }
    obj.insert("runs".into(), Value::Object(runs));

    let mut attempts = Map::new();
    let mut stmt = conn
        .prepare("SELECT id, payload FROM attempts ORDER BY id")
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sqlite_err)?;
    for row in rows {
        let (id, payload) = row.map_err(sqlite_err)?;
        attempts.insert(id, serde_json::from_str(&payload).map_err(|_| invalid())?);
    }
    obj.insert("attempts".into(), Value::Object(attempts));

    let mut events = Vec::new();
    let events_sql = if include_all_events {
        "SELECT payload FROM events ORDER BY seq ASC"
    } else {
        "SELECT payload FROM events WHERE tool IN ('daily_update', 'begin_mail_archive', 'record_adapter_result') ORDER BY seq ASC"
    };
    let mut stmt = conn.prepare(events_sql).map_err(sqlite_err)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(sqlite_err)?;
    for row in rows {
        let payload = row.map_err(sqlite_err)?;
        events.push(serde_json::from_str(&payload).map_err(|_| invalid())?);
    }
    obj.insert("events".into(), Value::Array(events));

    let mut pending = Vec::new();
    let mut stmt = conn
        .prepare("SELECT payload FROM pending_changes ORDER BY seq ASC")
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(sqlite_err)?;
    for row in rows {
        let payload = row.map_err(sqlite_err)?;
        pending.push(serde_json::from_str(&payload).map_err(|_| invalid())?);
    }
    if !pending.is_empty() {
        obj.insert("pending".into(), Value::Array(pending));
    }

    parse_owned(root, Value::Object(obj))
}

pub fn save(root: &Path, value: &Value) -> Result<()> {
    let normalized = parse(root, value)?;
    let path = db_path(root)?;
    let mut conn = open_connection(&path)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sqlite_err)?;

    // 1. Meta keys (schema_version + any extra top-level metadata keys)
    let obj = normalized.as_object().unwrap();
    let mut keep_meta = BTreeSet::new();
    for (k, v) in obj {
        if matches!(k.as_str(), "runs" | "attempts" | "events" | "pending") {
            continue;
        }
        keep_meta.insert(k.clone());
        let encoded = serde_json::to_string(v)?;
        tx.execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value WHERE value != excluded.value",
            params![k, encoded],
        )
        .map_err(sqlite_err)?;
    }
    {
        let mut stmt = tx.prepare("SELECT key FROM meta").map_err(sqlite_err)?;
        let existing: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .map_err(sqlite_err)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(sqlite_err)?;
        for key in existing {
            if !keep_meta.contains(&key) {
                tx.execute("DELETE FROM meta WHERE key = ?1", params![key])
                    .map_err(sqlite_err)?;
            }
        }
    }

    // 2. Runs delta upsert
    let mut existing_runs: BTreeMap<String, String> = BTreeMap::new();
    {
        let mut stmt = tx
            .prepare("SELECT id, payload FROM runs")
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(sqlite_err)?;
        for row in rows {
            let (id, payload) = row.map_err(sqlite_err)?;
            existing_runs.insert(id, payload);
        }
    }
    let runs_map = obj["runs"].as_object().unwrap();
    for (id, run) in runs_map {
        let encoded = serde_json::to_string(run)?;
        if existing_runs.get(id) != Some(&encoded) {
            tx.execute(
                "INSERT INTO runs(id, operation, status, started_at, payload)
                 VALUES(?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                    operation = excluded.operation,
                    status = excluded.status,
                    started_at = excluded.started_at,
                    payload = excluded.payload",
                params![
                    id,
                    run["operation"].as_str().unwrap_or_default(),
                    run["status"].as_str().unwrap_or_default(),
                    run["started_at"].as_str().unwrap_or_default(),
                    encoded
                ],
            )
            .map_err(sqlite_err)?;
        }
    }
    for id in existing_runs.keys() {
        if !runs_map.contains_key(id) {
            tx.execute("DELETE FROM runs WHERE id = ?1", params![id])
                .map_err(sqlite_err)?;
        }
    }

    // 3. Attempts delta upsert
    let mut existing_attempts: BTreeMap<String, String> = BTreeMap::new();
    {
        let mut stmt = tx
            .prepare("SELECT id, payload FROM attempts")
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(sqlite_err)?;
        for row in rows {
            let (id, payload) = row.map_err(sqlite_err)?;
            existing_attempts.insert(id, payload);
        }
    }
    let attempts_map = obj["attempts"].as_object().unwrap();
    for (id, attempt) in attempts_map {
        let encoded = serde_json::to_string(attempt)?;
        if existing_attempts.get(id) != Some(&encoded) {
            let channel = attempt
                .get("channel")
                .and_then(Value::as_str)
                .unwrap_or("portal");
            let began_at = attempt.get("began_at").and_then(Value::as_str);
            tx.execute(
                "INSERT INTO attempts(id, run_id, company, vacancy_url, status, channel, reserved_at, began_at, payload)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(id) DO UPDATE SET
                    run_id = excluded.run_id,
                    company = excluded.company,
                    vacancy_url = excluded.vacancy_url,
                    status = excluded.status,
                    channel = excluded.channel,
                    reserved_at = excluded.reserved_at,
                    began_at = excluded.began_at,
                    payload = excluded.payload",
                params![
                    id,
                    attempt["run_id"].as_str().unwrap_or_default(),
                    attempt["company"].as_str().unwrap_or_default(),
                    attempt["vacancy_url"].as_str().unwrap_or_default(),
                    attempt["status"].as_str().unwrap_or_default(),
                    channel,
                    attempt["reserved_at"].as_str().unwrap_or_default(),
                    began_at,
                    encoded
                ],
            )
            .map_err(sqlite_err)?;
        }
    }
    for id in existing_attempts.keys() {
        if !attempts_map.contains_key(id) {
            tx.execute("DELETE FROM attempts WHERE id = ?1", params![id])
                .map_err(sqlite_err)?;
        }
    }

    // 4. Events (fast O(1) append path when existing prefix is unchanged)
    let events_arr = obj["events"].as_array().unwrap();
    let existing_count: usize = tx
        .query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0))
        .map_err(sqlite_err)? as usize;
    let can_append = if existing_count == 0 {
        true
    } else if existing_count <= events_arr.len() {
        let last_payload: Option<String> = tx
            .query_row(
                "SELECT payload FROM events ORDER BY seq DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(sqlite_err)?;
        let expected_last = serde_json::to_string(&events_arr[existing_count - 1])?;
        last_payload.as_deref() == Some(expected_last.as_str())
    } else {
        false
    };

    let start_idx = if can_append {
        existing_count
    } else {
        tx.execute("DELETE FROM events", []).map_err(sqlite_err)?;
        0
    };
    if start_idx < events_arr.len() {
        let mut insert_event = tx
            .prepare(
                "INSERT INTO events(idempotency_key, tool, at, payload) VALUES(?1, ?2, ?3, ?4)",
            )
            .map_err(sqlite_err)?;
        for event in &events_arr[start_idx..] {
            let encoded = serde_json::to_string(event)?;
            insert_event
                .execute(params![
                    event["idempotency_key"].as_str().unwrap_or_default(),
                    event["tool"].as_str().unwrap_or_default(),
                    event["at"].as_str().unwrap_or_default(),
                    encoded
                ])
                .map_err(sqlite_err)?;
        }
    }

    // 5. Pending journal changes
    tx.execute("DELETE FROM pending_changes", [])
        .map_err(sqlite_err)?;
    if let Some(pending) = obj.get("pending").and_then(Value::as_array) {
        let mut insert_pending = tx
            .prepare("INSERT INTO pending_changes(path, payload) VALUES(?1, ?2)")
            .map_err(sqlite_err)?;
        for change in pending {
            let encoded = serde_json::to_string(change)?;
            insert_pending
                .execute(params![
                    change["path"].as_str().unwrap_or_default(),
                    encoded
                ])
                .map_err(sqlite_err)?;
        }
    }

    tx.commit().map_err(sqlite_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_coordinator_connection_syncs_commits_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();
        let path = db_path(dir.path()).unwrap();
        let reader = open_connection(&path).unwrap();
        let writer = open_connection(&path).unwrap();
        for conn in [reader, writer] {
            let mode: i64 = conn
                .query_row("PRAGMA synchronous", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, 2);
            let full: bool = conn
                .query_row("PRAGMA fullfsync", [], |r| r.get(0))
                .unwrap();
            assert!(full);
        }
    }
    #[test]
    fn reads_touch_only_files_a_watcher_ignores() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();
        let ops = dir.path().join("applications/operations");
        let before: BTreeSet<_> = fs::read_dir(&ops)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        let _lock = storage::WorkspaceLock::acquire(dir.path(), false).unwrap();
        load_for_read(dir.path()).unwrap();
        for entry in fs::read_dir(&ops).unwrap() {
            let path = entry.unwrap().path();
            if !before.contains(path.file_name().unwrap()) {
                assert!(is_read_side_effect(&path), "{}", path.display());
            }
        }
        assert!(!is_read_side_effect(&ops.join("harness.sqlite")));
        assert!(!is_read_side_effect(Path::new("applications/acme.md")));
    }
    #[test]
    fn bundled_sqlite_is_past_the_open_close_deadlock() {
        // `jh serve` opens a connection per call; SQLite 3.51.0 and 3.51.1 deadlock
        // when threads open and close the same WAL database at once.
        assert!(
            rusqlite::version_number() >= 3_051_002,
            "{}",
            rusqlite::version()
        );
    }
    #[test]
    fn empty_pending_is_clean_without_changing_source_bytes() {
        let root = tempfile::tempdir().unwrap();
        for pending in [Value::Null, json!([])] {
            let raw = json!({"schema_version":1,"runs":{},"attempts":{},"events":[],"pending":pending,"future":{"a":1}});
            let normalized = parse(root.path(), &raw).unwrap();
            assert!(normalized.get("pending").is_none());
            assert!(raw.get("pending").is_some());
            assert_eq!(normalized["future"], raw["future"]);
        }
        assert!(
            parse(
                root.path(),
                &json!({"schema_version":1,"runs":{},"attempts":{},"events":[],"pending":{}})
            )
            .is_err()
        );
    }
    #[test]
    fn orphaned_operational_artifacts_do_not_reset_history() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("applications/operations/packets")).unwrap();
        assert_eq!(load(root.path()).unwrap_err().code, "invalid_state");
        assert!(!root.path().join(DB_REL_PATH).exists());
    }
    #[test]
    fn legacy_state_json_ledger_names_the_version_it_needs() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join(LEGACY_STATE_REL_PATH);
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, b"{}").unwrap();
        for err in [
            load(root.path()).unwrap_err(),
            save(
                root.path(),
                &json!({"schema_version":1,"runs":{},"attempts":{},"events":[]}),
            )
            .unwrap_err(),
        ] {
            assert_eq!(err.code, "unsupported_layout");
            assert!(
                err.message.contains("JOB_HARNESS_VERSION=v0.2.0"),
                "{}",
                err.message
            );
        }
        assert!(!root.path().join(DB_REL_PATH).exists());
        assert_eq!(fs::read(&legacy).unwrap(), b"{}");
    }
    #[test]
    fn newer_schema_asks_for_an_update_without_writing() {
        let root = tempfile::tempdir().unwrap();
        init(root.path()).unwrap();
        let path = root.path().join(DB_REL_PATH);
        // A newer layout: another journal mode, a changed column, no events table.
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = DELETE;
             UPDATE meta SET value = '2' WHERE key = 'schema_version';
             DROP TABLE attempts; DROP TABLE events;
             CREATE TABLE attempts (id TEXT PRIMARY KEY, lane TEXT NOT NULL);",
        )
        .unwrap();
        drop(conn);
        let before = fs::read(&path).unwrap();
        let empty = json!({"schema_version":1,"runs":{},"attempts":{},"events":[]});
        for err in [
            load(root.path()).unwrap_err(),
            load_for_read(root.path()).unwrap_err(),
            save(root.path(), &empty).unwrap_err(),
            checkpoint(root.path()).unwrap_err(),
        ] {
            assert_eq!(err.code, "unsupported_layout");
            assert!(err.message.contains("schema 2"), "{}", err.message);
            assert!(err.message.contains("get.sh | sh"), "{}", err.message);
        }
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!root.path().join(format!("{DB_REL_PATH}-wal")).exists());
    }
    #[test]
    fn checkpoint_fails_while_a_reader_holds_the_wal() {
        let root = tempfile::tempdir().unwrap();
        init(root.path()).unwrap();
        // A long-lived reader (jh serve, the desktop app) pins an older snapshot,
        // so the frames written after it cannot all be folded into harness.sqlite.
        let reader = Connection::open(root.path().join(DB_REL_PATH)).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM runs;")
            .unwrap();
        let mut s = load(root.path()).unwrap();
        s["runs"]["r1"] = json!({"id":"r1","operation":"apply","status":"running","started_at":"2026-11-23T10:00:00Z","scope":{}});
        save(root.path(), &s).unwrap();
        let err = checkpoint(root.path()).unwrap_err();
        assert_eq!(err.code, "checkpoint_incomplete", "{}", err.message);
        reader.execute_batch("COMMIT").unwrap();
        checkpoint(root.path()).unwrap();
        drop(reader);
    }
    #[test]
    fn sqlite_wal_roundtrip_and_delta_append() {
        let root = tempfile::tempdir().unwrap();
        init(root.path()).unwrap();
        let mut s = load(root.path()).unwrap();
        s["runs"]["r1"] = json!({"id":"r1","operation":"apply","status":"running","started_at":"2026-11-23T10:00:00Z","scope":{}});
        s["events"].as_array_mut().unwrap().push(json!({
            "idempotency_key":"k1","request_sha256":"abc","tool":"start_run","at":"2026-11-23T10:00:00Z","result":{"run_id":"r1"}
        }));
        save(root.path(), &s).unwrap();
        s["events"].as_array_mut().unwrap().push(json!({
            "idempotency_key":"k2","request_sha256":"def","tool":"finish_run","at":"2026-11-23T10:01:00Z","result":{"run_id":"r1"}
        }));
        save(root.path(), &s).unwrap();
        let reloaded = load(root.path()).unwrap();
        assert_eq!(reloaded["runs"]["r1"]["status"], "running");
        assert_eq!(reloaded["events"].as_array().unwrap().len(), 2);
    }
}
