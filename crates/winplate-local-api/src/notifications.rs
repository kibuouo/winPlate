use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use chrono::DateTime;
use regex::Regex;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension as _, Row};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, Mutex as AsyncMutex};
use winplate_core::{
    build_copy_text, create_local_digest, digest_hash, get_actions_for_notification,
    normalize_level, normalize_raw_notification, normalize_source, notification_route,
    severity_for_notification as core_severity_for_notification, DisplaySeverity, LocalDigest,
    Notification, NotificationAction, NotificationSource, RawNotificationInput,
};

use crate::config::{clean_mail_text, truncate_chars, Clock, ConfigProvider};
use crate::db::Database;
use crate::error::LocalApiError;

pub const WINDOWS_FILETIME_EPOCH_MS: i64 = 11_644_473_600_000;
pub const CHATGPT_EVENT_LOOKBACK_MS: i64 = 3 * 24 * 60 * 60 * 1000;
const CHATGPT_MESSAGE_UPDATE_MARKER: &str = "chatgpt_conversation_message_update_applied";

static CHATGPT_TASK_STATUS_RE: OnceLock<Regex> = OnceLock::new();
static CHATGPT_EVENT_FIELD_RE: OnceLock<Regex> = OnceLock::new();
static SHA256_HEX_RE: OnceLock<Regex> = OnceLock::new();
static UUID_RE: OnceLock<Regex> = OnceLock::new();

fn chatgpt_task_status_re() -> &'static Regex {
    CHATGPT_TASK_STATUS_RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?P<title>.+?)[。.]\s*(?P<status>正在运行|运行中|已完成|完成|成功|失败|已停止|已取消|错误|running|completed|complete|done|succeeded|failed|stopped|cancelled|canceled|error)(?:[。.]|\s|$)(?P<summary>.*)$",
        )
        .expect("chatgpt task status regex must compile")
    })
}

fn chatgpt_event_field_re() -> &'static Regex {
    CHATGPT_EVENT_FIELD_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(conversationId|messageId|rendererWindowFocused)=([^\s]+)\b")
            .expect("chatgpt event field regex must compile")
    })
}

fn sha256_hex_re() -> &'static Regex {
    SHA256_HEX_RE.get_or_init(|| Regex::new(r"^[0-9a-f]{64}$").unwrap())
}

fn uuid_re() -> &'static Regex {
    UUID_RE.get_or_init(|| Regex::new(r"^[0-9a-f-]{36}$").unwrap())
}

fn is_chatgpt_running_status(status: &str) -> bool {
    matches!(status, "正在运行" | "运行中" | "running")
}

fn is_chatgpt_failure_status(status: &str) -> bool {
    matches!(
        status,
        "失败"
            | "已停止"
            | "已取消"
            | "错误"
            | "failed"
            | "stopped"
            | "cancelled"
            | "canceled"
            | "error"
    )
}

/// API-facing notification item matching `backend/local-api/winplate_local_api/main.py`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRecord {
    pub id: String,
    pub source: String,
    pub level: String,
    pub title: String,
    pub message: String,
    pub unread: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub external_url: Option<String>,
    pub metadata: Map<String, Value>,
    pub severity: DisplaySeverity,
}

impl NotificationRecord {
    /// Converts this persisted notification row into a canonical `winplate_core::Notification`.
    pub fn to_core_notification(&self, now_ms: i64) -> Notification {
        normalize_raw_notification(
            &RawNotificationInput {
                id: Some(self.id.clone()),
                source: Some(self.source.clone()),
                title: Some(self.title.clone()),
                message: Some(self.message.clone()),
                level: Some(self.level.clone()),
                severity: Some(self.severity.as_str().to_string()),
                created_at: Some(self.created_at),
                updated_at: Some(self.updated_at),
                unread: Some(self.unread),
                external_url: self.external_url.clone(),
                metadata: Some(self.metadata.clone()),
                ..Default::default()
            },
            now_ms,
        )
    }
}

/// API-facing notification summary matching `GET /api/notifications`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationApiSummary {
    pub items: Vec<NotificationRecord>,
    pub latest: Option<NotificationRecord>,
    pub unread_count: usize,
    pub updated_at: i64,
}

/// Parameters for publishing or upserting a notification into `notifications`.
#[derive(Debug, Clone, Default)]
pub struct PublishNotification<'a> {
    pub id: &'a str,
    pub source: &'a str,
    pub title: &'a str,
    pub message: &'a str,
    pub level: &'a str,
    pub created_at: Option<i64>,
    pub external_url: Option<&'a str>,
    pub metadata: Option<Map<String, Value>>,
    pub unread: Option<bool>,
}

/// Incoming notification payload accepted by `POST /api/notifications`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationPayload {
    pub source: String,
    pub title: String,
    pub message: Option<String>,
    #[serde(default = "default_info_level")]
    pub level: String,
    pub external_url: Option<String>,
    pub created_at: Option<i64>,
    pub id: Option<String>,
}

fn default_info_level() -> String {
    "info".to_string()
}

/// Request body for `POST /api/notifications/read-many`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct NotificationReadManyPayload {
    pub ids: Vec<String>,
}

/// Computes display severity (`info | warning | danger`) from a raw notification item using `winplate-core`.
pub fn compute_display_severity(
    source: &str,
    title: &str,
    body: &str,
    level: &str,
    metadata: &Map<String, Value>,
) -> DisplaySeverity {
    let normalized_source = normalize_source(Some(source));
    let mut meta = metadata.clone();
    if normalized_source == NotificationSource::QWeather && !meta.contains_key("lifecycle") {
        if let Some(status) = meta.get("status").and_then(Value::as_str) {
            let lowered = status.trim().to_ascii_lowercase();
            if !lowered.is_empty() {
                meta.insert("lifecycle".to_string(), Value::String(lowered));
            }
        }
    }
    let synthetic = Notification {
        schema_version: 1,
        id: String::new(),
        source: normalized_source,
        source_id: String::new(),
        kind: String::new(),
        title: title.to_string(),
        body: body.to_string(),
        level: normalize_level(Some(level)),
        severity: None,
        created_at: 0,
        unread: true,
        dedupe_key: String::new(),
        meta,
        actions: Vec::new(),
    };
    core_severity_for_notification(&synthetic)
}

/// Single persistence and state boundary for all notification sources.
#[derive(Clone)]
pub struct NotificationManager {
    db: Database,
    clock: Arc<dyn Clock>,
}

impl NotificationManager {
    pub fn new(db: Database, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }

    pub fn normalize_source(source: &str) -> &'static str {
        normalize_source(Some(source)).as_str()
    }

    pub fn normalize_level(level: &str) -> &'static str {
        normalize_level(Some(level)).as_str()
    }

    fn row_to_record(row: &Row<'_>) -> rusqlite::Result<NotificationRecord> {
        let id: String = row.get(0)?;
        let source: String = row.get(1)?;
        let level: String = row.get(2)?;
        let title: String = row.get(3)?;
        let message: String = row.get::<_, Option<String>>(4)?.unwrap_or_default();
        let unread_int: i64 = row.get(5)?;
        let created_at: i64 = row.get(6)?;
        let updated_at: i64 = row.get(7)?;
        let external_url: Option<String> =
            row.get::<_, Option<String>>(8)?.filter(|s| !s.is_empty());
        let metadata_raw: Option<String> = row.get(9)?;
        let metadata = metadata_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|v| match v {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .unwrap_or_default();
        let severity = compute_display_severity(&source, &title, &message, &level, &metadata);

        Ok(NotificationRecord {
            id,
            source,
            level,
            title,
            message,
            unread: unread_int != 0,
            created_at,
            updated_at,
            external_url,
            metadata,
            severity,
        })
    }

    /// Upsert a notification row and return the persisted item.
    pub fn publish(
        &self,
        params_in: PublishNotification<'_>,
    ) -> Result<NotificationRecord, LocalApiError> {
        let conn = self.db.connect()?;
        self.publish_with_connection(&conn, params_in)
    }

    /// Upsert a notification row inside an existing SQLite connection/transaction.
    pub fn publish_with_connection(
        &self,
        conn: &Connection,
        params_in: PublishNotification<'_>,
    ) -> Result<NotificationRecord, LocalApiError> {
        let normalized_source = Self::normalize_source(params_in.source);
        let trimmed_title = truncate_chars(params_in.title.trim(), 180);
        let safe_title = if trimmed_title.is_empty() {
            "WinPlate 通知".to_string()
        } else {
            trimmed_title
        };
        let safe_message = truncate_chars(params_in.message.trim(), 360);
        let safe_level = Self::normalize_level(params_in.level);
        let safe_metadata = params_in.metadata.unwrap_or_default();
        let metadata_json = serde_json::to_string(&safe_metadata)?;
        let now = self.clock.now_ms();
        let created = params_in.created_at.filter(|&v| v != 0).unwrap_or(now);
        let insert_unread: i64 = match params_in.unread {
            None => 1,
            Some(true) => 1,
            Some(false) => 0,
        };
        let unread_update_sql = if params_in.unread.is_some() {
            ", unread = excluded.unread"
        } else {
            ""
        };
        let sql = format!(
            "
            INSERT INTO notifications
            (id, source, level, title, message, unread, created_at, updated_at, external_url, metadata)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(id) DO UPDATE SET
                source = excluded.source,
                level = excluded.level,
                title = excluded.title,
                message = excluded.message,
                updated_at = excluded.updated_at,
                external_url = excluded.external_url,
                metadata = excluded.metadata
                {unread_update_sql}
            "
        );
        conn.execute(
            &sql,
            params![
                params_in.id,
                normalized_source,
                safe_level,
                safe_title,
                safe_message,
                insert_unread,
                created,
                now,
                params_in.external_url,
                metadata_json,
            ],
        )?;
        let record = conn.query_row(
            "
            SELECT id, source, level, title, message, unread, created_at, updated_at, external_url, metadata
            FROM notifications
            WHERE id = ?1
            ",
            params![params_in.id],
            Self::row_to_record,
        )?;
        Ok(record)
    }

    pub fn remove(&self, notification_id: &str) -> Result<(), LocalApiError> {
        let conn = self.db.connect()?;
        conn.execute(
            "DELETE FROM notifications WHERE id = ?1",
            params![notification_id],
        )?;
        Ok(())
    }

    pub fn summary(&self, limit: usize) -> Result<NotificationApiSummary, LocalApiError> {
        let safe_limit = limit.clamp(1, 50);
        let conn = self.db.connect()?;
        let mut stmt = conn.prepare(
            "
            SELECT id, source, level, title, message, unread, created_at, updated_at, external_url, metadata
            FROM notifications
            ORDER BY unread DESC, created_at DESC, updated_at DESC
            LIMIT ?1
            ",
        )?;
        let items: Vec<NotificationRecord> = stmt
            .query_map(params![i64::try_from(safe_limit).unwrap_or(50)], |row| {
                Self::row_to_record(row)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let unread_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM notifications WHERE unread = 1",
            [],
            |row| row.get(0),
        )?;
        let latest = items
            .iter()
            .find(|item| item.unread)
            .or_else(|| items.first())
            .cloned();
        Ok(NotificationApiSummary {
            items,
            latest,
            unread_count: usize::try_from(unread_count.max(0)).unwrap_or(0),
            updated_at: self.clock.now_ms(),
        })
    }

    /// Migrate legacy source aliases so SQL filters operate on canonical source IDs.
    pub fn normalize_persisted_sources(&self) -> Result<usize, LocalApiError> {
        let mut conn = self.db.connect()?;
        let tx = conn.transaction()?;

        let mut notification_updates: Vec<(String, String)> = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT id, source FROM notifications")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (id, source) = row?;
                let canonical = Self::normalize_source(&source);
                if canonical != source {
                    notification_updates.push((canonical.to_string(), id));
                }
            }
        }
        let now = self.clock.now_ms();
        if !notification_updates.is_empty() {
            let mut stmt =
                tx.prepare("UPDATE notifications SET source = ?1, updated_at = ?2 WHERE id = ?3")?;
            for (source, id) in &notification_updates {
                stmt.execute(params![source, now, id])?;
            }
        }

        let mut import_updates: Vec<(String, String)> = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT id, source FROM notification_imports")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (id, source) = row?;
                let canonical = Self::normalize_source(&source);
                if canonical != source {
                    import_updates.push((canonical.to_string(), id));
                }
            }
        }
        if !import_updates.is_empty() {
            let mut stmt =
                tx.prepare("UPDATE notification_imports SET source = ?1 WHERE id = ?2")?;
            for (source, id) in &import_updates {
                stmt.execute(params![source, id])?;
            }
        }

        tx.commit()?;
        Ok(notification_updates.len() + import_updates.len())
    }

    pub fn set_unread(&self, notification_id: &str, unread: bool) -> Result<(), LocalApiError> {
        let conn = self.db.connect()?;
        conn.execute(
            "UPDATE notifications SET unread = ?1, updated_at = ?2 WHERE id = ?3",
            params![i64::from(unread), self.clock.now_ms(), notification_id],
        )?;
        Ok(())
    }

    pub fn mark_read(&self, notification_id: &str) -> Result<(), LocalApiError> {
        self.set_unread(notification_id, false)
    }

    pub fn mark_many_read(
        &self,
        notification_ids: &[String],
        allowed_sources: Option<&[&str]>,
    ) -> Result<(), LocalApiError> {
        let ids: Vec<String> = notification_ids
            .iter()
            .map(|v| v.trim().to_string())
            .collect();
        let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
        if ids.is_empty() || ids.iter().any(String::is_empty) || unique.len() != ids.len() {
            return Err(LocalApiError::BadRequest("通知标识无效".to_string()));
        }

        let mut conn = self.db.connect()?;
        let tx = conn.transaction()?;

        let placeholders = (1..=ids.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let select_sql =
            format!("SELECT id, source FROM notifications WHERE id IN ({placeholders})");
        let rows: Vec<(String, String)> = {
            let mut stmt = tx.prepare(&select_sql)?;
            let params_refs: Vec<&dyn rusqlite::ToSql> =
                ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            let mapped = stmt.query_map(params_refs.as_slice(), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };

        if rows.len() != ids.len() {
            return Err(LocalApiError::BadRequest("通知不存在".to_string()));
        }
        if let Some(allowed) = allowed_sources {
            if rows
                .iter()
                .any(|(_, source)| !allowed.contains(&source.as_str()))
            {
                return Err(LocalApiError::BadRequest(
                    "通知来源不允许批量操作".to_string(),
                ));
            }
        }

        let now = self.clock.now_ms();
        let update_placeholders = (2..=ids.len() + 1)
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let update_sql = format!(
            "UPDATE notifications SET unread = 0, updated_at = ?1 WHERE id IN ({update_placeholders})"
        );
        let mut update_params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(ids.len() + 1);
        update_params.push(&now);
        for id in &ids {
            update_params.push(id);
        }
        tx.execute(&update_sql, update_params.as_slice())?;
        tx.commit()?;
        Ok(())
    }

    pub fn unread_ids(&self, source: Option<&str>) -> Result<Vec<String>, LocalApiError> {
        let conn = self.db.connect()?;
        match source {
            Some(src) if !src.trim().is_empty() => {
                let normalized = Self::normalize_source(src);
                let mut stmt =
                    conn.prepare("SELECT id FROM notifications WHERE unread = 1 AND source = ?1")?;
                let ids = stmt
                    .query_map(params![normalized], |row| row.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(ids)
            }
            _ => {
                let mut stmt = conn.prepare("SELECT id FROM notifications WHERE unread = 1")?;
                let ids = stmt
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(ids)
            }
        }
    }

    pub fn mark_all_read(&self) -> Result<(), LocalApiError> {
        let conn = self.db.connect()?;
        conn.execute(
            "UPDATE notifications SET unread = 0, updated_at = ?1 WHERE unread = 1",
            params![self.clock.now_ms()],
        )?;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), LocalApiError> {
        let conn = self.db.connect()?;
        conn.execute("DELETE FROM notifications", [])?;
        Ok(())
    }

    pub fn clear_read(&self) -> Result<(), LocalApiError> {
        let conn = self.db.connect()?;
        conn.execute("DELETE FROM notifications WHERE unread = 0", [])?;
        Ok(())
    }

    /// Mark older unread notifications in the same source family as read.
    pub fn settle_metadata_family(
        &self,
        source: &str,
        family_key: &str,
        current_notification_id: &str,
    ) -> Result<(), LocalApiError> {
        if family_key.is_empty() {
            return Ok(());
        }
        let normalized_source = Self::normalize_source(source);
        let mut conn = self.db.connect()?;
        let tx = conn.transaction()?;
        let settled_ids: Vec<String> = {
            let mut stmt = tx.prepare(
                "
                SELECT id, metadata
                FROM notifications
                WHERE source = ?1 AND unread = 1 AND id != ?2
                ",
            )?;
            let rows = stmt
                .query_map(params![normalized_source, current_notification_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })?;
            let mut ids = Vec::new();
            for row in rows {
                let (id, metadata_raw) = row?;
                let matches_family = metadata_raw
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| {
                        v.get("familyKey")
                            .and_then(Value::as_str)
                            .map(|fk| fk == family_key)
                    })
                    .unwrap_or(false);
                if matches_family {
                    ids.push(id);
                }
            }
            ids
        };

        if !settled_ids.is_empty() {
            let now = self.clock.now_ms();
            let placeholders = (2..=settled_ids.len() + 1)
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "UPDATE notifications SET unread = 0, updated_at = ?1 WHERE id IN ({placeholders})"
            );
            let mut query_params: Vec<&dyn rusqlite::ToSql> =
                Vec::with_capacity(settled_ids.len() + 1);
            query_params.push(&now);
            for id in &settled_ids {
                query_params.push(id);
            }
            tx.execute(&sql, query_params.as_slice())?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Mark unread source notifications absent from the current snapshot as read.
    pub fn settle_stale_source_notifications(
        &self,
        source: &str,
        current_notification_ids: &HashSet<String>,
    ) -> Result<(), LocalApiError> {
        let normalized_source = Self::normalize_source(source);
        let now = self.clock.now_ms();
        let conn = self.db.connect()?;
        let mut sorted_ids: Vec<&str> = current_notification_ids
            .iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .collect();
        sorted_ids.sort_unstable();

        if sorted_ids.is_empty() {
            conn.execute(
                "UPDATE notifications SET unread = 0, updated_at = ?1 WHERE source = ?2 AND unread = 1",
                params![now, normalized_source],
            )?;
        } else {
            let placeholders = (3..=sorted_ids.len() + 2)
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "
                UPDATE notifications
                SET unread = 0, updated_at = ?1
                WHERE source = ?2 AND unread = 1 AND id NOT IN ({placeholders})
                "
            );
            let mut query_params: Vec<&dyn rusqlite::ToSql> =
                Vec::with_capacity(sorted_ids.len() + 2);
            query_params.push(&now);
            query_params.push(&normalized_source);
            for id in &sorted_ids {
                query_params.push(id);
            }
            conn.execute(&sql, query_params.as_slice())?;
        }
        Ok(())
    }

    pub fn was_imported(conn: &Connection, import_id: &str) -> Result<bool, LocalApiError> {
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM notification_imports WHERE id = ?1",
                params![import_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(exists.is_some())
    }

    pub fn record_import(
        conn: &Connection,
        import_id: &str,
        source: &str,
        imported_at: i64,
    ) -> Result<(), LocalApiError> {
        conn.execute(
            "INSERT OR IGNORE INTO notification_imports (id, source, imported_at) VALUES (?1, ?2, ?3)",
            params![import_id, source, imported_at],
        )?;
        Ok(())
    }

    pub fn push_notification(
        &self,
        payload: &NotificationPayload,
    ) -> Result<NotificationRecord, LocalApiError> {
        let source = Self::normalize_source(&payload.source);
        let now = self.clock.now_ms();
        let notification_id = payload
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("{source}:{now}"));
        let title = clean_mail_text(&payload.title, 180);
        let message = clean_mail_text(payload.message.as_deref().unwrap_or(""), 360);
        self.publish(PublishNotification {
            id: &notification_id,
            source,
            title: &title,
            message: &message,
            level: &payload.level,
            created_at: payload.created_at,
            external_url: payload.external_url.as_deref(),
            metadata: None,
            unread: None,
        })
    }

    pub fn mark_development_notifications_read(
        &self,
        ids: &[String],
    ) -> Result<NotificationApiSummary, LocalApiError> {
        let cleaned: Vec<String> = ids.iter().map(|s| s.trim().to_string()).collect();
        let unique: HashSet<&str> = cleaned.iter().map(String::as_str).collect();
        if cleaned.is_empty()
            || cleaned.iter().any(String::is_empty)
            || unique.len() != cleaned.len()
        {
            return Err(LocalApiError::BadRequest("开发通知标识无效".to_string()));
        }
        self.mark_many_read(&cleaned, Some(&["codex", "chatgpt"]))
            .map_err(|err| match err {
                LocalApiError::BadRequest(_) | LocalApiError::Validation(_) => {
                    LocalApiError::BadRequest("只能批量标记开发通知".to_string())
                }
                other => other,
            })?;
        self.summary(50)
    }

    // ---- Importers ----

    /// Sync OpenAI Codex & ChatGPT toast notifications from Windows `wpndatabase.db`.
    pub fn sync_openai_desktop_notifications_from_path(
        &self,
        database_path: &Path,
        limit: usize,
    ) -> Result<(), LocalApiError> {
        if !database_path.exists() {
            return Ok(());
        }
        let safe_limit = limit.clamp(1, 200);
        let Ok(source_conn) = Connection::open_with_flags(
            database_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            return Ok(());
        };
        let _ = source_conn.busy_timeout(Duration::from_millis(200));

        struct ToastRow {
            id: i64,
            payload_bytes: Vec<u8>,
            arrival_raw: Option<i64>,
            primary_id: Option<String>,
        }

        let rows: Vec<ToastRow> = {
            let Ok(mut stmt) = source_conn.prepare(
                "
                SELECT n.Id, n.Payload, n.ArrivalTime, h.PrimaryId
                FROM Notification n
                LEFT JOIN NotificationHandler h ON n.HandlerId = h.RecordId
                WHERE n.Type = 'toast'
                ORDER BY n.ArrivalTime DESC
                LIMIT ?1
                ",
            ) else {
                return Ok(());
            };
            let Ok(mapped) =
                stmt.query_map(params![i64::try_from(safe_limit).unwrap_or(80)], |r| {
                    let id: i64 = r.get(0)?;
                    let payload_val: rusqlite::types::Value = r.get(1)?;
                    let payload_bytes = match payload_val {
                        rusqlite::types::Value::Blob(b) => b,
                        rusqlite::types::Value::Text(s) => s.into_bytes(),
                        _ => Vec::new(),
                    };
                    let arrival_raw: Option<i64> = r.get(2)?;
                    let primary_id: Option<String> = r.get(3)?;
                    Ok(ToastRow {
                        id,
                        payload_bytes,
                        arrival_raw,
                        primary_id,
                    })
                })
            else {
                return Ok(());
            };
            mapped.filter_map(Result::ok).collect()
        };

        let now = self.clock.now_ms();
        let mut target_conn = self.db.connect()?;
        let tx = target_conn.transaction()?;
        for row in rows {
            let Some(source) = openai_notification_source(row.primary_id.as_deref()) else {
                continue;
            };
            let texts = notification_payload_texts(&row.payload_bytes);
            if texts.is_empty() {
                continue;
            }
            let arrival = windows_filetime_to_epoch_ms(row.arrival_raw, now);
            let arrival_key = row
                .arrival_raw
                .map(|v| v.to_string())
                .unwrap_or_else(|| "None".to_string());
            let import_id = format!("windows-toast:{source}:{}:{arrival_key}", row.id);
            if Self::was_imported(&tx, &import_id)? {
                continue;
            }
            let cleaned_title = clean_mail_text(&texts[0], 180);
            let title = if cleaned_title.is_empty() {
                "OpenAI 任务完成".to_string()
            } else {
                cleaned_title
            };
            let message_raw = if texts.len() > 1 {
                texts[1..].join("\n")
            } else {
                String::new()
            };
            let message = clean_mail_text(&message_raw, 360);
            let mut meta = Map::new();
            meta.insert(
                "importSource".to_string(),
                Value::String("windows-toast".to_string()),
            );
            self.publish_with_connection(
                &tx,
                PublishNotification {
                    id: &import_id,
                    source,
                    title: &title,
                    message: &message,
                    level: "success",
                    created_at: Some(arrival),
                    external_url: None,
                    metadata: Some(meta),
                    unread: None,
                },
            )?;
            Self::record_import(&tx, &import_id, source, now)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Import ChatGPT desktop UI automation task candidates into `notifications`.
    pub fn import_chatgpt_ui_candidates(
        &self,
        candidates: &[ChatGptUiCandidate],
    ) -> Result<(), LocalApiError> {
        if candidates.is_empty() {
            return Ok(());
        }
        let imported_at = self.clock.now_ms();
        let mut conn = self.db.connect()?;
        let tx = conn.transaction()?;

        for candidate in candidates {
            let import_id = format!("chatgpt-ui:{}", candidate.fingerprint);
            if Self::was_imported(&tx, &import_id)? {
                continue;
            }
            // The desktop app can publish the same completion as a Codex toast. Prefer that
            // source when it carries the identical task title within +/- 5 minutes.
            let duplicate_toast: Option<i64> = tx
                .query_row(
                    "
                    SELECT 1 FROM notifications
                    WHERE source = 'codex' AND title = ?1 AND ABS(created_at - ?2) <= 300000
                    LIMIT 1
                    ",
                    params![candidate.title, imported_at],
                    |r| r.get(0),
                )
                .optional()?;
            let failed = is_chatgpt_failure_status(&candidate.status);
            let level = if failed { "warning" } else { "success" };
            let message = chatgpt_task_message(&candidate.status, &candidate.summary, failed);
            if duplicate_toast.is_none() {
                let mut meta = Map::new();
                meta.insert(
                    "importSource".to_string(),
                    Value::String("chatgpt-ui".to_string()),
                );
                self.publish_with_connection(
                    &tx,
                    PublishNotification {
                        id: &import_id,
                        source: "chatgpt",
                        title: &candidate.title,
                        message: &message,
                        level,
                        created_at: Some(imported_at),
                        external_url: None,
                        metadata: Some(meta),
                        unread: None,
                    },
                )?;
            }
            Self::record_import(&tx, &import_id, "chatgpt", imported_at)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Import ChatGPT desktop log message-update candidates into `notifications`.
    pub fn import_chatgpt_log_candidates(
        &self,
        candidates: &[ChatGptLogCandidate],
    ) -> Result<(), LocalApiError> {
        if candidates.is_empty() {
            return Ok(());
        }
        let imported_at = self.clock.now_ms();
        let mut conn = self.db.connect()?;
        let tx = conn.transaction()?;

        for candidate in candidates {
            let import_id = format!("chatgpt-event:{}", candidate.message_id);
            if Self::was_imported(&tx, &import_id)? {
                continue;
            }
            let short_conv: String = candidate.conversation_id.chars().take(8).collect();
            let title = format!("ChatGPT 对话有新回复 · {short_conv}");
            let message = chatgpt_chat_event_message(candidate.focused);
            let mut meta = Map::new();
            meta.insert(
                "importSource".to_string(),
                Value::String("chatgpt-log".to_string()),
            );
            meta.insert(
                "conversationId".to_string(),
                Value::String(candidate.conversation_id.clone()),
            );
            meta.insert(
                "messageId".to_string(),
                Value::String(candidate.message_id.clone()),
            );
            self.publish_with_connection(
                &tx,
                PublishNotification {
                    id: &import_id,
                    source: "chatgpt",
                    title: &title,
                    message,
                    level: "info",
                    created_at: Some(candidate.created_at),
                    external_url: None,
                    metadata: Some(meta),
                    unread: None,
                },
            )?;
            Self::record_import(&tx, &import_id, "chatgpt", imported_at)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Run all Windows desktop importers using configured paths (no-op on non-Windows).
    pub fn sync_desktop_importers(&self, config: &dyn ConfigProvider) {
        if !cfg!(windows) {
            return;
        }
        if let Some(local_app_data) = config.local_app_data() {
            let wpn_db = PathBuf::from(&local_app_data)
                .join("Microsoft")
                .join("Windows")
                .join("Notifications")
                .join("wpndatabase.db");
            let _ = self.sync_openai_desktop_notifications_from_path(&wpn_db, 80);

            let logs_root = chatgpt_desktop_logs_root(&local_app_data);
            let log_paths = chatgpt_desktop_log_paths(&logs_root, 30);
            let log_candidates =
                collect_chatgpt_log_candidates(&log_paths, self.clock.now_ms(), 80);
            let _ = self.import_chatgpt_log_candidates(&log_candidates);
        }

        let ui_candidates = collect_chatgpt_uia_candidates_with_timeout(Duration::from_secs(4));
        let _ = self.import_chatgpt_ui_candidates(&ui_candidates);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatGptUiCandidate {
    pub title: String,
    pub status: String,
    pub summary: String,
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatGptLogCandidate {
    pub conversation_id: String,
    pub message_id: String,
    pub created_at: i64,
    pub focused: bool,
}

pub fn windows_filetime_to_epoch_ms(value: Option<i64>, fallback_now_ms: i64) -> i64 {
    match value {
        Some(v) if v != 0 => ((v / 10_000) - WINDOWS_FILETIME_EPOCH_MS).max(0),
        _ => fallback_now_ms,
    }
}

pub fn openai_notification_source(primary_id: Option<&str>) -> Option<&'static str> {
    let lowered = primary_id?.to_ascii_lowercase();
    if lowered.contains("openai.codex") {
        Some("codex")
    } else if lowered.contains("openai.chatgpt") || lowered.contains("com.openai.chat") {
        Some("chatgpt")
    } else {
        None
    }
}

pub fn notification_payload_texts(payload: &[u8]) -> Vec<String> {
    if payload.is_empty() {
        return Vec::new();
    }
    let xml_text = String::from_utf8_lossy(payload);
    let Ok(doc) = roxmltree::Document::parse(&xml_text) else {
        return Vec::new();
    };
    let mut texts = Vec::new();
    for node in doc.descendants() {
        if !node.is_element() || node.tag_name().name() != "text" {
            continue;
        }
        let raw: String = node
            .descendants()
            .filter(|n| n.is_text())
            .filter_map(|n| n.text())
            .collect();
        let cleaned = clean_mail_text(&raw, 360);
        if !cleaned.is_empty() {
            texts.push(cleaned);
        }
    }
    texts
}

pub fn chatgpt_task_message(status: &str, summary: &str, failed: bool) -> String {
    let cleaned = clean_mail_text(summary, 360);
    if !cleaned.is_empty() {
        return cleaned;
    }
    if failed {
        format!("ChatGPT 桌面任务{status}")
    } else {
        "已在 ChatGPT 桌面应用中完成".to_string()
    }
}

pub fn chatgpt_chat_event_message(focused: bool) -> &'static str {
    if focused {
        "ChatGPT 对话收到新消息（桌面日志未暴露正文，请在 ChatGPT 中查看）"
    } else {
        "离开 ChatGPT 期间收到新回复（桌面日志未暴露正文，请在 ChatGPT 中查看）"
    }
}

/// Parse raw UIAutomation button names (and optional precomputed fingerprints) into ChatGPT UI task candidates.
pub fn parse_chatgpt_ui_candidates<I>(items: I) -> Vec<ChatGptUiCandidate>
where
    I: IntoIterator<Item = (String, Option<String>)>,
{
    let mut candidates = Vec::new();
    for (raw_name, provided_fp) in items {
        let name = raw_name.trim();
        if name.is_empty() {
            continue;
        }
        let Some(captures) = chatgpt_task_status_re().captures(name) else {
            continue;
        };
        let fingerprint = match provided_fp {
            Some(fp) => fp.trim().to_ascii_lowercase(),
            None => sha256_hex(name.as_bytes()),
        };
        if !sha256_hex_re().is_match(&fingerprint) {
            continue;
        }
        let title = captures
            .name("title")
            .map(|m| clean_mail_text(m.as_str(), 180))
            .unwrap_or_default();
        let status = captures
            .name("status")
            .map(|m| m.as_str().to_lowercase())
            .unwrap_or_default();
        let summary = captures
            .name("summary")
            .map(|m| clean_mail_text(m.as_str(), 360))
            .unwrap_or_default();
        if title.is_empty() || is_chatgpt_running_status(&status) {
            continue;
        }
        candidates.push(ChatGptUiCandidate {
            title,
            status,
            summary,
            fingerprint,
        });
    }
    candidates
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub fn chatgpt_desktop_logs_root(local_app_data: &str) -> PathBuf {
    PathBuf::from(local_app_data)
        .join("Packages")
        .join("OpenAI.Codex_2p2nqsd0c76g0")
        .join("LocalCache")
        .join("Local")
        .join("Codex")
        .join("Logs")
}

pub fn chatgpt_desktop_log_paths(root: &Path, limit: usize) -> Vec<PathBuf> {
    if !root.exists() {
        return Vec::new();
    }
    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    collect_codex_desktop_logs_recursive(root, &mut files);
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    files
        .into_iter()
        .take(limit.clamp(1, 80))
        .map(|(_, path)| path)
        .collect()
}

fn collect_codex_desktop_logs_recursive(dir: &Path, out: &mut Vec<(SystemTime, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_codex_desktop_logs_recursive(&path, out);
        } else if path.is_file() {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if name.starts_with("codex-desktop-") && name.ends_with(".log") {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                out.push((mtime, path));
            }
        }
    }
}

pub fn chatgpt_event_timestamp_ms(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(value.trim())
        .ok()
        .map(|dt| dt.timestamp_millis())
}

pub fn collect_chatgpt_log_candidates(
    paths: &[PathBuf],
    now_ms: i64,
    limit: usize,
) -> Vec<ChatGptLogCandidate> {
    let cutoff = now_ms - CHATGPT_EVENT_LOOKBACK_MS;
    let mut by_message_id: HashMap<String, ChatGptLogCandidate> = HashMap::new();

    for path in paths {
        let Ok(contents) = fs::read_to_string(path) else {
            continue;
        };
        for line in contents.lines() {
            if !line.contains(CHATGPT_MESSAGE_UPDATE_MARKER) {
                continue;
            }
            let Some(ts_token) = line.split_whitespace().next() else {
                continue;
            };
            let Some(timestamp) = chatgpt_event_timestamp_ms(ts_token) else {
                continue;
            };
            if timestamp < cutoff {
                continue;
            }

            let mut conversation_id = String::new();
            let mut message_id = String::new();
            let mut focused = false;
            for cap in chatgpt_event_field_re().captures_iter(line) {
                let key = cap.get(1).map(|m| m.as_str()).unwrap_or("");
                let val = cap.get(2).map(|m| m.as_str()).unwrap_or("");
                if key.eq_ignore_ascii_case("conversationId") {
                    conversation_id = val.to_ascii_lowercase();
                } else if key.eq_ignore_ascii_case("messageId") {
                    message_id = val.to_ascii_lowercase();
                } else if key.eq_ignore_ascii_case("rendererWindowFocused") {
                    focused = val.eq_ignore_ascii_case("true");
                }
            }

            if !uuid_re().is_match(&conversation_id) || !uuid_re().is_match(&message_id) {
                continue;
            }

            by_message_id.insert(
                message_id.clone(),
                ChatGptLogCandidate {
                    conversation_id,
                    message_id,
                    created_at: timestamp,
                    focused,
                },
            );
        }
    }

    let mut result: Vec<ChatGptLogCandidate> = by_message_id.into_values().collect();
    result.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    result.truncate(limit.clamp(1, 200));
    result
}

#[cfg(windows)]
static CHATGPT_UIA_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct InFlightResetGuard(&'static AtomicBool);

impl Drop for InFlightResetGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(any(windows, test))]
fn collect_names_with_in_flight_guard<F>(
    in_flight: &'static AtomicBool,
    timeout: Duration,
    collect: F,
) -> Vec<String>
where
    F: FnOnce() -> Vec<String> + Send + 'static,
{
    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Vec::new();
    }
    let guard = InFlightResetGuard(in_flight);
    let (tx, rx) = std::sync::mpsc::channel();
    let spawn_res = std::thread::Builder::new()
        .name("winplate-chatgpt-uia".to_string())
        .spawn(move || {
            let _guard = guard;
            let names = collect();
            let _ = tx.send(names);
        });
    if spawn_res.is_err() {
        return Vec::new();
    }
    rx.recv_timeout(timeout).unwrap_or_default()
}

#[cfg(windows)]
fn collect_chatgpt_uia_candidates_with_timeout(timeout: Duration) -> Vec<ChatGptUiCandidate> {
    let names = collect_names_with_in_flight_guard(
        &CHATGPT_UIA_IN_FLIGHT,
        timeout,
        collect_chatgpt_uia_button_names,
    );
    parse_chatgpt_ui_candidates(names.into_iter().map(|name| (name, None)))
}

#[cfg(not(windows))]
fn collect_chatgpt_uia_candidates_with_timeout(_timeout: Duration) -> Vec<ChatGptUiCandidate> {
    Vec::new()
}

#[cfg(windows)]
fn collect_chatgpt_uia_button_names() -> Vec<String> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, HWND, LPARAM, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_ButtonControlTypeId,
        UIA_ControlTypePropertyId,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowThreadProcessId, IsWindowVisible, GW_OWNER,
    };

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: `CoInitializeEx` succeeded with `S_OK` or `S_FALSE` on this thread.
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` came from `OpenProcess`.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to `&mut Vec<HWND>` owned by the caller on this thread.
        let targets = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
        let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        if !visible {
            return BOOL(1);
        }
        let unowned = unsafe { GetWindow(hwnd, GW_OWNER) }.is_err();
        if !unowned {
            return BOOL(1);
        }

        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid == 0 {
            return BOOL(1);
        }

        let Ok(process_handle) =
            (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return BOOL(1);
        };
        let _guard = HandleGuard(process_handle);

        let mut buf = vec![0u16; 512];
        let mut len = u32::try_from(buf.len()).unwrap_or(512);
        let ok = unsafe {
            QueryFullProcessImageNameW(
                process_handle,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        };
        if ok.is_err() {
            return BOOL(1);
        }
        let exe_path = String::from_utf16_lossy(&buf[..len as usize]);
        let stem = Path::new(&exe_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if stem.eq_ignore_ascii_case("ChatGPT") {
            targets.push(hwnd);
        }
        BOOL(1)
    }

    let mut hwnds: Vec<HWND> = Vec::new();
    // SAFETY: `hwnds` outlives synchronous `EnumWindows` invocation.
    let _ = unsafe {
        EnumWindows(
            Some(enum_window_proc),
            LPARAM((&mut hwnds as *mut Vec<HWND>) as isize),
        )
    };
    let Some(&hwnd) = hwnds.first() else {
        return Vec::new();
    };

    // SAFETY: Initializing COM on this dedicated worker thread.
    let init_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let should_uninit = init_hr == S_OK || init_hr == S_FALSE;
    if !should_uninit && init_hr != RPC_E_CHANGED_MODE {
        return Vec::new();
    }
    let _com_guard = ComGuard(should_uninit);

    // SAFETY: Creating `CUIAutomation` and walking button descendants of `hwnd`.
    unsafe {
        let Ok(uia): Result<IUIAutomation, _> =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        else {
            return Vec::new();
        };
        let Ok(root) = uia.ElementFromHandle(hwnd) else {
            return Vec::new();
        };
        let Ok(condition) = uia.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_ButtonControlTypeId.0),
        ) else {
            return Vec::new();
        };
        let Ok(buttons) = root.FindAll(TreeScope_Descendants, &condition) else {
            return Vec::new();
        };
        let Ok(len) = buttons.Length() else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for idx in 0..len {
            if let Ok(button) = buttons.GetElement(idx) {
                if let Ok(name) = button.CurrentName() {
                    let s = name.to_string();
                    if !s.is_empty() {
                        names.push(s);
                    }
                }
            }
        }
        names
    }
}

// ---- Notification Detail Service (`detailService.js` parity) ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailMetadataEntry {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationDetail {
    pub kind: String,
    pub title: String,
    pub body: String,
    pub metadata: Vec<DetailMetadataEntry>,
    pub source_payload: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationDetailResponse {
    pub notification: Notification,
    pub detail: NotificationDetail,
    pub actions: Vec<NotificationAction>,
}

pub fn source_label(source: NotificationSource) -> &'static str {
    match source {
        NotificationSource::Mail => "Mail",
        NotificationSource::QWeather => "Weather",
        NotificationSource::Codex => "Codex",
        NotificationSource::ChatGpt => "ChatGPT",
        NotificationSource::GitHub => "GitHub",
        NotificationSource::System => "系统",
        NotificationSource::External => "WinPlate",
    }
}

pub fn weather_lifecycle_label(lifecycle: Option<&str>) -> &'static str {
    match lifecycle {
        Some("resolved") => "已解除",
        Some("upgraded") => "已升级",
        _ => "生效中",
    }
}

fn push_metadata(entries: &mut Vec<DetailMetadataEntry>, label: &str, value: Option<String>) {
    if let Some(val) = value {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            entries.push(DetailMetadataEntry {
                label: label.to_string(),
                value: trimmed.to_string(),
            });
        }
    }
}

pub fn build_fallback_detail(notification: &Notification) -> NotificationDetail {
    let mut metadata = Vec::new();
    push_metadata(
        &mut metadata,
        "来源",
        Some(source_label(notification.source).to_string()),
    );
    push_metadata(
        &mut metadata,
        "状态",
        Some(
            if notification.unread {
                "未读"
            } else {
                "已读"
            }
            .to_string(),
        ),
    );
    push_metadata(
        &mut metadata,
        "级别",
        Some(notification.level.as_str().to_string()),
    );
    let ident = if notification.source_id.is_empty() {
        notification.id.clone()
    } else {
        notification.source_id.clone()
    };
    push_metadata(&mut metadata, "标识", Some(ident));

    NotificationDetail {
        kind: if notification.kind.is_empty() {
            "notification".to_string()
        } else {
            notification.kind.clone()
        },
        title: notification.title.clone(),
        body: if notification.body.is_empty() {
            notification.title.clone()
        } else {
            notification.body.clone()
        },
        metadata,
        source_payload: serde_json::json!({
            "id": notification.id,
            "source": notification.source,
            "sourceId": notification.source_id,
            "meta": notification.meta,
        }),
    }
}

pub fn build_mail_detail(notification: &Notification, message: &Value) -> NotificationDetail {
    let subject = message
        .get("subject")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&notification.title)
        .to_string();
    let fallback_body = if notification.body.is_empty() {
        notification.title.as_str()
    } else {
        notification.body.as_str()
    };
    let body = message
        .get("textBody")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            message
                .get("summary")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(fallback_body)
        .to_string();

    let mut metadata = Vec::new();
    push_metadata(
        &mut metadata,
        "来源",
        Some(source_label(notification.source).to_string()),
    );
    push_metadata(
        &mut metadata,
        "发件人",
        message
            .get("from")
            .and_then(Value::as_str)
            .or_else(|| message.get("sender").and_then(Value::as_str))
            .map(ToOwned::to_owned),
    );
    push_metadata(
        &mut metadata,
        "收件人",
        message
            .get("to")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
    );
    push_metadata(
        &mut metadata,
        "时间",
        message
            .get("date")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
    );
    let unread = message
        .get("unread")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    push_metadata(
        &mut metadata,
        "状态",
        Some(if unread { "未读" } else { "已读" }.to_string()),
    );

    NotificationDetail {
        kind: "mail".to_string(),
        title: subject,
        body,
        metadata,
        source_payload: message.clone(),
    }
}

pub fn build_weather_detail(notification: &Notification, alert: &Value) -> NotificationDetail {
    let title = alert
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&notification.title)
        .to_string();
    let fallback_body = if notification.body.is_empty() {
        notification.title.as_str()
    } else {
        notification.body.as_str()
    };
    let body = alert
        .get("body")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            alert
                .get("message")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(fallback_body)
        .to_string();

    let lifecycle = alert
        .get("lifecycle")
        .and_then(Value::as_str)
        .or_else(|| notification.meta.get("lifecycle").and_then(Value::as_str));
    let risk = alert
        .get("severity")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(notification.level.as_str())
        .to_string();
    let created_at = alert
        .get("createdAt")
        .and_then(Value::as_i64)
        .unwrap_or(notification.created_at);

    let mut metadata = Vec::new();
    push_metadata(
        &mut metadata,
        "来源",
        Some(source_label(notification.source).to_string()),
    );
    push_metadata(
        &mut metadata,
        "状态",
        Some(weather_lifecycle_label(lifecycle).to_string()),
    );
    push_metadata(&mut metadata, "风险", Some(risk));
    push_metadata(&mut metadata, "发布时间", Some(created_at.to_string()));

    NotificationDetail {
        kind: "weather-alert".to_string(),
        title,
        body,
        metadata,
        source_payload: alert.clone(),
    }
}

pub fn enrich_notification_detail_actions(
    notification: &Notification,
    detail: &NotificationDetail,
) -> Vec<NotificationAction> {
    let effective_body = if detail.body.is_empty() {
        notification.body.as_str()
    } else {
        detail.body.as_str()
    };
    let effective_title = if detail.title.is_empty() {
        notification.title.as_str()
    } else {
        detail.title.as_str()
    };
    get_actions_for_notification(
        &notification.id,
        notification.source,
        &notification.source_id,
        &notification.title,
        effective_body,
        notification.unread,
    )
    .into_iter()
    .map(|mut action| {
        if action.kind == "copy" {
            action.payload.insert(
                "text".to_string(),
                Value::String(build_copy_text(effective_title, effective_body)),
            );
        }
        action
    })
    .collect()
}

pub fn attach_detail_resolver_error(
    mut detail: NotificationDetail,
    err_message: &str,
) -> NotificationDetail {
    push_metadata(
        &mut detail.metadata,
        "详情状态",
        Some("源模块暂不可用，已显示通知正文".to_string()),
    );
    if let Value::Object(ref mut obj) = detail.source_payload {
        obj.insert(
            "resolverError".to_string(),
            Value::String(err_message.to_string()),
        );
    }
    detail
}

pub fn normalize_navigation_action(
    action: &Value,
    notification: &Notification,
) -> Result<NotificationAction, LocalApiError> {
    let Some(obj) = action.as_object() else {
        return Err(LocalApiError::BadRequest(
            "Notification action must be an object".to_string(),
        ));
    };
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !matches!(kind, "view" | "navigate" | "copy" | "markRead") {
        return Err(LocalApiError::BadRequest(
            "Unsupported notification action type".to_string(),
        ));
    }
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let label = obj
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut payload = obj
        .get("payload")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if kind == "navigate" {
        let fallback_route = notification_route(notification.source, &notification.source_id);
        let module_id = payload
            .get("moduleId")
            .cloned()
            .filter(|v| !v.is_null())
            .or_else(|| {
                fallback_route
                    .as_ref()
                    .map(|r| Value::String(r.module_id.clone()))
            })
            .unwrap_or(Value::Null);
        let section = payload
            .get("section")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| fallback_route.as_ref().map(|r| r.section.clone()))
            .unwrap_or_else(|| "Notifications".to_string());
        let mut nav_payload = Map::new();
        nav_payload.insert("moduleId".to_string(), module_id);
        nav_payload.insert("section".to_string(), Value::String(section));
        nav_payload.insert(
            "source".to_string(),
            Value::String(notification.source.as_str().to_string()),
        );
        nav_payload.insert(
            "sourceId".to_string(),
            Value::String(notification.source_id.clone()),
        );
        nav_payload.insert(
            "notificationId".to_string(),
            Value::String(notification.id.clone()),
        );
        payload = nav_payload;
    } else if kind == "markRead" {
        let nid = payload
            .get("notificationId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&notification.id)
            .to_string();
        let mut read_payload = Map::new();
        read_payload.insert("notificationId".to_string(), Value::String(nid));
        payload = read_payload;
    }

    Ok(NotificationAction {
        id,
        kind: kind.to_string(),
        label,
        payload,
    })
}

// ---- Debounced Digest Summary Service (`summaryService.js` parity) ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DigestSnapshot {
    #[serde(flatten)]
    pub digest: LocalDigest,
    pub generated_at: i64,
    pub source: String,
}

#[derive(Default)]
struct SummaryState {
    current: Option<DigestSnapshot>,
    current_hash: String,
}

type DigestWaiterSender = tokio::sync::oneshot::Sender<Result<DigestSnapshot, String>>;
type PendingWaiters = Arc<std::sync::Mutex<Vec<DigestWaiterSender>>>;

/// Debounced local digest summary builder using `winplate-core`.
pub struct NotificationSummaryService {
    manager: NotificationManager,
    clock: Arc<dyn Clock>,
    debounce: Duration,
    state: Arc<AsyncMutex<SummaryState>>,
    tx: broadcast::Sender<DigestSnapshot>,
    pending_waiters: PendingWaiters,
    timer_generation: Arc<std::sync::Mutex<u64>>,
}

impl NotificationSummaryService {
    pub fn new(manager: NotificationManager, clock: Arc<dyn Clock>, debounce: Duration) -> Self {
        let (tx, _rx) = broadcast::channel(32);
        Self {
            manager,
            clock,
            debounce,
            state: Arc::new(AsyncMutex::new(SummaryState::default())),
            tx,
            pending_waiters: Arc::new(std::sync::Mutex::new(Vec::new())),
            timer_generation: Arc::new(std::sync::Mutex::new(0)),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DigestSnapshot> {
        self.tx.subscribe()
    }

    pub async fn get_digest(&self) -> Result<DigestSnapshot, LocalApiError> {
        {
            let guard = self.state.lock().await;
            if let Some(current) = &guard.current {
                return Ok(current.clone());
            }
        }
        self.refresh_now(false).await
    }

    pub async fn refresh_now(&self, force: bool) -> Result<DigestSnapshot, LocalApiError> {
        let mut guard = self.state.lock().await;
        let manager = self.manager.clone();
        let summary = tokio::task::spawn_blocking(move || manager.summary(50))
            .await
            .map_err(|err| LocalApiError::Internal(format!("Summary db task panicked: {err}")))??;
        let now_ms = self.clock.now_ms();
        let core_items: Vec<Notification> = summary
            .items
            .iter()
            .map(|item| item.to_core_notification(now_ms))
            .collect();
        let hash = digest_hash(&core_items);
        if !force {
            if let Some(current) = &guard.current {
                if guard.current_hash == hash {
                    return Ok(current.clone());
                }
            }
        }
        let generated_at = now_ms;
        let snapshot = DigestSnapshot {
            digest: create_local_digest(&core_items, generated_at),
            generated_at,
            source: "local".to_string(),
        };
        guard.current_hash = hash;
        guard.current = Some(snapshot.clone());
        let _ = self.tx.send(snapshot.clone());
        Ok(snapshot)
    }

    /// Schedule a debounced digest refresh, coalescing burst updates within `debounce`.
    pub fn schedule_refresh(
        self: &Arc<Self>,
    ) -> tokio::sync::oneshot::Receiver<Result<DigestSnapshot, String>> {
        let (wait_tx, wait_rx) = tokio::sync::oneshot::channel();
        if let Ok(mut waiters) = self.pending_waiters.lock() {
            waiters.push(wait_tx);
        }
        let generation = {
            let mut gen_guard = self
                .timer_generation
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *gen_guard += 1;
            *gen_guard
        };

        let this = Arc::clone(self);
        let debounce = self.debounce;
        tokio::spawn(async move {
            if !debounce.is_zero() {
                tokio::time::sleep(debounce).await;
            }
            let current_gen = *this
                .timer_generation
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if current_gen != generation {
                return;
            }
            let result = this.refresh_now(false).await.map_err(|e| e.to_string());
            let waiters = {
                let mut guard = this
                    .pending_waiters
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                std::mem::take(&mut *guard)
            };
            for waiter in waiters {
                let _ = waiter.send(result.clone());
            }
        });
        wait_rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};
    use tempfile::TempDir;

    struct FixedClock(AtomicI64);
    impl FixedClock {
        fn new(ms: i64) -> Self {
            Self(AtomicI64::new(ms))
        }
        fn set(&self, ms: i64) {
            self.0.store(ms, Ordering::SeqCst);
        }
    }
    impl Clock for FixedClock {
        fn now_ms(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn setup_manager(now_ms: i64) -> (TempDir, Database, NotificationManager, Arc<FixedClock>) {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("notifications.db"));
        db.initialize("").unwrap();
        let clock = Arc::new(FixedClock::new(now_ms));
        let manager = NotificationManager::new(db.clone(), clock.clone());
        (dir, db, manager, clock)
    }

    #[test]
    fn all_sources_publish_and_read_through_one_manager() {
        let (_dir, _db, manager, _clock) = setup_manager(1_780_000_000_000);
        for (idx, source) in ["mail", "qweather", "codex", "chatgpt", "github", "system"]
            .into_iter()
            .enumerate()
        {
            manager
                .publish(PublishNotification {
                    id: &format!("{source}:{idx}"),
                    source,
                    title: &format!("{source} update"),
                    level: if source == "qweather" {
                        "warning"
                    } else {
                        "info"
                    },
                    created_at: Some(1_780_000_000_000 + idx as i64),
                    ..Default::default()
                })
                .unwrap();
        }
        let summary = manager.summary(50).unwrap();
        assert_eq!(summary.unread_count, 6);
        let sources: HashSet<&str> = summary.items.iter().map(|i| i.source.as_str()).collect();
        assert_eq!(
            sources,
            HashSet::from(["mail", "qweather", "codex", "chatgpt", "github", "system"])
        );
    }

    #[test]
    fn source_aliases_match_shared_taxonomy() {
        let cases = [
            ("email", "mail"),
            ("openai", "chatgpt"),
            ("weather", "qweather"),
            ("external", "external"),
            ("vendor-alerts", "external"),
            ("", "external"),
        ];
        for (source, expected) in cases {
            assert_eq!(NotificationManager::normalize_source(source), expected);
        }
    }

    #[test]
    fn legacy_source_aliases_migrate_before_sql_filters() {
        let (_dir, db, manager, clock) = setup_manager(1_780_000_000_000);
        let now = clock.now_ms();
        {
            let conn = db.connect().unwrap();
            conn.execute(
                "INSERT INTO notifications VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    "legacy-email",
                    "email",
                    "info",
                    "Legacy mail",
                    "",
                    1,
                    now,
                    now,
                    Option::<String>::None,
                    "{}",
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO notification_imports VALUES (?1, ?2, ?3)",
                params!["legacy-import", "openai", now],
            )
            .unwrap();
        }

        assert_eq!(manager.normalize_persisted_sources().unwrap(), 2);
        assert_eq!(manager.summary(50).unwrap().items[0].source, "mail");
        assert_eq!(
            manager.unread_ids(Some("mail")).unwrap(),
            vec!["legacy-email".to_string()]
        );
        let conn = db.connect().unwrap();
        let imported_src: String = conn
            .query_row(
                "SELECT source FROM notification_imports WHERE id = 'legacy-import'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(imported_src, "chatgpt");
    }

    #[test]
    fn severity_matches_core_semantic_rules() {
        let cases = [
            (
                "qweather",
                "暴雨红色预警",
                "",
                "critical",
                serde_json::json!({"lifecycle": "issued", "severity": "red"}),
                DisplaySeverity::Danger,
            ),
            (
                "qweather",
                "暴雨橙色预警",
                "",
                "warning",
                serde_json::json!({"lifecycle": "issued", "severity": "orange"}),
                DisplaySeverity::Warning,
            ),
            (
                "qweather",
                "高温橙色预警",
                "",
                "critical",
                serde_json::json!({"lifecycle": "issued", "severity": "severe"}),
                DisplaySeverity::Warning,
            ),
            (
                "qweather",
                "大风蓝色预警",
                "",
                "warning",
                serde_json::json!({"lifecycle": "issued"}),
                DisplaySeverity::Info,
            ),
            (
                "qweather",
                "大风预警",
                "",
                "info",
                serde_json::json!({"lifecycle": "issued", "severity": "minor"}),
                DisplaySeverity::Info,
            ),
            (
                "qweather",
                "暴雨红色预警解除",
                "风险降低",
                "success",
                serde_json::json!({"lifecycle": "resolved"}),
                DisplaySeverity::Info,
            ),
            (
                "qweather",
                "天气转多云",
                "",
                "info",
                serde_json::json!({}),
                DisplaySeverity::Info,
            ),
            (
                "mail",
                "新邮件：Launch",
                "",
                "info",
                serde_json::json!({}),
                DisplaySeverity::Info,
            ),
            (
                "codex",
                "Codex 任务完成",
                "",
                "success",
                serde_json::json!({}),
                DisplaySeverity::Info,
            ),
            (
                "chatgpt",
                "ChatGPT 任务完成",
                "",
                "success",
                serde_json::json!({}),
                DisplaySeverity::Info,
            ),
            (
                "codex",
                "Codex 任务失败",
                "",
                "warning",
                serde_json::json!({}),
                DisplaySeverity::Warning,
            ),
            (
                "chatgpt",
                "ChatGPT 任务失败",
                "",
                "warning",
                serde_json::json!({}),
                DisplaySeverity::Warning,
            ),
            (
                "system",
                "系统发生严重错误",
                "",
                "critical",
                serde_json::json!({}),
                DisplaySeverity::Danger,
            ),
            (
                "system",
                "API 连续失败",
                "",
                "warning",
                serde_json::json!({}),
                DisplaySeverity::Danger,
            ),
            (
                "system",
                "核心模块不可用",
                "",
                "critical",
                serde_json::json!({}),
                DisplaySeverity::Danger,
            ),
        ];
        for (source, title, body, level, meta_val, expected) in cases {
            let meta = meta_val.as_object().unwrap().clone();
            assert_eq!(
                compute_display_severity(source, title, body, level, &meta),
                expected,
                "failed for {title}"
            );
        }
    }

    #[test]
    fn imports_codex_and_chatgpt_windows_toasts_from_wpndatabase() {
        let (dir, _db, manager, _clock) = setup_manager(1_780_000_000_000);
        let wpndb = dir.path().join("wpndatabase.db");
        {
            let conn = Connection::open(&wpndb).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE Notification (Id INTEGER, HandlerId INTEGER, Type TEXT, Payload BLOB, ArrivalTime INTEGER);
                CREATE TABLE NotificationHandler (RecordId INTEGER, PrimaryId TEXT);
                ",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO NotificationHandler (RecordId, PrimaryId) VALUES (1, ?1)",
                params!["OpenAI.Codex_2p2nqsd0c76g0!App"],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO NotificationHandler (RecordId, PrimaryId) VALUES (2, ?1)",
                params!["Microsoft.YourPhone_8wekyb3d8bbwe!YourPhoneNotifications_com.openai.chat"],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO Notification (Id, HandlerId, Type, Payload, ArrivalTime) VALUES (101, 1, 'toast', ?1, ?2)",
                params![
                    b"<toast><visual><binding><text>Codex task</text><text>Done cleanly</text></binding></visual></toast>".as_slice(),
                    (1_780_000_000_000_i64 + WINDOWS_FILETIME_EPOCH_MS) * 10_000,
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO Notification (Id, HandlerId, Type, Payload, ArrivalTime) VALUES (102, 2, 'toast', ?1, ?2)",
                params![
                    b"<toast><visual><binding><text>ChatGPT task</text><text>Draft is ready</text></binding></visual></toast>".as_slice(),
                    (1_779_999_999_000_i64 + WINDOWS_FILETIME_EPOCH_MS) * 10_000,
                ],
            )
            .unwrap();
        }

        manager
            .sync_openai_desktop_notifications_from_path(&wpndb, 80)
            .unwrap();
        let summary = manager.summary(50).unwrap();
        assert_eq!(summary.unread_count, 2);
        assert_eq!(summary.latest.as_ref().unwrap().source, "codex");
        assert_eq!(summary.latest.as_ref().unwrap().title, "Codex task");
        let by_source: HashMap<&str, &NotificationRecord> = summary
            .items
            .iter()
            .map(|i| (i.source.as_str(), i))
            .collect();
        assert_eq!(by_source["chatgpt"].title, "ChatGPT task");
        assert_eq!(by_source["chatgpt"].message, "Draft is ready");

        manager.clear().unwrap();
        // Second sync should not re-import already recorded toasts.
        manager
            .sync_openai_desktop_notifications_from_path(&wpndb, 80)
            .unwrap();
        assert!(manager.summary(50).unwrap().items.is_empty());
    }

    #[test]
    fn imports_chatgpt_ui_tasks_with_status_and_dedupe() {
        let (_dir, _db, manager, clock) = setup_manager(1_780_000_000_000);
        // Existing Codex toast with identical title should deduplicate ChatGPT UI candidate.
        manager
            .publish(PublishNotification {
                id: "codex:existing",
                source: "codex",
                title: "重复任务",
                level: "success",
                created_at: Some(clock.now_ms() - 60_000),
                ..Default::default()
            })
            .unwrap();

        let candidates = parse_chatgpt_ui_candidates(vec![
            (
                "论文提纲整理. 已完成. 已生成提纲正文".into(),
                Some("a".repeat(64)),
            ),
            ("失败示例. 失败. 详细错误".into(), Some("b".repeat(64))),
            ("无摘要任务. 已完成".into(), Some("d".repeat(64))),
            ("仍在生成. 正在运行. 中间内容".into(), Some("c".repeat(64))),
            ("重复任务. 已完成. 应被去重".into(), Some("e".repeat(64))),
        ]);
        manager.import_chatgpt_ui_candidates(&candidates).unwrap();
        manager.import_chatgpt_ui_candidates(&candidates).unwrap();

        let summary = manager.summary(50).unwrap();
        let chatgpt_rows: HashSet<(&str, &str, &str)> = summary
            .items
            .iter()
            .filter(|i| i.source == "chatgpt")
            .map(|i| (i.level.as_str(), i.title.as_str(), i.message.as_str()))
            .collect();
        assert_eq!(
            chatgpt_rows,
            HashSet::from([
                ("warning", "失败示例", "详细错误"),
                ("success", "无摘要任务", "已在 ChatGPT 桌面应用中完成"),
                ("success", "论文提纲整理", "已生成提纲正文"),
            ])
        );
    }

    #[test]
    fn imports_chatgpt_desktop_log_message_updates() {
        let (dir, _db, manager, _clock) = setup_manager(1_784_613_600_000);
        let log_path = dir.path().join("codex-desktop-test.log");
        fs::write(
            &log_path,
            [
                "2026-07-21T05:20:51.130Z info chatgpt_pubsub_conversation_update_received",
                "2026-07-21T05:20:51.132Z info chatgpt_conversation_message_update_applied conversationId=6a5efcee-43d4-83ec-9832-a8e3184de36d messageId=aac220d5-2d70-4009-8f6e-ae2d8c299046 rendererWindowFocused=false",
                "2026-07-21T05:27:51.610Z info chatgpt_conversation_message_update_applied conversationId=6a5efcee-43d4-83ec-9832-a8e3184de36d messageId=d0155ef1-e392-4524-ab63-d883e1785c06 rendererWindowFocused=true",
            ]
            .join("\n"),
        )
        .unwrap();

        let candidates = collect_chatgpt_log_candidates(&[log_path], 1_784_613_600_000, 80);
        manager.import_chatgpt_log_candidates(&candidates).unwrap();
        manager.import_chatgpt_log_candidates(&candidates).unwrap();

        let mut items = manager.summary(50).unwrap().items;
        items.sort_by_key(|i| i.created_at);
        assert_eq!(items.len(), 2);
        assert!(items
            .iter()
            .all(|i| i.source == "chatgpt" && i.level == "info"));
        assert!(items
            .iter()
            .all(|i| i.title == "ChatGPT 对话有新回复 · 6a5efcee"));
        assert!(items[0].message.contains("离开 ChatGPT 期间收到新回复"));
        assert!(items[1].message.contains("对话收到新消息"));
    }

    #[test]
    fn mark_development_notifications_read_rejects_non_development_atomically() {
        let (_dir, _db, manager, _clock) = setup_manager(1_780_000_000_000);
        manager
            .publish(PublishNotification {
                id: "codex:one",
                source: "codex",
                title: "Task",
                unread: Some(true),
                ..Default::default()
            })
            .unwrap();
        manager
            .publish(PublishNotification {
                id: "mail:one",
                source: "mail",
                title: "Mail",
                unread: Some(true),
                ..Default::default()
            })
            .unwrap();

        let err = manager
            .mark_development_notifications_read(&["codex:one".into(), "mail:one".into()])
            .unwrap_err();
        assert!(err.to_string().contains("开发通知"));
        assert_eq!(manager.summary(50).unwrap().unread_count, 2);

        manager
            .publish(PublishNotification {
                id: "chatgpt:two",
                source: "chatgpt",
                title: "Task",
                unread: Some(true),
                ..Default::default()
            })
            .unwrap();
        let summary = manager
            .mark_development_notifications_read(&["codex:one".into(), "chatgpt:two".into()])
            .unwrap();
        assert_eq!(summary.unread_count, 1);
    }

    #[tokio::test]
    async fn debounced_summary_service_builds_digest_and_coalesces_refreshes() {
        let (_dir, _db, manager, clock) = setup_manager(10);
        manager
            .publish(PublishNotification {
                id: "codex:1",
                source: "codex",
                title: "Codex 完成",
                message: "测试通过",
                level: "success",
                created_at: Some(1),
                unread: Some(true),
                ..Default::default()
            })
            .unwrap();

        let service = Arc::new(NotificationSummaryService::new(
            manager.clone(),
            clock.clone(),
            Duration::from_millis(15),
        ));
        let mut rx = service.subscribe();

        let first = service.get_digest().await.unwrap();
        assert_eq!(first.source, "local");
        assert_eq!(first.generated_at, 10);
        assert_eq!(first.digest.unread_count, 1);
        assert!(rx.try_recv().is_ok());

        // Same hash does not re-emit even if clock advances.
        clock.set(20);
        let second = service.refresh_now(false).await.unwrap();
        assert_eq!(second.generated_at, 10);
        assert!(rx.try_recv().is_err());

        // Mark read and schedule burst of debounced refreshes -> coalesces into one update.
        manager.mark_all_read().unwrap();
        let r1 = service.schedule_refresh();
        let r2 = service.schedule_refresh();
        let r3 = service.schedule_refresh();
        let (d1, d2, d3) = tokio::join!(r1, r2, r3);
        let digest = d1.unwrap().unwrap();
        assert_eq!(d2.unwrap().unwrap(), digest);
        assert_eq!(d3.unwrap().unwrap(), digest);
        assert_eq!(digest.digest.unread_count, 0);
        assert_eq!(digest.digest.headline, "暂无新通知");
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn uia_in_flight_guard_skips_overlapping_polls_and_resets_after_completion() {
        static TEST_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();

        // Run first poll in a helper thread that hangs until `release_tx` fires.
        let handle = std::thread::spawn(move || {
            collect_names_with_in_flight_guard(
                &TEST_IN_FLIGHT,
                Duration::from_millis(20),
                move || {
                    let _ = started_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(2));
                    vec!["First. 已完成. ok".to_string()]
                },
            )
        });
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        // While first poll is hung, overlapping poll must skip immediately without spawning.
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);
        let skipped = collect_names_with_in_flight_guard(
            &TEST_IN_FLIGHT,
            Duration::from_millis(50),
            move || {
                calls_clone.fetch_add(1, Ordering::SeqCst);
                vec!["Should not run".to_string()]
            },
        );
        assert!(skipped.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let _ = release_tx.send(());
        let _ = handle.join();

        // Wait briefly for worker thread to drop `InFlightResetGuard`.
        for _ in 0..40 {
            if !TEST_IN_FLIGHT.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!TEST_IN_FLIGHT.load(Ordering::Acquire));

        let next =
            collect_names_with_in_flight_guard(&TEST_IN_FLIGHT, Duration::from_millis(200), || {
                vec!["Recovered. 已完成. ok".to_string()]
            });
        assert_eq!(next, vec!["Recovered. 已完成. ok".to_string()]);
    }
}
