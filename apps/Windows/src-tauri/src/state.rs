use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use tokio::sync::Mutex as AsyncMutex;
use winplate_core::{
    fold_notification_conversations, Notification, NotificationSummary, FOUR_HOURS_MS,
};
use winplate_health_sync::HealthSyncServer;
use winplate_local_api::{
    Clock, ConfigProvider, LocalApiError, LocalApiService, NotificationApiSummary,
    SettingsConfigProvider,
};
use winplate_monitors::{AntigravityMonitor, CodexMonitor, DeepSeekMonitor, NetworkSpeedMonitor};
use winplate_settings::app_settings::{is_valid_github_username, AppSettings};
use winplate_settings::{ServiceSettings, ServiceSettingsManager, WinPlatePaths};

pub const MAX_RESPONSE_CACHE_ENTRIES: usize = 16;
pub const STATUS_CACHE_TTL: Duration = Duration::from_secs(5);
pub const WEATHER_USAGE_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
pub const WEATHER_ALERT_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
pub const WEATHER_SEARCH_CACHE_TTL: Duration = Duration::from_secs(30);
pub const MAIL_CACHE_TTL: Duration = Duration::from_secs(60);
pub const NOTIFICATION_CACHE_TTL: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct CachedEntry {
    value: Value,
    updated_at: Instant,
    version: u64,
}

#[derive(Default)]
struct CacheInner {
    entries: HashMap<String, CachedEntry>,
    order: VecDeque<String>,
    versions: HashMap<String, u64>,
    key_locks: HashMap<String, Arc<AsyncMutex<()>>>,
}

/// Bounded LRU response cache with per-key versioning and single-flight coalescing.
#[derive(Default)]
pub struct ResponseCache {
    inner: Mutex<CacheInner>,
}

impl ResponseCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate(&self, key: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.entries.remove(key);
        guard.order.retain(|k| k != key);
        let next = guard.versions.get(key).copied().unwrap_or(0) + 1;
        guard.versions.insert(key.to_string(), next);
    }

    pub fn current_version(&self, key: &str) -> u64 {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.versions.get(key).copied().unwrap_or(0)
    }

    fn key_lock(&self, key: &str) -> Arc<AsyncMutex<()>> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .key_locks
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn get_fresh(&self, key: &str, ttl: Duration) -> Option<Value> {
        if ttl.is_zero() {
            return None;
        }
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = guard.entries.get(key)?;
        let current_ver = guard.versions.get(key).copied().unwrap_or(0);
        if entry.version == current_ver && entry.updated_at.elapsed() < ttl {
            Some(entry.value.clone())
        } else {
            None
        }
    }

    fn prune_metadata_locked(guard: &mut CacheInner) {
        let CacheInner {
            entries,
            versions,
            key_locks,
            ..
        } = guard;
        key_locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        versions.retain(|k, _| entries.contains_key(k) || key_locks.contains_key(k));
    }

    fn prune_unused(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        Self::prune_metadata_locked(&mut guard);
    }

    fn insert(&self, key: &str, value: Value, version: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let current_ver = guard.versions.get(key).copied().unwrap_or(0);
        if current_ver != version {
            return;
        }
        guard.entries.insert(
            key.to_string(),
            CachedEntry {
                value,
                updated_at: Instant::now(),
                version,
            },
        );
        guard.order.retain(|k| k != key);
        guard.order.push_back(key.to_string());
        while guard.order.len() > MAX_RESPONSE_CACHE_ENTRIES {
            if let Some(evicted) = guard.order.pop_front() {
                guard.entries.remove(&evicted);
            }
        }
        Self::prune_metadata_locked(&mut guard);
    }

    pub async fn get_or_fetch<F, Fut>(
        &self,
        key: &str,
        ttl: Duration,
        fetcher: F,
    ) -> Result<Value, String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value, String>>,
    {
        if let Some(cached) = self.get_fresh(key, ttl) {
            return Ok(cached);
        }

        let lock = self.key_lock(key);
        let outcome = {
            let _guard = lock.lock().await;

            if let Some(cached) = self.get_fresh(key, ttl) {
                Ok(cached)
            } else {
                let version = self.current_version(key);
                match fetcher().await {
                    Ok(value) => {
                        if !ttl.is_zero() {
                            self.insert(key, value.clone(), version);
                        }
                        Ok(value)
                    }
                    Err(err) => {
                        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                        if inner.versions.get(key).copied().unwrap_or(0) == version {
                            inner.entries.remove(key);
                            inner.order.retain(|k| k != key);
                        }
                        Err(err)
                    }
                }
            }
        };
        drop(lock);
        self.prune_unused();
        outcome
    }
}

/// Serialized, version-checked weather coordinate/location operations (`weatherOperations.js` parity).
pub struct WeatherOperations {
    version: AtomicU64,
    queue_lock: AsyncMutex<()>,
    caches: Arc<ResponseCache>,
    weather_cache_clear: Arc<dyn Fn() + Send + Sync>,
}

impl WeatherOperations {
    pub fn new(
        caches: Arc<ResponseCache>,
        weather_cache_clear: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            version: AtomicU64::new(0),
            queue_lock: AsyncMutex::new(()),
            caches,
            weather_cache_clear,
        }
    }

    fn invalidate_caches(&self) {
        self.caches.invalidate("Status");
        self.caches.invalidate("QWeather alerts");
        self.caches.invalidate("QWeather usage");
        (self.weather_cache_clear)();
    }

    pub fn invalidate(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
        self.invalidate_caches();
    }

    pub async fn run<F, Fut>(&self, app: &AppHandle, op: F) -> Result<Value, String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value, String>>,
    {
        let request_version = self.version.fetch_add(1, Ordering::SeqCst) + 1;
        self.invalidate_caches();
        let _queue_guard = self.queue_lock.lock().await;

        let result = op().await;
        self.invalidate_caches();

        let value = result?;
        if self.version.load(Ordering::SeqCst) != request_version {
            return Ok(Value::Null);
        }

        let _ = app.emit("status:refresh", json!({ "weather": value }));
        Ok(value)
    }
}

/// ConfigProvider sharing live `ServiceSettingsManager` and dynamic GitHub username overrides.
pub struct DesktopConfigProvider {
    inner: SettingsConfigProvider,
    service_settings: Arc<ServiceSettingsManager>,
    github_username_override: Arc<RwLock<Option<String>>>,
}

impl DesktopConfigProvider {
    pub fn new(
        paths: WinPlatePaths,
        service_settings: Arc<ServiceSettingsManager>,
        github_username_override: Arc<RwLock<Option<String>>>,
    ) -> Self {
        let inner = SettingsConfigProvider::new(paths, Arc::clone(&service_settings));
        Self {
            inner,
            service_settings,
            github_username_override,
        }
    }
}

impl ConfigProvider for DesktopConfigProvider {
    fn effective_service_settings(&self) -> ServiceSettings {
        self.service_settings.effective_settings()
    }

    fn github_username(&self) -> String {
        if let Ok(guard) = self.github_username_override.read() {
            if let Some(ref name) = *guard {
                let trimmed = name.trim();
                if is_valid_github_username(trimmed) {
                    return trimmed.to_string();
                }
            }
        }
        self.inner.github_username()
    }

    fn qweather_location(&self) -> String {
        self.inner.qweather_location()
    }

    fn local_app_data(&self) -> Option<String> {
        self.inner.local_app_data()
    }
}

/// Shared application state managed by Tauri.
pub struct AppState {
    pub paths: Arc<WinPlatePaths>,
    pub service_settings: Arc<ServiceSettingsManager>,
    pub app_settings: Arc<RwLock<AppSettings>>,
    pub github_username_override: Arc<RwLock<Option<String>>>,
    pub local_api: Arc<LocalApiService>,
    pub local_api_shutdown: tokio::sync::watch::Sender<bool>,
    pub health_sync: Arc<Mutex<Option<Arc<HealthSyncServer>>>>,
    pub codex: Arc<CodexMonitor>,
    pub antigravity: Arc<AntigravityMonitor>,
    pub deepseek: Arc<DeepSeekMonitor>,
    pub network_speed: Arc<NetworkSpeedMonitor>,
    pub caches: Arc<ResponseCache>,
    pub weather_ops: Arc<WeatherOperations>,
}

impl AppState {
    pub fn trigger_local_api_shutdown(&self) {
        let _ = self.local_api_shutdown.send_if_modified(|stopped| {
            if !*stopped {
                *stopped = true;
                true
            } else {
                false
            }
        });
    }
    pub fn public_settings_payload(&self) -> Value {
        let app = self
            .app_settings
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let service_pub = self.service_settings.public_settings();
        let mut val = serde_json::to_value(&app).unwrap_or_else(|_| json!({}));
        if let Some(github) = val
            .get_mut("integrations")
            .and_then(Value::as_object_mut)
            .and_then(|i| i.get_mut("github"))
            .and_then(Value::as_object_mut)
        {
            github.insert(
                "hasToken".to_string(),
                Value::Bool(service_pub.has_github_token),
            );
        }
        val
    }

    pub fn normalize_api_notifications(
        &self,
        summary: NotificationApiSummary,
    ) -> NotificationSummary {
        let now_ms = self.local_api.clock.now_ms();
        let items: Vec<Notification> = summary
            .items
            .iter()
            .map(|r| r.to_core_notification(now_ms))
            .filter(|item| !item.id.is_empty() && (!item.title.is_empty() || !item.body.is_empty()))
            .collect();
        let conversations = fold_notification_conversations(&items, FOUR_HOURS_MS);
        let latest = summary
            .latest
            .as_ref()
            .and_then(|l| items.iter().find(|item| item.id == l.id))
            .cloned()
            .or_else(|| {
                items
                    .iter()
                    .find(|item| item.unread)
                    .or_else(|| items.first())
                    .cloned()
            });

        NotificationSummary {
            conversations,
            items,
            latest,
            unread_count: summary.unread_count,
            updated_at: if summary.updated_at > 0 {
                summary.updated_at
            } else {
                now_ms
            },
        }
    }

    pub fn schedule_digest_refresh(&self) {
        std::mem::drop(self.local_api.summary_service.schedule_refresh());
    }
}

pub fn local_api_err(err: LocalApiError) -> String {
    err.to_string()
}

pub fn current_clock_ms(clock: &dyn Clock) -> i64 {
    clock.now_ms()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn response_cache_hits_within_ttl_and_bypasses_when_zero() {
        let cache = ResponseCache::new();
        let calls = Arc::new(AtomicUsize::new(0));

        let c1 = Arc::clone(&calls);
        let first = cache
            .get_or_fetch("Status", Duration::from_secs(60), move || async move {
                c1.fetch_add(1, Ordering::SeqCst);
                Ok(json!({ "ok": 1 }))
            })
            .await
            .unwrap();
        assert_eq!(first, json!({ "ok": 1 }));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let c2 = Arc::clone(&calls);
        let second = cache
            .get_or_fetch("Status", Duration::from_secs(60), move || async move {
                c2.fetch_add(1, Ordering::SeqCst);
                Ok(json!({ "ok": 2 }))
            })
            .await
            .unwrap();
        assert_eq!(second, json!({ "ok": 1 }));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let c3 = Arc::clone(&calls);
        let forced = cache
            .get_or_fetch("Status", Duration::ZERO, move || async move {
                c3.fetch_add(1, Ordering::SeqCst);
                Ok(json!({ "ok": 3 }))
            })
            .await
            .unwrap();
        assert_eq!(forced, json!({ "ok": 3 }));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn response_cache_evicts_lru_and_drops_stale_inflight_after_invalidate() {
        let cache = Arc::new(ResponseCache::new());
        for i in 0..=MAX_RESPONSE_CACHE_ENTRIES {
            let key = format!("key-{i}");
            cache
                .get_or_fetch(&key, Duration::from_secs(60), move || async move {
                    Ok(json!(i))
                })
                .await
                .unwrap();
        }
        assert!(cache.get_fresh("key-0", Duration::from_secs(60)).is_none());
        assert!(cache
            .get_fresh(
                &format!("key-{MAX_RESPONSE_CACHE_ENTRIES}"),
                Duration::from_secs(60)
            )
            .is_some());

        // Mid-flight invalidation must prevent stale value from being stored.
        let started = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        let cache_clone = Arc::clone(&cache);
        let started_c = Arc::clone(&started);
        let proceed_c = Arc::clone(&proceed);
        let handle = tokio::spawn(async move {
            cache_clone
                .get_or_fetch("RaceKey", Duration::from_secs(60), move || async move {
                    started_c.notify_one();
                    proceed_c.notified().await;
                    Ok(json!("stale"))
                })
                .await
        });

        started.notified().await;
        cache.invalidate("RaceKey");
        proceed.notify_one();
        let res = handle.await.unwrap().unwrap();
        assert_eq!(res, json!("stale"));
        assert!(cache
            .get_fresh("RaceKey", Duration::from_secs(60))
            .is_none());
    }

    #[tokio::test]
    async fn response_cache_prunes_unused_key_locks_and_versions() {
        let cache = ResponseCache::new();
        for i in 0..(MAX_RESPONSE_CACHE_ENTRIES * 3) {
            let key = format!("QWeather location search:city-{i}");
            cache
                .get_or_fetch(&key, Duration::from_secs(60), move || async move {
                    Ok(json!({ "city": i }))
                })
                .await
                .unwrap();
        }
        let _: Result<Value, String> = cache
            .get_or_fetch("TransientErrorKey", Duration::from_secs(60), || async {
                Err("boom".to_string())
            })
            .await;
        let _ = cache
            .get_or_fetch("ZeroTtlKey", Duration::ZERO, || async {
                Ok(json!("ephemeral"))
            })
            .await;

        let inner = cache.inner.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(inner.entries.len(), MAX_RESPONSE_CACHE_ENTRIES);
        assert!(
            inner.key_locks.is_empty(),
            "idle key_locks should be pruned, found {}",
            inner.key_locks.len()
        );
        assert!(
            inner.versions.len() <= MAX_RESPONSE_CACHE_ENTRIES,
            "versions should stay bounded to cached entries, found {}",
            inner.versions.len()
        );
    }
}
