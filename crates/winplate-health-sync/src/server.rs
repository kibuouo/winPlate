use crate::lan::get_lan_ipv4_addresses;
use crate::model::{
    build_health_pairing_payload, build_metric_freshness, format_timestamp_ms,
    merge_desktop_status_snapshot, normalize_desktop_status_snapshot, normalize_health_payload,
    DesktopStatusSnapshot, ErrorResponse, HealthCheckResponse, HealthSyncConnectionState,
    HealthSyncError, HealthSyncPayload, HealthSyncResponse, HealthSyncStatus,
    DEFAULT_HEALTH_SYNC_PORT, HEALTH_SYNC_SCHEMA_VERSION, MAX_BODY_BYTES,
    MIN_HEALTH_SYNC_TOKEN_LEN, STALE_AFTER_MS,
};
use axum::body::{to_bytes, Body};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use http_body_util::LengthLimitError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::error::Error as StdError;
use std::fs::{self, File};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, oneshot, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use winplate_core::health::{
    merge_heart_rate_history, normalize_heart_rate_history, HeartRatePoint, RawHeartRatePoint,
};
use winplate_settings::{load_or_create_health_sync_token, WinPlatePaths};

const HEADER_HEALTH_TOKEN: &str = "x-winplate-health-token";
const BROADCAST_CAPACITY: usize = 64;

static WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

pub type NetworkAddressesProvider = Arc<dyn Fn() -> Vec<String> + Send + Sync>;
pub type NowMillisProvider = Arc<dyn Fn() -> i64 + Send + Sync>;
pub type HealthUpdateCallback = Arc<dyn Fn(HealthSyncStatus) + Send + Sync>;

/// Configuration for [`HealthSyncServer`].
#[derive(Clone)]
pub struct HealthSyncConfig {
    pub host: String,
    pub port: u16,
    pub token: String,
    pub history_file_path: Option<PathBuf>,
    pub network_addresses_provider: Option<NetworkAddressesProvider>,
    pub now_fn: Option<NowMillisProvider>,
    pub on_update: Option<HealthUpdateCallback>,
}

impl std::fmt::Debug for HealthSyncConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HealthSyncConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("token", &"[REDACTED]")
            .field("history_file_path", &self.history_file_path)
            .finish()
    }
}

impl HealthSyncConfig {
    /// Creates a new configuration listening on `0.0.0.0:8766` with the provided pairing token.
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: DEFAULT_HEALTH_SYNC_PORT,
            token: token.into(),
            history_file_path: None,
            network_addresses_provider: None,
            now_fn: None,
            on_update: None,
        }
    }

    /// Loads or creates the DPAPI-protected pairing token and binds paths from [`WinPlatePaths`].
    pub fn from_paths(paths: &WinPlatePaths) -> Result<Self, winplate_settings::SettingsError> {
        let token = load_or_create_health_sync_token(paths.data_dir())?;
        Ok(Self::new(token).with_paths(paths))
    }

    /// Sets the bind host (default `"0.0.0.0"`).
    pub fn with_host(mut self, host: impl Into<String>) -> Self {
        self.host = host.into();
        self
    }

    /// Sets the bind port (default `8766`; `0` lets the OS pick an ephemeral port).
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Sets `health-heart-rate-history.json` persistence path.
    pub fn with_history_file_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.history_file_path = Some(path.into());
        self
    }

    /// Configures persistence paths from [`WinPlatePaths`].
    pub fn with_paths(mut self, paths: &WinPlatePaths) -> Self {
        self.history_file_path = Some(paths.health_heart_rate_history_path());
        self
    }

    /// Overrides OS network interface discovery (primarily for deterministic testing).
    pub fn with_network_addresses_provider(mut self, provider: NetworkAddressesProvider) -> Self {
        self.network_addresses_provider = Some(provider);
        self
    }

    /// Overrides wall-clock milliseconds source (primarily for deterministic testing).
    pub fn with_now_fn(mut self, now_fn: NowMillisProvider) -> Self {
        self.now_fn = Some(now_fn);
        self
    }

    /// Registers a synchronous update callback invoked whenever health-sync status changes.
    pub fn with_on_update(mut self, callback: HealthUpdateCallback) -> Self {
        self.on_update = Some(callback);
        self
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedHeartRateHistory {
    version: u32,
    points: Vec<HeartRatePoint>,
}

struct SyncState {
    bound_port: u16,
    snapshot: Option<HealthSyncPayload>,
    last_received_at: Option<String>,
    last_snapshot_id: Option<String>,
    last_error: Option<String>,
    heart_rate_history: Vec<HeartRatePoint>,
    history_loaded: bool,
    history_revision: u64,
    persisted_revision: u64,
    desktop_status: Option<DesktopStatusSnapshot>,
}

struct ServerHandle {
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: JoinHandle<()>,
}

struct HealthSyncInner {
    host: String,
    token: String,
    history_file_path: Option<PathBuf>,
    network_addresses_provider: NetworkAddressesProvider,
    now_fn: NowMillisProvider,
    on_update: Option<HealthUpdateCallback>,
    update_tx: broadcast::Sender<HealthSyncStatus>,
    state: Mutex<SyncState>,
    persist_lock: AsyncMutex<()>,
    server_handle: AsyncMutex<Option<ServerHandle>>,
}

/// LAN HTTP receiver for iPhone WinPlate Health (`:8766`).
#[derive(Clone)]
pub struct HealthSyncServer {
    inner: Arc<HealthSyncInner>,
}

impl HealthSyncServer {
    /// Validates configuration and constructs an unstarted [`HealthSyncServer`].
    pub fn new(config: HealthSyncConfig) -> Result<Self, HealthSyncError> {
        if config.token.trim().len() < MIN_HEALTH_SYNC_TOKEN_LEN {
            return Err(HealthSyncError::InvalidToken(format!(
                "token must be at least {MIN_HEALTH_SYNC_TOKEN_LEN} characters"
            )));
        }

        let network_addresses_provider = config
            .network_addresses_provider
            .unwrap_or_else(|| Arc::new(get_lan_ipv4_addresses));
        let now_fn = config
            .now_fn
            .unwrap_or_else(|| Arc::new(|| Utc::now().timestamp_millis()));
        let (update_tx, _) = broadcast::channel(BROADCAST_CAPACITY);

        let inner = Arc::new(HealthSyncInner {
            host: config.host,
            token: config.token,
            history_file_path: config.history_file_path,
            network_addresses_provider,
            now_fn,
            on_update: config.on_update,
            update_tx,
            state: Mutex::new(SyncState {
                bound_port: config.port,
                snapshot: None,
                last_received_at: None,
                last_snapshot_id: None,
                last_error: None,
                heart_rate_history: Vec::new(),
                history_loaded: false,
                history_revision: 0,
                persisted_revision: 0,
                desktop_status: None,
            }),
            persist_lock: AsyncMutex::new(()),
            server_handle: AsyncMutex::new(None),
        });

        Ok(Self { inner })
    }

    /// Loads history, binds the HTTP listener, and begins serving requests.
    ///
    /// Calling `start` when already running is a no-op returning the current status.
    pub async fn start(&self) -> Result<HealthSyncStatus, HealthSyncError> {
        let mut handle_guard = self.inner.server_handle.lock().await;
        if handle_guard.is_some() {
            return Ok(self.get_status(false));
        }

        self.load_heart_rate_history().await;

        let bind_addr = parse_socket_addr(&self.inner.host, self.bound_port())?;
        let listener = TcpListener::bind(bind_addr).await?;
        let actual_port = listener.local_addr()?.port();

        {
            let mut state = self.lock_state();
            state.bound_port = actual_port;
            state.last_error = None;
        }

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let router = self.router();
        let join_handle = tokio::spawn(async move {
            let server = axum::serve(listener, router).with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = server.await {
                tracing::error!("health sync HTTP server exited with error: {err}");
            }
        });

        *handle_guard = Some(ServerHandle {
            shutdown_tx: Some(shutdown_tx),
            join_handle,
        });
        drop(handle_guard);

        let status = self.get_status(false);
        self.notify(status.clone());
        Ok(status)
    }

    /// Gracefully stops the HTTP listener and flushes any pending heart-rate history writes.
    pub async fn stop(&self) {
        let handle = {
            let mut handle_guard = self.inner.server_handle.lock().await;
            handle_guard.take()
        };

        if let Some(mut server_handle) = handle {
            if let Some(tx) = server_handle.shutdown_tx.take() {
                let _ = tx.send(());
            }
            let _ = server_handle.join_handle.await;
        }

        if let Err(err) = self.persist_latest_history().await {
            tracing::warn!("failed to flush heart-rate history during shutdown: {err}");
        }
    }

    /// Returns the currently configured or bound TCP port.
    pub fn bound_port(&self) -> u16 {
        self.lock_state().bound_port
    }

    /// Subscribes to [`HealthSyncStatus`] broadcasts (for Tauri UI events).
    pub fn subscribe(&self) -> broadcast::Receiver<HealthSyncStatus> {
        self.inner.update_tx.subscribe()
    }

    /// Builds an `axum::Router` backed by this server's shared state.
    pub fn router(&self) -> Router {
        Router::new()
            .route("/health", get(handle_health))
            .route("/api/health/status", get(handle_status))
            .route("/api/health/sync", post(handle_sync))
            .fallback(handle_not_found)
            .with_state(self.clone())
    }

    /// Returns the current [`HealthSyncStatus`], optionally including pairing credentials for the main UI.
    pub fn get_status(&self, include_pairing_token: bool) -> HealthSyncStatus {
        let now_ms = (self.inner.now_fn)();
        let (status, needs_persist) = {
            let mut state = self.lock_state();
            let raw: Vec<RawHeartRatePoint> = state
                .heart_rate_history
                .iter()
                .cloned()
                .map(Into::into)
                .collect();
            let normalized = normalize_heart_rate_history(&raw, now_ms);
            let pruned = normalized.len() != state.heart_rate_history.len();
            if pruned {
                state.heart_rate_history = normalized;
                state.history_revision += 1;
            }
            let status = self.build_status_locked(&state, now_ms, include_pairing_token);
            (status, pruned)
        };

        if needs_persist {
            self.trigger_background_persist();
        }

        status
    }

    /// Validates, merges, and stores a desktop status snapshot published by the UI / backend,
    /// then notifies subscribers.
    pub fn set_desktop_status_snapshot(
        &self,
        input: &Value,
    ) -> Result<Option<DesktopStatusSnapshot>, HealthSyncError> {
        let normalized = normalize_desktop_status_snapshot(input)?;
        Ok(self.set_desktop_status(normalized))
    }

    /// Merges and stores a typed [`DesktopStatusSnapshot`], then notifies subscribers.
    pub fn set_desktop_status(
        &self,
        snapshot: DesktopStatusSnapshot,
    ) -> Option<DesktopStatusSnapshot> {
        let now_ms = (self.inner.now_fn)();
        let (merged, status) = {
            let mut state = self.lock_state();
            state.desktop_status =
                merge_desktop_status_snapshot(Some(snapshot), state.desktop_status.take());
            let merged = state.desktop_status.clone();
            let status = self.build_status_locked(&state, now_ms, false);
            (merged, status)
        };
        self.notify(status);
        merged
    }

    /// Validates and normalizes an incoming health payload using the same schema rules as `/api/health/sync`.
    pub fn normalize_health_payload(
        &self,
        input: &Value,
    ) -> Result<HealthSyncPayload, HealthSyncError> {
        normalize_health_payload(input)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, SyncState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn connection_urls(&self, port: u16) -> Vec<String> {
        let mut addresses = (self.inner.network_addresses_provider)();
        if addresses.is_empty() {
            addresses.push("127.0.0.1".to_string());
        }
        addresses
            .into_iter()
            .map(|address| format!("http://{address}:{port}/api/health/sync"))
            .collect()
    }

    fn build_status_locked(
        &self,
        state: &SyncState,
        now_ms: i64,
        include_pairing_token: bool,
    ) -> HealthSyncStatus {
        let connection_urls = self.connection_urls(state.bound_port);
        let pairing_payloads = if include_pairing_token {
            Some(
                connection_urls
                    .iter()
                    .filter_map(|url| build_health_pairing_payload(url, &self.inner.token).ok())
                    .collect(),
            )
        } else {
            None
        };

        HealthSyncStatus {
            schema_version: HEALTH_SYNC_SCHEMA_VERSION,
            state: compute_connection_state(state, now_ms),
            last_received_at: state.last_received_at.clone(),
            last_snapshot_id: state.last_snapshot_id.clone(),
            freshness: build_metric_freshness(state.snapshot.as_ref(), now_ms),
            heart_rate_history: state.heart_rate_history.clone(),
            error: state.last_error.clone(),
            snapshot: state.snapshot.clone(),
            desktop_status: state.desktop_status.clone(),
            connection_urls,
            pairing_token: if include_pairing_token {
                Some(self.inner.token.clone())
            } else {
                None
            },
            pairing_payloads,
        }
    }

    fn notify(&self, status: HealthSyncStatus) {
        let _ = self.inner.update_tx.send(status.clone());
        if let Some(callback) = &self.inner.on_update {
            callback(status);
        }
    }

    fn is_authorized(&self, headers: &HeaderMap) -> bool {
        let Some(value) = headers.get(HEADER_HEALTH_TOKEN) else {
            return false;
        };
        let Ok(token) = value.to_str() else {
            return false;
        };
        constant_time_eq(token.as_bytes(), self.inner.token.as_bytes())
    }

    async fn load_heart_rate_history(&self) {
        let path = {
            let mut state = self.lock_state();
            if state.history_loaded {
                return;
            }
            state.history_loaded = true;
            match &self.inner.history_file_path {
                Some(path) => path.clone(),
                None => return,
            }
        };

        let now_ms = (self.inner.now_fn)();
        let loaded = tokio::task::spawn_blocking(move || read_history_file(&path, now_ms)).await;
        match loaded {
            Ok(points) => {
                let mut state = self.lock_state();
                if state.history_revision == 0 {
                    state.heart_rate_history = points;
                }
            }
            Err(err) => {
                tracing::warn!("heart-rate history background load failed: {err}");
            }
        }
    }

    fn trigger_background_persist(&self) {
        if self.inner.history_file_path.is_none() {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let server = self.clone();
            handle.spawn(async move {
                if let Err(err) = server.persist_latest_history().await {
                    tracing::warn!("failed to persist pruned heart-rate history: {err}");
                }
            });
        } else if let Some(path) = self.inner.history_file_path.clone() {
            let snapshot = {
                let state = self.lock_state();
                if state.history_revision == state.persisted_revision {
                    None
                } else {
                    Some((state.history_revision, state.heart_rate_history.clone()))
                }
            };
            if let Some((rev, points)) = snapshot {
                if write_history_file(&path, &points).is_ok() {
                    let mut state = self.lock_state();
                    state.persisted_revision = state.persisted_revision.max(rev);
                }
            }
        }
    }

    async fn persist_latest_history(&self) -> Result<(), HealthSyncError> {
        let Some(path) = self.inner.history_file_path.clone() else {
            return Ok(());
        };

        let _persist_guard = self.inner.persist_lock.lock().await;
        let (revision, points) = {
            let state = self.lock_state();
            if state.history_revision == state.persisted_revision {
                return Ok(());
            }
            (state.history_revision, state.heart_rate_history.clone())
        };

        tokio::task::spawn_blocking(move || write_history_file(&path, &points))
            .await
            .map_err(|err| HealthSyncError::Server(err.to_string()))??;

        let mut state = self.lock_state();
        state.persisted_revision = state.persisted_revision.max(revision);
        Ok(())
    }
}

fn compute_connection_state(state: &SyncState, now_ms: i64) -> HealthSyncConnectionState {
    if state.last_error.is_some() {
        return HealthSyncConnectionState::Error;
    }
    let (Some(_), Some(last_received_at)) = (&state.snapshot, &state.last_received_at) else {
        return HealthSyncConnectionState::Waiting;
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(last_received_at) {
        if now_ms - dt.timestamp_millis() > STALE_AFTER_MS {
            return HealthSyncConnectionState::Stale;
        }
    }
    HealthSyncConnectionState::Live
}

fn read_history_file(path: &Path, now_ms: i64) -> Vec<HeartRatePoint> {
    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            tracing::warn!("failed to read {}: {err}", path.display());
            return Vec::new();
        }
    };

    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!("corrupt heart-rate history in {}: {err}", path.display());
            return Vec::new();
        }
    };

    let items = if let Some(arr) = parsed.as_array() {
        arr
    } else if let Some(arr) = parsed.get("points").and_then(Value::as_array) {
        arr
    } else if let Some(arr) = parsed.get("heartRateHistory").and_then(Value::as_array) {
        arr
    } else {
        return Vec::new();
    };

    let raw_points: Vec<RawHeartRatePoint> = items
        .iter()
        .filter_map(|item| serde_json::from_value::<RawHeartRatePoint>(item.clone()).ok())
        .collect();
    normalize_heart_rate_history(&raw_points, now_ms)
}

fn write_history_file(path: &Path, points: &[HeartRatePoint]) -> Result<(), HealthSyncError> {
    let payload = PersistedHeartRateHistory {
        version: 1,
        points: points.to_vec(),
    };
    let json = serde_json::to_vec(&payload)?;
    atomic_write_bytes(path, &json)?;
    Ok(())
}

fn atomic_write_bytes(target: &Path, contents: &[u8]) -> std::io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "target path has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;

    let seq = WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("health-heart-rate-history.json");
    let temp_path = parent.join(format!("{file_name}.{}.{}.tmp", std::process::id(), seq));

    let write_result = (|| -> std::io::Result<()> {
        let mut file = File::create(&temp_path)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, target)?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }
    Ok(())
}

fn parse_socket_addr(host: &str, port: u16) -> Result<SocketAddr, HealthSyncError> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
    }
    format!("{host}:{port}")
        .parse::<SocketAddr>()
        .map_err(|err| {
            HealthSyncError::Server(format!("invalid bind address '{host}:{port}': {err}"))
        })
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn no_store_json<T: Serialize>(status: StatusCode, payload: &T) -> Response {
    let mut response = (status, Json(payload)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn error_response(status: StatusCode, detail: impl Into<String>) -> Response {
    no_store_json(
        status,
        &ErrorResponse {
            detail: detail.into(),
        },
    )
}

async fn handle_health() -> Response {
    no_store_json(StatusCode::OK, &HealthCheckResponse { status: "ok" })
}

async fn handle_status(State(server): State<HealthSyncServer>, headers: HeaderMap) -> Response {
    if !server.is_authorized(&headers) {
        return error_response(StatusCode::UNAUTHORIZED, "invalid pairing token");
    }
    no_store_json(StatusCode::OK, &server.get_status(false))
}

async fn handle_sync(
    State(server): State<HealthSyncServer>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if !server.is_authorized(&headers) {
        return error_response(StatusCode::UNAUTHORIZED, "invalid pairing token");
    }

    if let Some(len_header) = headers.get(header::CONTENT_LENGTH) {
        if let Ok(len_str) = len_header.to_str() {
            if let Ok(len) = len_str.trim().parse::<usize>() {
                if len > MAX_BODY_BYTES {
                    return record_sync_error(
                        &server,
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "health payload is too large",
                    );
                }
            }
        }
    }

    let raw_bytes = match to_bytes(body, MAX_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(err) => {
            if is_length_limit_error(&err) {
                return record_sync_error(
                    &server,
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "health payload is too large",
                );
            }
            return record_sync_error(&server, StatusCode::BAD_REQUEST, err.to_string());
        }
    };

    let raw_json: Value = match serde_json::from_slice(&raw_bytes) {
        Ok(value) => value,
        Err(err) => return record_sync_error(&server, StatusCode::BAD_REQUEST, err.to_string()),
    };

    let payload = match normalize_health_payload(&raw_json) {
        Ok(payload) => payload,
        Err(err) => return record_sync_error(&server, StatusCode::BAD_REQUEST, err.to_string()),
    };

    let now_ms = (server.inner.now_fn)();
    let outcome = {
        let mut state = server.lock_state();
        let current_sent_at = state
            .snapshot
            .as_ref()
            .and_then(|s| DateTime::parse_from_rfc3339(&s.sent_at).ok())
            .map(|dt| dt.timestamp_millis());
        let incoming_sent_at = DateTime::parse_from_rfc3339(&payload.sent_at)
            .ok()
            .map(|dt| dt.timestamp_millis());

        if payload.snapshot_id.is_some() && payload.snapshot_id == state.last_snapshot_id {
            state.last_error = None;
            let response = HealthSyncResponse {
                ok: true,
                duplicate: Some(true),
                ignored: None,
                received_at: state.last_received_at.clone(),
                desktop_status: state.desktop_status.clone(),
            };
            let status = server.build_status_locked(&state, now_ms, false);
            SyncOutcome::Duplicate { response, status }
        } else if matches!((current_sent_at, incoming_sent_at), (Some(curr), Some(inc)) if inc < curr)
        {
            SyncOutcome::Older {
                response: HealthSyncResponse {
                    ok: true,
                    duplicate: None,
                    ignored: Some("older".to_string()),
                    received_at: state.last_received_at.clone(),
                    desktop_status: state.desktop_status.clone(),
                },
            }
        } else {
            apply_accepted_snapshot(&server, &mut state, payload, now_ms)
        }
    };

    match outcome {
        SyncOutcome::Duplicate { response, status } => {
            server.notify(status);
            no_store_json(StatusCode::OK, &response)
        }
        SyncOutcome::Older { response } => no_store_json(StatusCode::OK, &response),
        SyncOutcome::Accepted {
            response,
            status,
            history_changed,
        } => {
            if history_changed {
                if let Err(err) = server.persist_latest_history().await {
                    tracing::warn!("failed to persist heart-rate history: {err}");
                }
            }
            server.notify(status);
            no_store_json(StatusCode::OK, &response)
        }
    }
}

enum SyncOutcome {
    Duplicate {
        response: HealthSyncResponse,
        status: HealthSyncStatus,
    },
    Older {
        response: HealthSyncResponse,
    },
    Accepted {
        response: HealthSyncResponse,
        status: HealthSyncStatus,
        history_changed: bool,
    },
}

fn apply_accepted_snapshot(
    server: &HealthSyncServer,
    state: &mut SyncState,
    payload: HealthSyncPayload,
    now_ms: i64,
) -> SyncOutcome {
    state.last_error = None;
    let snapshot_input = payload.to_heart_rate_snapshot_input();
    let next_history = merge_heart_rate_history(&state.heart_rate_history, &snapshot_input, now_ms);
    let history_changed = next_history != state.heart_rate_history;
    if history_changed {
        state.heart_rate_history = next_history;
        state.history_revision += 1;
    }
    state.last_snapshot_id = payload.snapshot_id.clone();
    state.snapshot = Some(payload);
    state.last_received_at = format_timestamp_ms(now_ms);

    let response = HealthSyncResponse {
        ok: true,
        duplicate: None,
        ignored: None,
        received_at: state.last_received_at.clone(),
        desktop_status: state.desktop_status.clone(),
    };
    let status = server.build_status_locked(state, now_ms, false);
    SyncOutcome::Accepted {
        response,
        status,
        history_changed,
    }
}

fn record_sync_error(
    server: &HealthSyncServer,
    status_code: StatusCode,
    message: impl Into<String>,
) -> Response {
    let message = message.into();
    let now_ms = (server.inner.now_fn)();
    let status = {
        let mut state = server.lock_state();
        state.last_error = Some(message.clone());
        server.build_status_locked(&state, now_ms, false)
    };
    server.notify(status);
    error_response(status_code, message)
}

fn is_length_limit_error(err: &(dyn StdError + 'static)) -> bool {
    let mut current: Option<&(dyn StdError + 'static)> = Some(err);
    while let Some(source) = current {
        if source.is::<LengthLimitError>() {
            return true;
        }
        current = source.source();
    }
    false
}

async fn handle_not_found() -> Response {
    error_response(StatusCode::NOT_FOUND, "not found")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MetricFreshnessState;
    use serde_json::json;
    use std::sync::atomic::AtomicI64;

    const TEST_TOKEN: &str = "test-health-sync-token-123456";

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(1);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "winplate-health-sync-{prefix}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build reqwest client")
    }

    fn wifi_provider() -> NetworkAddressesProvider {
        Arc::new(|| vec!["192.168.1.20".to_string()])
    }

    #[test]
    fn rejects_short_or_blank_tokens() {
        assert!(matches!(
            HealthSyncServer::new(HealthSyncConfig::new("short")),
            Err(HealthSyncError::InvalidToken(_))
        ));
        assert!(matches!(
            HealthSyncServer::new(HealthSyncConfig::new("   too-short   ")),
            Err(HealthSyncError::InvalidToken(_))
        ));
    }

    #[tokio::test]
    async fn accepts_authenticated_snapshots_handles_duplicates_older_and_auth() {
        let now_ms = Arc::new(AtomicI64::new(
            DateTime::parse_from_rfc3339("2026-08-17T00:00:00.000Z")
                .unwrap()
                .timestamp_millis(),
        ));
        let now_clone = Arc::clone(&now_ms);
        let callback_states = Arc::new(Mutex::new(Vec::new()));
        let callback_clone = Arc::clone(&callback_states);

        let config = HealthSyncConfig::new(TEST_TOKEN)
            .with_host("127.0.0.1")
            .with_port(0)
            .with_network_addresses_provider(wifi_provider())
            .with_now_fn(Arc::new(move || now_clone.load(Ordering::SeqCst)))
            .with_on_update(Arc::new(move |status| {
                callback_clone.lock().unwrap().push(status);
            }));

        let server = HealthSyncServer::new(config).unwrap();
        let mut rx = server.subscribe();
        server.start().await.unwrap();
        let port = server.bound_port();
        let client = test_client();

        // Unauthenticated /health check succeeds.
        let health_resp = client
            .get(format!("http://127.0.0.1:{port}/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(health_resp.status(), 200);
        assert_eq!(
            health_resp
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let health_json: Value = health_resp.json().await.unwrap();
        assert_eq!(health_json, json!({ "status": "ok" }));

        let t0 = now_ms.load(Ordering::SeqCst);
        let swift_seconds = (t0 as f64) / 1000.0 - 978_307_200.0;
        let sample_at = format_timestamp_ms(t0).unwrap();
        let payload = json!({
            "schemaVersion": 2,
            "snapshotId": "snapshot-accepted",
            "reason": "manual",
            "sender": "iPhone",
            "sentAt": swift_seconds,
            "healthUpdatedAt": null,
            "permissionGranted": true,
            "heartRate": 84,
            "heartRateSampleAt": sample_at,
            "stepCount": 363,
            "stepCountSampleAt": sample_at,
            "activeEnergy": 78
        });

        // 1. Accept authenticated sync.
        let accepted = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(accepted.status(), 200);
        let accepted_body: Value = accepted.json().await.unwrap();
        assert_eq!(accepted_body["ok"], true);
        assert_eq!(accepted_body["desktopStatus"], Value::Null);

        let status = server.get_status(false);
        assert_eq!(status.state, HealthSyncConnectionState::Live);
        assert_eq!(status.snapshot.as_ref().unwrap().heart_rate, Some(84.0));
        assert_eq!(
            status.last_snapshot_id.as_deref(),
            Some("snapshot-accepted")
        );
        assert_eq!(status.heart_rate_history.len(), 1);
        assert_eq!(status.heart_rate_history[0].heart_rate, 84.0);
        assert_eq!(
            status.freshness.heart_rate.state,
            MetricFreshnessState::Fresh
        );
        assert!(status.pairing_token.is_none());
        assert!(status.pairing_payloads.is_none());

        // Broadcast channel + callback both received live update.
        let _initial_event = rx.recv().await.unwrap();
        let sync_event = rx.recv().await.unwrap();
        assert_eq!(sync_event.state, HealthSyncConnectionState::Live);
        assert!(callback_states.lock().unwrap().len() >= 2);

        // 2. Duplicate snapshotId returns duplicate: true.
        let duplicate = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(duplicate.status(), 200);
        let dup_body: Value = duplicate.json().await.unwrap();
        assert_eq!(dup_body["duplicate"], true);

        // 3. Newer snapshot advances history.
        let t1 = t0 + 1_000;
        now_ms.store(t1, Ordering::SeqCst);
        let next_payload = json!({
            "schemaVersion": 2,
            "snapshotId": "snapshot-next",
            "reason": "manual",
            "sender": "iPhone",
            "sentAt": format_timestamp_ms(t1).unwrap(),
            "permissionGranted": true,
            "heartRate": 88,
            "heartRateSampleAt": format_timestamp_ms(t1).unwrap()
        });
        let next = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&next_payload)
            .send()
            .await
            .unwrap();
        assert_eq!(next.status(), 200);
        assert_eq!(server.get_status(false).heart_rate_history.len(), 2);

        // 4. Older snapshot is ignored without overwriting newer snapshot.
        let older_payload = json!({
            "schemaVersion": 2,
            "snapshotId": "snapshot-older",
            "sender": "iPhone",
            "sentAt": format_timestamp_ms(t0 - 5_000).unwrap(),
            "permissionGranted": true,
            "heartRate": 62
        });
        let older = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&older_payload)
            .send()
            .await
            .unwrap();
        assert_eq!(older.status(), 200);
        let older_body: Value = older.json().await.unwrap();
        assert_eq!(older_body["ignored"], "older");
        assert_eq!(
            server
                .get_status(false)
                .snapshot
                .as_ref()
                .unwrap()
                .heart_rate,
            Some(88.0)
        );

        // 5. Query-string token & invalid token are rejected with 401.
        let rejected_query = client
            .post(format!(
                "http://127.0.0.1:{port}/api/health/sync?token={TEST_TOKEN}"
            ))
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(rejected_query.status(), 401);

        let rejected = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", "wrong")
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(rejected.status(), 401);

        // 6. Status endpoint enforces auth, omits CORS & pairing token, and internal UI status exposes pairing URI.
        let unauth_status = client
            .get(format!("http://127.0.0.1:{port}/api/health/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_status.status(), 401);

        let status_resp = client
            .get(format!("http://127.0.0.1:{port}/api/health/status"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(status_resp.status(), 200);
        assert!(status_resp
            .headers()
            .get("access-control-allow-origin")
            .is_none());
        let http_status_json: Value = status_resp.json().await.unwrap();
        assert!(http_status_json.get("pairingToken").is_none());
        assert!(http_status_json.get("pairingPayloads").is_none());

        let ui_status = server.get_status(true);
        assert_eq!(ui_status.pairing_token.as_deref(), Some(TEST_TOKEN));
        assert_eq!(
            ui_status.connection_urls,
            vec![format!("http://192.168.1.20:{port}/api/health/sync")]
        );
        assert_eq!(
            ui_status.pairing_payloads,
            Some(vec![format!("winplate://192.168.1.20:{port}#{TEST_TOKEN}")])
        );

        // 7. Unknown route returns 404.
        let missing = client
            .get(format!("http://127.0.0.1:{port}/api/unknown"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 404);

        server.stop().await;
    }

    #[tokio::test]
    async fn enforces_64kib_body_limit_and_reports_413_and_400() {
        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0),
        )
        .unwrap();
        server.start().await.unwrap();
        let port = server.bound_port();
        let client = test_client();

        // Exactly 65536 bytes should pass the body cap and reach JSON parsing/validation.
        let mut exact_buf = br#"{"schemaVersion":2,"sender":"iPhone","sentAt":"2026-08-17T00:00:00.000Z","permissionGranted":true,"pad":""#.to_vec();
        let fill_len = MAX_BODY_BYTES - exact_buf.len() - 2;
        exact_buf.extend(std::iter::repeat_n(b'a', fill_len));
        exact_buf.extend_from_slice(br#""}"#);
        assert_eq!(exact_buf.len(), MAX_BODY_BYTES);

        let ok_resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .header("Content-Type", "application/json")
            .body(exact_buf)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), 200);

        // 65537 bytes exceeds the 64 KiB cap and must return 413.
        let mut too_large = br#"{"schemaVersion":2,"sender":"iPhone","sentAt":"2026-08-17T00:00:00.000Z","permissionGranted":true,"pad":""#.to_vec();
        let over_len = (MAX_BODY_BYTES + 1) - too_large.len() - 2;
        too_large.extend(std::iter::repeat_n(b'a', over_len));
        too_large.extend_from_slice(br#""}"#);
        assert_eq!(too_large.len(), MAX_BODY_BYTES + 1);

        let too_large_resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .header("Content-Type", "application/json")
            .body(too_large)
            .send()
            .await
            .unwrap();
        assert_eq!(too_large_resp.status(), 413);
        let too_large_json: Value = too_large_resp.json().await.unwrap();
        assert_eq!(too_large_json["detail"], "health payload is too large");
        assert_eq!(
            server.get_status(false).state,
            HealthSyncConnectionState::Error
        );

        // Invalid payload returns 400.
        let bad_resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&json!({ "schemaVersion": 99 }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), 400);

        server.stop().await;
    }

    #[tokio::test]
    async fn persists_heart_rate_history_atomically_across_restarts() {
        let dir = TempDirGuard::new("persist");
        let history_path = dir.path.join("health-heart-rate-history.json");
        let fixed_now = Utc::now().timestamp_millis();

        let make_server = || {
            HealthSyncServer::new(
                HealthSyncConfig::new(TEST_TOKEN)
                    .with_host("127.0.0.1")
                    .with_port(0)
                    .with_history_file_path(&history_path)
                    .with_now_fn(Arc::new(move || fixed_now)),
            )
            .unwrap()
        };

        let first = make_server();
        first.start().await.unwrap();
        let port = first.bound_port();
        let client = test_client();

        let ts = format_timestamp_ms(fixed_now).unwrap();
        let resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&json!({
                "schemaVersion": 2,
                "snapshotId": "snapshot-persisted",
                "sender": "iPhone",
                "sentAt": ts,
                "healthUpdatedAt": ts,
                "permissionGranted": true,
                "heartRate": 79,
                "heartRateSampleAt": ts
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        first.stop().await;

        let persisted: Value =
            serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
        assert_eq!(persisted["version"], 1);
        assert_eq!(persisted["points"][0]["heartRate"], 79.0);

        // No leftover `.tmp` files after atomic rename.
        let leftover_temps: Vec<_> = fs::read_dir(&dir.path)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover_temps.is_empty());

        let second = make_server();
        second.start().await.unwrap();
        assert_eq!(
            second
                .get_status(false)
                .heart_rate_history
                .iter()
                .map(|p| p.heart_rate)
                .collect::<Vec<_>>(),
            vec![79.0]
        );
        second.stop().await;
    }

    #[tokio::test]
    async fn marks_connection_stale_after_idle_window_and_publishes_desktop_status() {
        let now_ms = Arc::new(AtomicI64::new(
            DateTime::parse_from_rfc3339("2026-08-17T00:00:00.000Z")
                .unwrap()
                .timestamp_millis(),
        ));
        let now_clone = Arc::clone(&now_ms);
        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0)
                .with_now_fn(Arc::new(move || now_clone.load(Ordering::SeqCst))),
        )
        .unwrap();

        server
            .set_desktop_status_snapshot(&json!({
                "schemaVersion": 1,
                "sender": "Windows WinPlate",
                "sentAt": "2026-08-17T00:00:00.000Z",
                "weather": { "location": "北京", "condition": "晴", "temperature": 25 },
                "deepSeek": { "status": "Normal", "currency": "CNY", "balance": "42.00" }
            }))
            .unwrap();

        server.start().await.unwrap();
        let port = server.bound_port();
        let client = test_client();

        let ts = format_timestamp_ms(now_ms.load(Ordering::SeqCst)).unwrap();
        let resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&json!({
                "schemaVersion": 2,
                "snapshotId": "snapshot-stale",
                "sender": "iPhone",
                "sentAt": ts,
                "healthUpdatedAt": ts,
                "permissionGranted": true,
                "heartRate": 70,
                "heartRateSampleAt": ts
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["desktopStatus"]["weather"]["location"], "北京");
        assert_eq!(body["desktopStatus"]["deepSeek"]["balance"], "42.00");
        assert_eq!(
            server.get_status(false).state,
            HealthSyncConnectionState::Live
        );

        now_ms.fetch_add(STALE_AFTER_MS + 1, Ordering::SeqCst);
        let stale_status = server.get_status(false);
        assert_eq!(stale_status.state, HealthSyncConnectionState::Stale);
        assert_eq!(
            stale_status.snapshot.as_ref().unwrap().heart_rate,
            Some(70.0)
        );

        server.stop().await;
    }

    #[tokio::test]
    async fn syncs_v1_payload_and_heart_rate_sample_series() {
        let now_ms = DateTime::parse_from_rfc3339("2026-08-08T00:00:00.000Z")
            .unwrap()
            .timestamp_millis();
        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0)
                .with_now_fn(Arc::new(move || now_ms)),
        )
        .unwrap();
        server.start().await.unwrap();
        let port = server.bound_port();
        let client = test_client();

        // v1 payload without snapshotId or heartRateSampleAt falls back to healthUpdatedAt/sentAt.
        let v1_resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&json!({
                "schemaVersion": 1,
                "sender": "iPhone 16",
                "sentAt": "2026-08-07T21:00:00.000Z",
                "healthUpdatedAt": "2026-08-07T21:00:00.000Z",
                "permissionGranted": true,
                "heartRate": 68
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(v1_resp.status(), 200);

        // v2 payload with heartRateSamples series merges all points sorted & deduplicated.
        let v2_resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&json!({
                "schemaVersion": 2,
                "snapshotId": "series-1",
                "sender": "iPhone 16",
                "sentAt": "2026-08-08T00:00:00.000Z",
                "healthUpdatedAt": "2026-08-08T00:00:00.000Z",
                "permissionGranted": true,
                "heartRate": 90,
                "heartRateSampleAt": "2026-08-07T23:50:00.000Z",
                "heartRateSamples": [
                    { "sampleAt": "2026-08-07T22:00:00.000Z", "heartRate": 72 },
                    { "sampleAt": "2026-08-07T23:00:00.000Z", "bpm": 80 },
                    { "sampleAt": "2026-08-07T23:50:00.000Z", "heartRate": 90 }
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(v2_resp.status(), 200);

        let rates: Vec<f64> = server
            .get_status(false)
            .heart_rate_history
            .into_iter()
            .map(|p| p.heart_rate)
            .collect();
        assert_eq!(rates, vec![68.0, 72.0, 80.0, 90.0]);
        server.stop().await;
    }

    #[tokio::test]
    async fn recovers_from_corrupt_history_and_handles_idempotent_start_stop() {
        let dir = TempDirGuard::new("corrupt");
        let history_path = dir.path.join("health-heart-rate-history.json");
        fs::write(&history_path, "{corrupt json").unwrap();

        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0)
                .with_history_file_path(&history_path),
        )
        .unwrap();

        let status1 = server.start().await.unwrap();
        let port = server.bound_port();
        let status2 = server.start().await.unwrap();
        assert_eq!(status1.connection_urls, status2.connection_urls);
        assert_eq!(server.bound_port(), port);
        assert!(status1.heart_rate_history.is_empty());

        server.stop().await;
        server.stop().await;
    }

    #[cfg(windows)]
    #[test]
    fn config_from_paths_loads_or_creates_dpapi_token_and_history_path() {
        let dir = TempDirGuard::new("paths");
        let paths = WinPlatePaths::new(&dir.path);
        let cfg1 = HealthSyncConfig::from_paths(&paths).unwrap();
        let cfg2 = HealthSyncConfig::from_paths(&paths).unwrap();
        assert_eq!(cfg1.token, cfg2.token);
        assert!(cfg1.token.len() >= MIN_HEALTH_SYNC_TOKEN_LEN);
        assert_eq!(
            cfg1.history_file_path.as_deref(),
            Some(paths.health_heart_rate_history_path().as_path())
        );
    }
}
