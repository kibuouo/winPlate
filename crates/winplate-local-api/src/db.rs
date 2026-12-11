use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension as _};
use serde_json::{json, Value};

use crate::error::LocalApiError;

pub const CURRENT_SCHEMA_VERSION: i64 = 2;
pub const SCHEMA_VERSION_KEY: &str = "schema_version";
pub const V1_TABLES: [&str; 6] = [
    "status_modules",
    "qweather_usage",
    "qweather_usage_daily",
    "notifications",
    "notification_imports",
    "mail_outline_cache",
];

#[derive(Debug, Clone)]
pub struct Database {
    path: PathBuf,
}

impl Database {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn connect(&self) -> Result<Connection, LocalApiError> {
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|err| {
                LocalApiError::Internal(format!(
                    "Failed to create database directory {}: {err}",
                    parent.display()
                ))
            })?;
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI;
        let conn = Connection::open_with_flags(&self.path, flags)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        Ok(conn)
    }

    /// Initialize schema migrations and seed default status module placeholders.
    pub fn initialize(&self, qweather_location: &str) -> Result<(), LocalApiError> {
        let mut conn = self.connect()?;
        migrate_schema(&mut conn)?;

        let defaults = default_status_modules(qweather_location);
        let tx = conn.transaction()?;
        for (module, payload) in defaults {
            tx.execute(
                "INSERT OR IGNORE INTO status_modules (module, payload) VALUES (?1, ?2)",
                params![module, serde_json::to_string(&payload)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn status_modules(&self) -> Result<BTreeMap<String, Value>, LocalApiError> {
        let conn = self.connect()?;
        let mut stmt =
            conn.prepare("SELECT module, payload FROM status_modules ORDER BY module")?;
        let rows = stmt.query_map([], |row| {
            let module: String = row.get(0)?;
            let payload_str: String = row.get(1)?;
            Ok((module, payload_str))
        })?;

        let mut map = BTreeMap::new();
        for row in rows {
            let (module, payload_str) = row?;
            let val: Value = serde_json::from_str(&payload_str)?;
            map.insert(module, val);
        }
        Ok(map)
    }

    pub fn get_status_module(&self, module: &str) -> Result<Option<Value>, LocalApiError> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare("SELECT payload FROM status_modules WHERE module = ?1")?;
        let mut rows = stmt.query(params![module])?;
        if let Some(row) = rows.next()? {
            let payload_str: String = row.get(0)?;
            match serde_json::from_str::<Value>(&payload_str) {
                Ok(val) => Ok(Some(val)),
                Err(_) => Ok(None),
            }
        } else {
            Ok(None)
        }
    }

    pub fn upsert_status_module(&self, module: &str, payload: &Value) -> Result<(), LocalApiError> {
        let conn = self.connect()?;
        let serialized = serde_json::to_string(payload)?;
        conn.execute(
            "
            INSERT INTO status_modules (module, payload, updated_at)
            VALUES (?1, ?2, CURRENT_TIMESTAMP)
            ON CONFLICT(module) DO UPDATE SET
                payload = excluded.payload,
                updated_at = CURRENT_TIMESTAMP
            ",
            params![module, serialized],
        )?;
        Ok(())
    }

    pub fn record_qweather_request(&self, month: &str, day: &str) -> Result<(), LocalApiError> {
        let mut conn = self.connect()?;
        let tx = conn.transaction()?;
        tx.execute(
            "
            INSERT INTO qweather_usage (month, request_count) VALUES (?1, 1)
            ON CONFLICT(month) DO UPDATE SET request_count = request_count + 1
            ",
            params![month],
        )?;
        tx.execute(
            "
            INSERT INTO qweather_usage_daily (day, request_count) VALUES (?1, 1)
            ON CONFLICT(day) DO UPDATE SET request_count = request_count + 1
            ",
            params![day],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_qweather_usage_counts(
        &self,
        month: &str,
        day: &str,
    ) -> Result<(i64, i64), LocalApiError> {
        let conn = self.connect()?;
        let month_count: i64 = conn
            .query_row(
                "SELECT request_count FROM qweather_usage WHERE month = ?1",
                params![month],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let day_count: i64 = conn
            .query_row(
                "SELECT request_count FROM qweather_usage_daily WHERE day = ?1",
                params![day],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok((month_count, day_count))
    }

    pub fn cached_mail_outline(&self, limit: usize) -> Result<Vec<MailCacheRow>, LocalApiError> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "
            SELECT message_id, thread_id, sender, subject, sent_at, snippet, summary, action, labels, updated_at
            FROM mail_outline_cache
            ORDER BY sent_at DESC
            LIMIT ?1
            ",
        )?;
        let rows = stmt.query_map(params![i64::try_from(limit).unwrap_or(20)], |row| {
            Ok(MailCacheRow {
                message_id: row.get(0)?,
                thread_id: row.get(1)?,
                sender: row.get(2)?,
                subject: row.get(3)?,
                sent_at: row.get(4)?,
                snippet: row.get(5)?,
                summary: row.get(6)?,
                action: row.get(7)?,
                labels_json: row.get(8)?,
                updated_at: row.get(9)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn replace_mail_outline(
        &self,
        entries: &[MailCacheWriteRow],
        updated_at_ms: i64,
    ) -> Result<(), LocalApiError> {
        let mut conn = self.connect()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM mail_outline_cache", [])?;
        {
            let mut stmt = tx.prepare(
                "
                INSERT OR REPLACE INTO mail_outline_cache
                (message_id, thread_id, sender, subject, sent_at, snippet, summary, action, labels, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                ",
            )?;
            for item in entries {
                if item.message_id.is_empty() {
                    continue;
                }
                let labels_json = serde_json::to_string(&item.labels)?;
                stmt.execute(params![
                    item.message_id,
                    item.thread_id,
                    item.sender,
                    item.subject,
                    item.sent_at,
                    item.snippet,
                    item.summary,
                    item.action,
                    labels_json,
                    updated_at_ms,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn update_cached_mail_read_state(
        &self,
        uid: &str,
        unread: bool,
        updated_at_ms: i64,
    ) -> Result<(), LocalApiError> {
        let mut conn = self.connect()?;
        let tx = conn.transaction()?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT labels FROM mail_outline_cache WHERE message_id = ?1",
                params![uid],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(labels_raw) = existing {
            let mut labels: Vec<String> = serde_json::from_str(&labels_raw).unwrap_or_default();
            labels.retain(|label| label != "UNREAD");
            if unread {
                labels.push("UNREAD".to_string());
            }
            let action = if unread { "查看" } else { "归档参考" };
            tx.execute(
                "UPDATE mail_outline_cache SET labels = ?1, action = ?2, updated_at = ?3 WHERE message_id = ?4",
                params![serde_json::to_string(&labels)?, action, updated_at_ms, uid],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailCacheRow {
    pub message_id: String,
    pub thread_id: String,
    pub sender: String,
    pub subject: String,
    pub sent_at: i64,
    pub snippet: String,
    pub summary: String,
    pub action: String,
    pub labels_json: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailCacheWriteRow {
    pub message_id: String,
    pub thread_id: String,
    pub sender: String,
    pub subject: String,
    pub sent_at: i64,
    pub snippet: String,
    pub summary: String,
    pub action: String,
    pub labels: Vec<String>,
}

pub fn default_status_modules(qweather_location: &str) -> [(&'static str, Value); 3] {
    [
        (
            "codex",
            json!({
                "source": "mock",
                "remainingPct": 69,
                "usedPct": 31,
                "resetText": "15:23",
                "windowHours": 5,
                "status": "Normal",
            }),
        ),
        (
            "heart",
            json!({
                "heartRate": null,
                "stepCount": null,
                "activeEnergy": null,
                "unit": "bpm",
                "source": "waiting for iPhone",
                "updatedAt": null,
                "syncState": "waiting",
            }),
        ),
        (
            "weather",
            json!({
                "source": "unconfigured",
                "icon": "101",
                "temperature": "--",
                "condition": "请配置天气位置",
                "location": qweather_location,
            }),
        ),
    ]
}

/// Apply all pending SQLite migrations (v0 -> v1 -> v2) atomically.
pub fn migrate_schema(connection: &mut Connection) -> Result<i64, LocalApiError> {
    migrate_schema_with_steps(connection, &[create_v1_schema, migrate_to_v2])
}

type MigrationFn = fn(&Connection) -> Result<(), LocalApiError>;

fn migrate_schema_with_steps(
    connection: &mut Connection,
    steps: &[MigrationFn],
) -> Result<i64, LocalApiError> {
    if !connection.is_autocommit() {
        return Err(LocalApiError::Internal(
            "WinPlate database migration cannot run inside a transaction".to_string(),
        ));
    }

    let tx = connection.transaction()?;
    create_schema_meta(&tx)?;
    let current_version = match read_schema_version(&tx)? {
        Some(version) => version,
        None => {
            // Databases created before schema_meta existed are either empty or
            // already contain every v1 application table. Treat the latter as
            // v1 so the v2 migration remains idempotent and repairs indexes.
            let mut all_present = true;
            for table in V1_TABLES {
                if !table_exists(&tx, table)? {
                    all_present = false;
                    break;
                }
            }
            let inferred = if all_present { 1 } else { 0 };
            set_schema_version(&tx, inferred)?;
            inferred
        }
    };

    if current_version > CURRENT_SCHEMA_VERSION {
        return Err(LocalApiError::Internal(format!(
            "WinPlate database schema is newer than this application ({current_version} > {CURRENT_SCHEMA_VERSION})"
        )));
    }

    for version in (current_version + 1)..=CURRENT_SCHEMA_VERSION {
        let idx = usize::try_from(version - 1)
            .map_err(|_| LocalApiError::Internal(format!("Invalid migration version {version}")))?;
        let step = steps.get(idx).ok_or_else(|| {
            LocalApiError::Internal(format!("Missing migration step for version {version}"))
        })?;
        step(&tx)?;
        set_schema_version(&tx, version)?;
    }

    tx.commit()?;
    Ok(CURRENT_SCHEMA_VERSION)
}

fn create_schema_meta(conn: &Connection) -> Result<(), LocalApiError> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS schema_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        ",
    )?;
    Ok(())
}

fn create_v1_schema(conn: &Connection) -> Result<(), LocalApiError> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS status_modules (
            module TEXT PRIMARY KEY,
            payload TEXT NOT NULL,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS qweather_usage (
            month TEXT PRIMARY KEY,
            request_count INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS qweather_usage_daily (
            day TEXT PRIMARY KEY,
            request_count INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS notifications (
            id TEXT PRIMARY KEY,
            source TEXT NOT NULL,
            level TEXT NOT NULL,
            title TEXT NOT NULL,
            message TEXT NOT NULL DEFAULT '',
            unread INTEGER NOT NULL DEFAULT 1,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            external_url TEXT
        );
        CREATE TABLE IF NOT EXISTS notification_imports (
            id TEXT PRIMARY KEY,
            source TEXT NOT NULL,
            imported_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS mail_outline_cache (
            message_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            sender TEXT NOT NULL,
            subject TEXT NOT NULL,
            sent_at INTEGER NOT NULL,
            snippet TEXT NOT NULL,
            summary TEXT NOT NULL,
            action TEXT NOT NULL,
            labels TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );
        ",
    )?;
    Ok(())
}

fn migrate_to_v2(conn: &Connection) -> Result<(), LocalApiError> {
    let mut stmt = conn.prepare("PRAGMA table_info(notifications)")?;
    let columns: HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<HashSet<_>, _>>()?;
    if !columns.contains("metadata") {
        conn.execute(
            "ALTER TABLE notifications ADD COLUMN metadata TEXT NOT NULL DEFAULT '{}'",
            [],
        )?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_notifications_unread_created ON notifications (unread, created_at)",
        [],
    )?;
    Ok(())
}

fn table_exists(conn: &Connection, table_name: &str) -> Result<bool, LocalApiError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![table_name],
            |row| row.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

fn set_schema_version(conn: &Connection, version: i64) -> Result<(), LocalApiError> {
    conn.execute(
        "
        INSERT INTO schema_meta (key, value) VALUES (?1, ?2)
        ON CONFLICT(key) DO UPDATE SET value = excluded.value
        ",
        params![SCHEMA_VERSION_KEY, version.to_string()],
    )?;
    Ok(())
}

fn read_schema_version(conn: &Connection) -> Result<Option<i64>, LocalApiError> {
    let mut stmt = conn.prepare("SELECT value FROM schema_meta WHERE key = ?1")?;
    let mut rows = stmt.query(params![SCHEMA_VERSION_KEY])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let raw: String = row.get(0)?;
    let version = raw.trim().parse::<i64>().map_err(|_| {
        LocalApiError::Internal("WinPlate database schema version is invalid".to_string())
    })?;
    if version < 0 {
        return Err(LocalApiError::Internal(
            "WinPlate database schema version cannot be negative".to_string(),
        ));
    }
    Ok(Some(version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn schema_version(conn: &Connection) -> i64 {
        let raw: String = conn
            .query_row(
                "SELECT value FROM schema_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        raw.parse().unwrap()
    }

    #[test]
    fn fresh_database_runs_all_migrations() {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("winplate.db"));
        let mut conn = db.connect().unwrap();

        assert_eq!(migrate_schema(&mut conn).unwrap(), CURRENT_SCHEMA_VERSION);
        assert_eq!(schema_version(&conn), CURRENT_SCHEMA_VERSION);

        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap();
        let tables: HashSet<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for expected in [
            "schema_meta",
            "status_modules",
            "qweather_usage",
            "qweather_usage_daily",
            "notifications",
            "notification_imports",
            "mail_outline_cache",
        ] {
            assert!(tables.contains(expected), "missing table {expected}");
        }

        let mut col_stmt = conn.prepare("PRAGMA table_info(notifications)").unwrap();
        let columns: HashSet<String> = col_stmt
            .query_map([], |r| r.get(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(columns.contains("metadata"));
    }

    #[test]
    fn legacy_database_preserves_rows_while_migrating_to_v2() {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("winplate.db"));
        let mut conn = db.connect().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE status_modules (
                module TEXT PRIMARY KEY,
                payload TEXT NOT NULL,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE notifications (
                id TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                level TEXT NOT NULL,
                title TEXT NOT NULL,
                message TEXT NOT NULL DEFAULT '',
                unread INTEGER NOT NULL DEFAULT 1,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                external_url TEXT
            );
            INSERT INTO notifications (id, source, level, title, created_at, updated_at)
            VALUES ('legacy-1', 'system', 'info', 'Legacy', 1, 1);
            ",
        )
        .unwrap();

        assert_eq!(migrate_schema(&mut conn).unwrap(), CURRENT_SCHEMA_VERSION);
        let (title, metadata): (String, String) = conn
            .query_row(
                "SELECT title, metadata FROM notifications WHERE id = 'legacy-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((title.as_str(), metadata.as_str()), ("Legacy", "{}"));
        assert_eq!(schema_version(&conn), CURRENT_SCHEMA_VERSION);

        let mut idx_stmt = conn.prepare("PRAGMA index_list(notifications)").unwrap();
        let indexes: HashSet<String> = idx_stmt
            .query_map([], |r| r.get(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(indexes.contains("idx_notifications_unread_created"));
    }

    #[test]
    fn repeated_migration_is_idempotent() {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("winplate.db"));
        let mut conn = db.connect().unwrap();

        assert_eq!(migrate_schema(&mut conn).unwrap(), CURRENT_SCHEMA_VERSION);
        assert_eq!(migrate_schema(&mut conn).unwrap(), CURRENT_SCHEMA_VERSION);
        assert_eq!(schema_version(&conn), CURRENT_SCHEMA_VERSION);
    }

    #[test]
    fn future_schema_version_is_rejected() {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("winplate.db"));
        let mut conn = db.connect().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            INSERT INTO schema_meta (key, value) VALUES ('schema_version', '99');
            ",
        )
        .unwrap();

        let err = migrate_schema(&mut conn).unwrap_err();
        assert!(err.to_string().contains("newer than this application"));
        assert_eq!(schema_version(&conn), 99);
    }

    #[test]
    fn failed_migration_rolls_back_schema_changes() {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("winplate.db"));
        let mut conn = db.connect().unwrap();

        fn fail_v2(active: &Connection) -> Result<(), LocalApiError> {
            active.execute("CREATE TABLE migration_probe (value TEXT)", [])?;
            Err(LocalApiError::Internal("migration failed".to_string()))
        }

        let err = migrate_schema_with_steps(&mut conn, &[create_v1_schema, fail_v2]).unwrap_err();
        assert!(err.to_string().contains("migration failed"));

        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap();
        let tables: HashSet<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(!tables.contains("schema_meta"));
        assert!(!tables.contains("migration_probe"));
    }

    #[test]
    fn database_connect_enables_wal_and_normal_synchronous() {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("wal.db"));
        db.initialize("").unwrap();
        let conn = db.connect().unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        let sync_level: i64 = conn
            .query_row("PRAGMA synchronous", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
        assert_eq!(sync_level, 1); // 1 == NORMAL
    }

    #[test]
    fn usage_count_queries_propagate_sqlite_errors_instead_of_swallowing() {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("missing-table.db"));
        // Missing table -> must return Err rather than silently returning (0, 0).
        let err = db
            .get_qweather_usage_counts("2026-12", "2026-12-11")
            .unwrap_err();
        assert!(matches!(err, LocalApiError::Internal(_)));

        // After initialize, missing rows legitimately return (0, 0).
        db.initialize("").unwrap();
        assert_eq!(
            db.get_qweather_usage_counts("2026-12", "2026-12-11")
                .unwrap(),
            (0, 0)
        );
    }
}
