use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tokio::runtime::Handle;
use tracing::{debug, info};
use winplate_core::{Notification, NotificationAction, NotificationSource, RawNotificationInput};
use winplate_settings::{ServiceSettingsManager, WinPlatePaths};

use crate::config::{Clock, ConfigProvider, SettingsConfigProvider, SystemClock};
use crate::db::Database;
use crate::error::LocalApiError;
use crate::github::{GitHubHttpTransport, GitHubService, ReqwestGitHubTransport};
use crate::mail::{
    ImapMailTransport, MailMarkAllReadResponse, MailMarkUnreadResponse, MailMessageDetail,
    MailOutlineResponse, MailService, MailSettingsResponse, MailTransport,
};
use crate::notifications::{
    attach_detail_resolver_error, build_fallback_detail, build_mail_detail, build_weather_detail,
    enrich_notification_detail_actions, normalize_navigation_action, DigestSnapshot,
    NotificationApiSummary, NotificationDetailResponse, NotificationManager, NotificationPayload,
    NotificationRecord, NotificationSummaryService,
};
use crate::weather::{
    ManualWeatherLocationInput, ReqwestWeatherTransport, WeatherHttpTransport,
    WeatherLocationInput, WeatherService,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackendModuleEntry {
    pub id: &'static str,
    pub title: &'static str,
    pub service: &'static str,
    pub routes: Vec<&'static str>,
}

/// Static backend module registry matching `backend/local-api/winplate_local_api/modules/registry.py`.
pub fn public_modules() -> Vec<BackendModuleEntry> {
    vec![
        BackendModuleEntry {
            id: "github",
            title: "GitHub",
            service: "github",
            routes: vec!["/api/status", "/api/github/refresh"],
        },
        BackendModuleEntry {
            id: "codex",
            title: "Codex",
            service: "electron",
            routes: Vec::new(),
        },
        BackendModuleEntry {
            id: "notifications",
            title: "Notifications",
            service: "notifications",
            routes: vec!["/api/notifications"],
        },
        BackendModuleEntry {
            id: "mail",
            title: "Mail",
            service: "mail",
            routes: vec![
                "/api/mail/outline",
                "/api/mail/refresh",
                "/api/mail/read-all",
            ],
        },
        BackendModuleEntry {
            id: "weather",
            title: "QWeather",
            service: "weather",
            routes: vec!["/api/status", "/api/weather/refresh"],
        },
        BackendModuleEntry {
            id: "heart",
            title: "Health",
            service: "status",
            routes: vec!["/api/status"],
        },
        BackendModuleEntry {
            id: "network",
            title: "Network",
            service: "electron",
            routes: Vec::new(),
        },
    ]
}

/// Unified local API service callable directly from Tauri commands or mounted on Axum.
#[derive(Clone)]
pub struct LocalApiService {
    pub db: Database,
    pub config: Arc<dyn ConfigProvider>,
    pub clock: Arc<dyn Clock>,
    pub notifications: NotificationManager,
    pub summary_service: Arc<NotificationSummaryService>,
    pub mail: Arc<MailService>,
    pub weather: Arc<WeatherService>,
    pub github: Arc<GitHubService>,
}

impl LocalApiService {
    /// Construct the production `LocalApiService` wired to `WinPlatePaths`, live transports, and SQLite.
    pub fn new(paths: WinPlatePaths) -> Result<Self, LocalApiError> {
        let settings_manager = Arc::new(ServiceSettingsManager::new(paths.clone()));
        let config: Arc<dyn ConfigProvider> =
            Arc::new(SettingsConfigProvider::new(paths.clone(), settings_manager));
        let db = Database::new(paths.db_path());
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let mail_transport: Arc<dyn MailTransport> = Arc::new(ImapMailTransport);
        let weather_transport: Arc<dyn WeatherHttpTransport> =
            Arc::new(ReqwestWeatherTransport::new()?);
        let github_transport: Arc<dyn GitHubHttpTransport> =
            Arc::new(ReqwestGitHubTransport::new()?);

        let service = Self::with_dependencies(
            db,
            config,
            clock,
            mail_transport,
            weather_transport,
            github_transport,
        );
        service.startup()?;
        Ok(service)
    }

    /// Construct a `LocalApiService` with explicit dependencies for testing or custom runtime wiring.
    pub fn with_dependencies(
        db: Database,
        config: Arc<dyn ConfigProvider>,
        clock: Arc<dyn Clock>,
        mail_transport: Arc<dyn MailTransport>,
        weather_transport: Arc<dyn WeatherHttpTransport>,
        github_transport: Arc<dyn GitHubHttpTransport>,
    ) -> Self {
        let notifications = NotificationManager::new(db.clone(), clock.clone());
        let summary_service = Arc::new(NotificationSummaryService::new(
            notifications.clone(),
            clock.clone(),
            Duration::from_millis(250),
        ));
        let mail = Arc::new(MailService::new(
            db.clone(),
            config.clone(),
            clock.clone(),
            notifications.clone(),
            mail_transport,
        ));
        let weather = Arc::new(WeatherService::new(
            db.clone(),
            config.clone(),
            clock.clone(),
            notifications.clone(),
            weather_transport,
        ));
        let github = Arc::new(GitHubService::new(
            db.clone(),
            config.clone(),
            clock.clone(),
            github_transport,
        ));

        Self {
            db,
            config,
            clock,
            notifications,
            summary_service,
            mail,
            weather,
            github,
        }
    }

    /// Initialize database schema migrations, seed status modules, and normalize legacy notification sources.
    pub fn startup(&self) -> Result<(), LocalApiError> {
        let loc = self.config.qweather_location();
        self.db.initialize(&loc)?;
        let migrated = self.notifications.normalize_persisted_sources()?;
        info!(db = %self.db.path().display(), migrated, "WinPlate LocalApiService initialized");
        Ok(())
    }

    pub fn health(&self) -> Value {
        json!({ "status": "ok" })
    }

    pub fn modules(&self) -> Value {
        json!({ "modules": public_modules() })
    }

    pub async fn status(&self, force: bool) -> Result<Value, LocalApiError> {
        let db = self.db.clone();
        let mut result = tokio::task::spawn_blocking(move || db.status_modules())
            .await
            .map_err(|err| LocalApiError::Internal(format!("Status db task panicked: {err}")))??;
        let github = self.github.github_status(force).await?;
        result.insert("github".to_string(), github);

        let has_weather_key = !self
            .config
            .effective_service_settings()
            .qweather_api_key
            .trim()
            .is_empty();
        let weather_val = if has_weather_key {
            match self.weather.current_weather_status(force).await {
                Ok(data) => data,
                Err(err) => {
                    let weather = Arc::clone(&self.weather);
                    let msg = err.message().to_string();
                    tokio::task::spawn_blocking(move || {
                        weather.unavailable_weather_status(&msg, "unavailable")
                    })
                    .await
                    .map_err(|e| {
                        LocalApiError::Internal(format!("Weather db task panicked: {e}"))
                    })??
                }
            }
        } else {
            let weather = Arc::clone(&self.weather);
            tokio::task::spawn_blocking(move || {
                weather.unavailable_weather_status("天气实况未配置 API Key", "unconfigured")
            })
            .await
            .map_err(|e| LocalApiError::Internal(format!("Weather db task panicked: {e}")))??
        };
        result.insert("weather".to_string(), weather_val);

        Ok(Value::Object(
            result
                .into_iter()
                .collect::<serde_json::Map<String, Value>>(),
        ))
    }

    // ---- GitHub ----

    pub async fn refresh_github(&self) -> Result<Value, LocalApiError> {
        self.github.github_status(true).await
    }

    pub async fn github_contributions(
        &self,
        date: Option<&str>,
        month: Option<&str>,
    ) -> Result<Value, LocalApiError> {
        self.github
            .github_contribution_detail(None, date, month)
            .await
    }

    pub async fn github_commits(
        &self,
        repository: &str,
        date: Option<&str>,
        month: Option<&str>,
    ) -> Result<Value, LocalApiError> {
        self.github
            .github_repository_commits(None, repository, date, month)
            .await
    }

    // ---- Weather ----

    pub async fn refresh_weather(
        &self,
        location: Option<WeatherLocationInput>,
    ) -> Result<Value, LocalApiError> {
        self.weather.refresh_weather(location).await
    }

    pub async fn search_weather_locations(&self, q: &str) -> Result<Value, LocalApiError> {
        let query = q.trim();
        if query.is_empty() {
            return Ok(json!({ "locations": [] }));
        }
        match self.weather.search_locations(query, 10).await {
            Ok(locations) => Ok(json!({ "locations": locations })),
            Err(err) => Err(LocalApiError::Upstream(format!(
                "城市搜索失败：{}",
                err.message()
            ))),
        }
    }

    pub async fn set_manual_weather_location(
        &self,
        location: ManualWeatherLocationInput,
    ) -> Result<Value, LocalApiError> {
        self.weather.set_manual_weather_location(location).await
    }

    pub fn get_weather_usage(&self) -> Result<Value, LocalApiError> {
        self.weather.qweather_usage()
    }

    pub async fn get_weather_usage_async(&self) -> Result<Value, LocalApiError> {
        let weather = Arc::clone(&self.weather);
        tokio::task::spawn_blocking(move || weather.qweather_usage())
            .await
            .map_err(|err| LocalApiError::Internal(format!("Weather usage task panicked: {err}")))?
    }

    pub async fn refresh_weather_official_usage(&self) -> Result<Value, LocalApiError> {
        self.weather.qweather_official_stats().await
    }

    pub async fn get_weather_alerts(&self) -> Result<Value, LocalApiError> {
        self.weather.get_weather_alerts_route().await
    }

    pub async fn get_weather_alert_detail(&self, alert_id: &str) -> Result<Value, LocalApiError> {
        self.weather.qweather_alert_detail(alert_id).await
    }

    // ---- Mail ----

    pub fn get_mail_settings(&self) -> MailSettingsResponse {
        self.mail.mail_settings()
    }

    pub async fn connect_mail(&self) -> Result<MailSettingsResponse, LocalApiError> {
        self.mail.connect().await
    }

    pub async fn get_mail_outline(&self) -> Result<MailOutlineResponse, LocalApiError> {
        self.mail.outline(false).await
    }

    pub async fn refresh_mail_outline(&self) -> Result<MailOutlineResponse, LocalApiError> {
        self.mail.outline(true).await
    }

    pub async fn mark_mail_messages_read(&self) -> Result<MailMarkAllReadResponse, LocalApiError> {
        self.mail.mark_all_read().await
    }

    pub async fn read_mail_message_detail(
        &self,
        uid: &str,
    ) -> Result<MailMessageDetail, LocalApiError> {
        self.mail.read_message(uid, true).await
    }

    pub async fn mark_mail_message_unread(
        &self,
        uid: &str,
    ) -> Result<MailMarkUnreadResponse, LocalApiError> {
        self.mail.mark_unread(uid).await
    }

    pub async fn get_mail_message_detail(
        &self,
        uid: &str,
    ) -> Result<MailMessageDetail, LocalApiError> {
        self.mail.read_message(uid, false).await
    }

    // ---- Notifications & Digest ----

    pub async fn notification_summary(
        &self,
        limit: usize,
    ) -> Result<NotificationApiSummary, LocalApiError> {
        let notifications = self.notifications.clone();
        let config = self.config.clone();
        let summary = tokio::task::spawn_blocking(move || {
            notifications.sync_desktop_importers(config.as_ref());
            notifications.summary(limit)
        })
        .await
        .map_err(|err| LocalApiError::Internal(format!("Importer task panicked: {err}")))??;

        if Handle::try_current().is_ok() {
            debug!("Scheduling debounced digest refresh after notification summary query");
            std::mem::drop(self.summary_service.schedule_refresh());
        }
        Ok(summary)
    }

    pub fn push_notification(
        &self,
        payload: &NotificationPayload,
    ) -> Result<NotificationRecord, LocalApiError> {
        let record = self.notifications.push_notification(payload)?;
        if Handle::try_current().is_ok() {
            std::mem::drop(self.summary_service.schedule_refresh());
        }
        Ok(record)
    }

    pub async fn push_notification_async(
        &self,
        payload: NotificationPayload,
    ) -> Result<NotificationRecord, LocalApiError> {
        let notifications = self.notifications.clone();
        let record = tokio::task::spawn_blocking(move || notifications.push_notification(&payload))
            .await
            .map_err(|err| {
                LocalApiError::Internal(format!("Notification task panicked: {err}"))
            })??;
        if Handle::try_current().is_ok() {
            std::mem::drop(self.summary_service.schedule_refresh());
        }
        Ok(record)
    }

    pub async fn mark_notification_read(
        &self,
        notification_id: &str,
    ) -> Result<NotificationApiSummary, LocalApiError> {
        let safe_id = notification_id.trim().to_string();
        if let Some(uid) = safe_id.strip_prefix("mail:") {
            self.mail.mark_mail_notification_read(uid).await?;
        } else {
            let notifications = self.notifications.clone();
            tokio::task::spawn_blocking(move || notifications.mark_read(&safe_id))
                .await
                .map_err(|err| {
                    LocalApiError::Internal(format!("Notification task panicked: {err}"))
                })??;
        }
        self.notification_summary(50).await
    }

    pub async fn mark_development_notifications_read(
        &self,
        ids: &[String],
    ) -> Result<NotificationApiSummary, LocalApiError> {
        let notifications = self.notifications.clone();
        let owned_ids = ids.to_vec();
        tokio::task::spawn_blocking(move || {
            notifications.mark_development_notifications_read(&owned_ids)
        })
        .await
        .map_err(|err| LocalApiError::Internal(format!("Notification task panicked: {err}")))??;
        self.notification_summary(50).await
    }

    pub async fn mark_all_notifications_read(
        &self,
    ) -> Result<NotificationApiSummary, LocalApiError> {
        let notifications = self.notifications.clone();
        let mail_ids = tokio::task::spawn_blocking(move || notifications.unread_ids(Some("mail")))
            .await
            .map_err(|err| {
                LocalApiError::Internal(format!("Notification task panicked: {err}"))
            })??;
        let mail_uids: Vec<String> = mail_ids
            .into_iter()
            .filter_map(|id| id.strip_prefix("mail:").map(ToOwned::to_owned))
            .collect();
        if !mail_uids.is_empty() {
            self.mail.mark_mail_notifications_read(&mail_uids).await?;
        }
        let notifications = self.notifications.clone();
        tokio::task::spawn_blocking(move || notifications.mark_all_read())
            .await
            .map_err(|err| {
                LocalApiError::Internal(format!("Notification task panicked: {err}"))
            })??;
        self.notification_summary(50).await
    }

    pub async fn clear_read_notifications(&self) -> Result<NotificationApiSummary, LocalApiError> {
        let notifications = self.notifications.clone();
        tokio::task::spawn_blocking(move || notifications.clear_read())
            .await
            .map_err(|err| {
                LocalApiError::Internal(format!("Notification task panicked: {err}"))
            })??;
        self.notification_summary(50).await
    }

    pub async fn clear_notifications(&self) -> Result<NotificationApiSummary, LocalApiError> {
        let notifications = self.notifications.clone();
        tokio::task::spawn_blocking(move || notifications.clear())
            .await
            .map_err(|err| {
                LocalApiError::Internal(format!("Notification task panicked: {err}"))
            })??;
        self.notification_summary(50).await
    }

    /// Resolve an enriched notification detail record with upstream mail/weather enrichment.
    pub async fn get_notification_detail(
        &self,
        notification_id: &str,
    ) -> Result<NotificationDetailResponse, LocalApiError> {
        let safe_id = notification_id.trim();
        if safe_id.is_empty() {
            return Err(LocalApiError::BadRequest(
                "Notification id is required".to_string(),
            ));
        }
        let summary = self.notification_summary(50).await?;
        let now_ms = self.clock.now_ms();
        let record = summary
            .items
            .into_iter()
            .find(|item| item.id == safe_id)
            .ok_or_else(|| LocalApiError::NotFound("Notification not found".to_string()))?;
        let mut notification = record.to_core_notification(now_ms);
        let mut detail = build_fallback_detail(&notification);

        if notification.source == NotificationSource::Mail && !notification.source_id.is_empty() {
            match self.mail.read_message(&notification.source_id, false).await {
                Ok(msg) => {
                    if let Ok(msg_val) = serde_json::to_value(&msg) {
                        detail = build_mail_detail(&notification, &msg_val);
                    }
                }
                Err(err) => {
                    detail = attach_detail_resolver_error(detail, err.message());
                }
            }
        } else if notification.source == NotificationSource::QWeather
            && !notification.source_id.is_empty()
        {
            match self
                .weather
                .qweather_alert_detail(&notification.source_id)
                .await
            {
                Ok(alert_val) => {
                    detail = build_weather_detail(&notification, &alert_val);
                }
                Err(err) => {
                    detail = attach_detail_resolver_error(detail, err.message());
                }
            }
        }

        let actions = enrich_notification_detail_actions(&notification, &detail);
        notification.actions = actions.clone();
        Ok(NotificationDetailResponse {
            notification,
            detail,
            actions,
        })
    }

    /// Resolve a notification action into a canonical navigation/action descriptor (`detailService.js` parity).
    pub async fn resolve_navigation(
        &self,
        action: &Value,
    ) -> Result<NotificationAction, LocalApiError> {
        let obj = action.as_object().ok_or_else(|| {
            LocalApiError::BadRequest("Notification action must be an object".to_string())
        })?;
        let payload = obj.get("payload").and_then(Value::as_object);
        let notification_id = payload
            .and_then(|p| p.get("notificationId").or_else(|| p.get("id")))
            .and_then(Value::as_str)
            .or_else(|| obj.get("notificationId").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let now_ms = self.clock.now_ms();
        let notification: Notification = if let Some(nid) = notification_id {
            let summary = self.notification_summary(50).await?;
            let record = summary
                .items
                .into_iter()
                .find(|item| item.id == nid)
                .ok_or_else(|| LocalApiError::NotFound("Notification not found".to_string()))?;
            record.to_core_notification(now_ms)
        } else if let Some(raw_val) = obj.get("notification") {
            let raw: RawNotificationInput = serde_json::from_value(raw_val.clone())
                .map_err(|e| LocalApiError::BadRequest(format!("Invalid notification: {e}")))?;
            winplate_core::normalize_raw_notification(&raw, now_ms)
        } else {
            winplate_core::normalize_raw_notification(&RawNotificationInput::default(), now_ms)
        };

        normalize_navigation_action(action, &notification)
    }

    pub async fn digest_snapshot(&self) -> Result<DigestSnapshot, LocalApiError> {
        self.summary_service.get_digest().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MemoryConfigProvider;
    use crate::github::{BoxGitHubFuture, GitHubHttpResponse, GitHubTransportError};
    use crate::mail::{MailConfig, MailOutlineItem};
    use crate::weather::{BoxWeatherFuture, WeatherAuthKind, WeatherHttpResponse};
    use std::sync::atomic::{AtomicI64, Ordering};
    use tempfile::TempDir;
    use winplate_settings::ServiceSettings;

    struct TestClock(AtomicI64);
    impl TestClock {
        fn new(ms: i64) -> Self {
            Self(AtomicI64::new(ms))
        }
    }
    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    struct StubMailTransport {
        seen_calls: std::sync::Mutex<Vec<(String, bool)>>,
        seen_batches: std::sync::Mutex<Vec<(Vec<String>, bool)>>,
    }
    impl MailTransport for StubMailTransport {
        fn probe_inbox(&self, _config: &MailConfig) -> Result<(), LocalApiError> {
            Ok(())
        }
        fn fetch_outline(
            &self,
            _config: &MailConfig,
            _since_imap_date: &str,
        ) -> Result<(Vec<MailOutlineItem>, usize), LocalApiError> {
            Ok((Vec::new(), 0))
        }
        fn fetch_message(
            &self,
            _config: &MailConfig,
            uid: &str,
            _mark_read: bool,
        ) -> Result<(Vec<u8>, Vec<String>, bool), LocalApiError> {
            let raw = format!(
                "From: Alice <alice@example.com>\r\nTo: Me <me@qq.com>\r\nSubject: Hello {uid}\r\n\r\nFull body for {uid}"
            );
            Ok((raw.into_bytes(), vec!["\\Seen".to_string()], false))
        }
        fn set_seen_flag(
            &self,
            _config: &MailConfig,
            uid: &str,
            seen: bool,
        ) -> Result<(), LocalApiError> {
            self.seen_calls
                .lock()
                .unwrap()
                .push((uid.to_string(), seen));
            Ok(())
        }
        fn mark_uids_seen(
            &self,
            _config: &MailConfig,
            uids: &[String],
            seen: bool,
        ) -> Result<(), LocalApiError> {
            self.seen_batches
                .lock()
                .unwrap()
                .push((uids.to_vec(), seen));
            let mut calls = self.seen_calls.lock().unwrap();
            for uid in uids {
                calls.push((uid.clone(), seen));
            }
            Ok(())
        }
        fn mark_all_seen(&self, _config: &MailConfig) -> Result<usize, LocalApiError> {
            Ok(0)
        }
    }

    struct StubWeatherTransport;
    impl WeatherHttpTransport for StubWeatherTransport {
        fn get<'a>(
            &'a self,
            _url: &'a str,
            _auth_kind: WeatherAuthKind,
            _auth_token: &'a str,
            _timeout: Duration,
        ) -> BoxWeatherFuture<'a, Result<WeatherHttpResponse, String>> {
            Box::pin(async { Err("network offline".to_string()) })
        }
    }

    struct StubGitHubTransport;
    impl GitHubHttpTransport for StubGitHubTransport {
        fn get<'a>(
            &'a self,
            _url: &'a str,
            _headers: &'a [(String, String)],
            _timeout: Duration,
        ) -> BoxGitHubFuture<'a, Result<GitHubHttpResponse, GitHubTransportError>> {
            Box::pin(async { Err(GitHubTransportError::Network("offline".to_string())) })
        }
        fn post_json<'a>(
            &'a self,
            _url: &'a str,
            _headers: &'a [(String, String)],
            _body: &'a [u8],
            _timeout: Duration,
        ) -> BoxGitHubFuture<'a, Result<GitHubHttpResponse, GitHubTransportError>> {
            Box::pin(async { Err(GitHubTransportError::Network("offline".to_string())) })
        }
    }

    fn setup_service(
        settings: ServiceSettings,
    ) -> (TempDir, LocalApiService, Arc<StubMailTransport>) {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("service.db"));
        let clock = Arc::new(TestClock::new(1_776_000_000_000));
        let config = Arc::new(MemoryConfigProvider::new(settings));
        let mail_transport = Arc::new(StubMailTransport {
            seen_calls: std::sync::Mutex::new(Vec::new()),
            seen_batches: std::sync::Mutex::new(Vec::new()),
        });
        let service = LocalApiService::with_dependencies(
            db,
            config,
            clock,
            mail_transport.clone(),
            Arc::new(StubWeatherTransport),
            Arc::new(StubGitHubTransport),
        );
        service.startup().unwrap();
        (dir, service, mail_transport)
    }

    #[test]
    fn public_modules_matches_python_registry() {
        let modules = public_modules();
        assert_eq!(modules.len(), 7);
        let ids: Vec<&str> = modules.iter().map(|m| m.id).collect();
        assert_eq!(
            ids,
            vec![
                "github",
                "codex",
                "notifications",
                "mail",
                "weather",
                "heart",
                "network"
            ]
        );
    }

    #[tokio::test]
    async fn status_does_not_reuse_stale_weather_module_when_location_empty() {
        let (_dir, service, _) = setup_service(ServiceSettings {
            qweather_api_key: "key".to_string(),
            ..Default::default()
        });
        service
            .db
            .upsert_status_module(
                "weather",
                &json!({"source": "mock", "location": "Hong Kong", "temperature": 29}),
            )
            .unwrap();

        let status = service.status(false).await.unwrap();
        assert_eq!(status["weather"]["source"], "unconfigured");
        assert_eq!(status["weather"]["location"], "");
    }

    #[tokio::test]
    async fn mark_notification_read_and_detail_resolver_work_for_mail_and_fallbacks() {
        let (_dir, service, mail_transport) = setup_service(ServiceSettings {
            qq_mail_address: "user@qq.com".to_string(),
            qq_mail_auth_code: "auth-code".to_string(),
            ..Default::default()
        });

        service
            .push_notification(&NotificationPayload {
                source: "mail".to_string(),
                title: "新邮件：Hello".to_string(),
                message: Some("Alice <alice@example.com>".to_string()),
                level: "info".to_string(),
                external_url: Some("https://mail.qq.com/".to_string()),
                created_at: None,
                id: Some("mail:100".to_string()),
            })
            .unwrap();

        let detail = service.get_notification_detail("mail:100").await.unwrap();
        assert_eq!(detail.detail.kind, "mail");
        assert_eq!(detail.detail.title, "Hello 100");
        assert_eq!(detail.detail.body, "Full body for 100");

        let nav = service
            .resolve_navigation(&json!({
                "type": "navigate",
                "payload": { "notificationId": "mail:100" }
            }))
            .await
            .unwrap();
        assert_eq!(nav.kind, "navigate");
        assert_eq!(nav.payload["moduleId"], "mail");

        let after_read = service.mark_notification_read("mail:100").await.unwrap();
        assert_eq!(after_read.unread_count, 0);
        assert_eq!(
            *mail_transport.seen_calls.lock().unwrap(),
            vec![("100".to_string(), true)]
        );
    }

    #[tokio::test]
    async fn mark_all_notifications_read_batches_mail_uids_into_single_imap_session() {
        let (_dir, service, mail_transport) = setup_service(ServiceSettings {
            qq_mail_address: "user@qq.com".to_string(),
            qq_mail_auth_code: "auth-code".to_string(),
            ..Default::default()
        });
        for uid in ["101", "102", "103"] {
            service
                .push_notification(&NotificationPayload {
                    source: "mail".to_string(),
                    title: format!("Mail {uid}"),
                    message: Some("Body".to_string()),
                    level: "info".to_string(),
                    external_url: Some("https://mail.qq.com/".to_string()),
                    created_at: None,
                    id: Some(format!("mail:{uid}")),
                })
                .unwrap();
        }
        service
            .push_notification(&NotificationPayload {
                source: "system".to_string(),
                title: "Sys".to_string(),
                message: None,
                level: "info".to_string(),
                external_url: None,
                created_at: None,
                id: Some("sys:1".to_string()),
            })
            .unwrap();

        let after = service.mark_all_notifications_read().await.unwrap();
        assert_eq!(after.unread_count, 0);
        let batches = mail_transport.seen_batches.lock().unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].0.len(), 3);
        assert!(batches[0].1);
    }
}
