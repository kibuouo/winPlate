use std::collections::HashMap;
use std::env;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::net::TcpListener;
use url::Url;

use crate::error::{json_error_response, LocalApiError};
use crate::notifications::{NotificationPayload, NotificationReadManyPayload};
use crate::service::LocalApiService;
use crate::weather::{ManualWeatherLocationInput, WeatherLocationInput};

pub const DEFAULT_BACKEND_PORT: u16 = 8765;

/// Resolve backend listen port from `WINPLATE_BACKEND_PORT`, falling back to `8765`.
pub fn resolve_backend_port() -> u16 {
    resolve_backend_port_from(env::var("WINPLATE_BACKEND_PORT").ok().as_deref())
}

pub fn resolve_backend_port_from(raw: Option<&str>) -> u16 {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_BACKEND_PORT)
}

/// Bind a TCP listener strictly to IPv4 loopback `127.0.0.1:<port>`.
pub async fn bind_local_listener(port: u16) -> Result<TcpListener, LocalApiError> {
    let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    TcpListener::bind(addr)
        .await
        .map_err(|err| LocalApiError::Internal(format!("Failed to bind {addr}: {err}")))
}

/// Serve the Axum router on a pre-bound loopback TCP listener.
pub async fn serve_router(
    listener: TcpListener,
    service: Arc<LocalApiService>,
) -> Result<(), LocalApiError> {
    serve_router_with_shutdown(listener, service, std::future::pending()).await
}

/// Serve the Axum router on a pre-bound loopback TCP listener with graceful shutdown.
pub async fn serve_router_with_shutdown<F>(
    listener: TcpListener,
    service: Arc<LocalApiService>,
    shutdown: F,
) -> Result<(), LocalApiError>
where
    F: Future<Output = ()> + Send + 'static,
{
    let expected_port = listener.local_addr().ok().map(|addr| addr.port());
    let app = build_router_for_port(service, expected_port);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(|err| LocalApiError::Internal(format!("HTTP server error: {err}")))
}

#[derive(Debug, Clone, Copy)]
struct SecurityConfig {
    expected_port: Option<u16>,
}

/// Build the Axum router implementing all 28 WinPlate local-API endpoints (without browser CORS).
pub fn build_router(service: Arc<LocalApiService>) -> Router {
    build_router_for_port(service, None)
}

/// Build the Axum router enforcing loopback `Host` (matching `expected_port` when provided),
/// `Origin`, and `Sec-Fetch-Site` protections against DNS-rebinding and webpage CSRF.
pub fn build_router_for_port(service: Arc<LocalApiService>, expected_port: Option<u16>) -> Router {
    let security = SecurityConfig { expected_port };
    Router::new()
        .route("/api/health", get(health))
        .route("/api/modules", get(modules))
        .route("/api/status", get(status))
        .route("/api/github/refresh", post(refresh_github))
        .route("/api/github/contributions", get(github_contributions))
        .route("/api/github/commits", get(github_commits))
        .route("/api/weather/refresh", post(refresh_weather))
        .route(
            "/api/weather/locations/search",
            get(search_weather_locations),
        )
        .route(
            "/api/weather/location/manual",
            post(set_manual_weather_location),
        )
        .route("/api/weather/usage", get(get_weather_usage))
        .route(
            "/api/weather/usage/official",
            post(refresh_weather_official_usage),
        )
        .route("/api/weather/alerts", get(get_weather_alerts))
        .route(
            "/api/weather/alerts/{alert_id}",
            get(get_weather_alert_detail),
        )
        .route("/api/mail/settings", get(get_mail_settings))
        .route("/api/mail/connect", post(connect_mail))
        .route("/api/mail/outline", get(get_mail_outline))
        .route("/api/mail/refresh", post(refresh_mail_outline))
        .route("/api/mail/read-all", post(mark_mail_messages_read))
        .route(
            "/api/mail/messages/{uid}/read",
            post(read_mail_message_detail),
        )
        .route(
            "/api/mail/messages/{uid}/unread",
            post(mark_mail_message_unread),
        )
        .route("/api/mail/messages/{uid}", get(get_mail_message_detail))
        .route("/api/notifications", get(get_notifications))
        .route("/api/notifications", post(create_notification))
        .route(
            "/api/notifications/read-many",
            post(mark_development_notifications_as_read),
        )
        .route(
            "/api/notifications/read-all",
            post(mark_notifications_as_read),
        )
        .route(
            "/api/notifications/{notification_id}/read",
            post(mark_notification_as_read),
        )
        .route("/api/notifications/read", delete(delete_read_notifications))
        .route("/api/notifications", delete(delete_notifications))
        .layer(middleware::from_fn_with_state(
            security,
            enforce_loopback_origin_middleware,
        ))
        .with_state(service)
}

fn is_allowed_host(raw: &str, expected_port: Option<u16>) -> bool {
    if raw.is_empty()
        || raw.bytes().any(|b| {
            b.is_ascii_whitespace()
                || b.is_ascii_control()
                || matches!(b, b'@' | b'/' | b'\\' | b'?' | b'#')
        })
    {
        return false;
    }

    let (host, port) = if let Some(rest) = raw.strip_prefix('[') {
        let Some((addr, after)) = rest.split_once(']') else {
            return false;
        };
        if addr != "::1" {
            return false;
        }
        let port = if after.is_empty() {
            None
        } else if let Some(p_str) = after.strip_prefix(':') {
            if p_str.is_empty() || !p_str.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            let Ok(parsed) = p_str.parse::<u16>() else {
                return false;
            };
            if parsed == 0 {
                return false;
            }
            Some(parsed)
        } else {
            return false;
        };
        ("::1", port)
    } else if let Some((h, p_str)) = raw.split_once(':') {
        if p_str.contains(':') || p_str.is_empty() || !p_str.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let Ok(parsed) = p_str.parse::<u16>() else {
            return false;
        };
        if parsed == 0 {
            return false;
        }
        (h, Some(parsed))
    } else {
        (raw, None)
    };

    if !(host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost")) && host != "::1" {
        return false;
    }

    match expected_port {
        Some(expected) => port == Some(expected),
        None => true,
    }
}

fn is_allowed_origin(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("null") {
        return true;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !(parsed.path().is_empty() || parsed.path() == "/")
    {
        return false;
    }
    match parsed.scheme() {
        "tauri" => parsed.port().is_none() && matches!(parsed.host_str(), Some("localhost") | None),
        "http" | "https" => match parsed.host_str() {
            Some("tauri.localhost") | Some("ipc.localhost") => parsed.port().is_none(),
            Some("127.0.0.1") | Some("localhost") | Some("[::1]") | Some("::1") => true,
            _ => false,
        },
        _ => false,
    }
}

fn validate_request_headers(
    headers: &HeaderMap,
    security: SecurityConfig,
) -> Result<(), &'static str> {
    let mut host_iter = headers.get_all(header::HOST).iter();
    let Some(host_val) = host_iter.next() else {
        return Err("Forbidden: missing Host header");
    };
    if host_iter.next().is_some() {
        return Err("Forbidden: duplicate Host header");
    }
    let Ok(host_str) = host_val.to_str() else {
        return Err("Forbidden: invalid Host header");
    };
    if !is_allowed_host(host_str, security.expected_port) {
        return Err("Forbidden: untrusted Host header");
    }

    for sec_fetch_site in headers.get_all("sec-fetch-site") {
        let Ok(val) = sec_fetch_site.to_str() else {
            return Err("Forbidden: invalid Sec-Fetch-Site header");
        };
        let normalized = val.trim().to_ascii_lowercase();
        if normalized == "cross-site"
            || !matches!(normalized.as_str(), "same-origin" | "same-site" | "none")
        {
            return Err("Forbidden: cross-site request blocked");
        }
    }

    let mut origin_iter = headers.get_all(header::ORIGIN).iter();
    if let Some(origin_val) = origin_iter.next() {
        if origin_iter.next().is_some() {
            return Err("Forbidden: duplicate Origin header");
        }
        let Ok(origin_str) = origin_val.to_str() else {
            return Err("Forbidden: invalid Origin header");
        };
        if !is_allowed_origin(origin_str) {
            return Err("Forbidden: cross-origin request blocked");
        }
    }

    Ok(())
}

async fn enforce_loopback_origin_middleware(
    State(security): State<SecurityConfig>,
    req: Request,
    next: Next,
) -> Response {
    if let Err(reason) = validate_request_headers(req.headers(), security) {
        return json_error_response(StatusCode::FORBIDDEN, reason);
    }
    next.run(req).await
}

struct AppJson<T>(T);

fn map_json_rejection(rejection: JsonRejection) -> Response {
    let status = rejection.status();
    let detail = match &rejection {
        JsonRejection::MissingJsonContentType(_) => {
            "Expected request with `Content-Type: application/json`".to_string()
        }
        JsonRejection::JsonSyntaxError(err) => {
            format!("Invalid request payload: {}", err.body_text())
        }
        JsonRejection::JsonDataError(err) => {
            format!("Invalid request payload: {}", err.body_text())
        }
        JsonRejection::BytesRejection(err) => err.body_text(),
        _ => rejection.body_text(),
    };
    json_error_response(status, &detail)
}

impl<T, S> FromRequest<S> for AppJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(val)) => Ok(Self(val)),
            Err(rejection) => Err(map_json_rejection(rejection)),
        }
    }
}

struct OptionalAppJson<T>(Option<T>);

impl<T, S> FromRequest<S> for OptionalAppJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        if req.headers().contains_key(header::CONTENT_TYPE) {
            match Json::<Option<T>>::from_request(req, state).await {
                Ok(Json(val)) => Ok(Self(val)),
                Err(rejection) => Err(map_json_rejection(rejection)),
            }
        } else {
            let bytes = Bytes::from_request(req, state)
                .await
                .map_err(|err| json_error_response(err.status(), &err.body_text()))?;
            if bytes.trim_ascii().is_empty() {
                Ok(Self(None))
            } else {
                Err(json_error_response(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "Expected request with `Content-Type: application/json`",
                ))
            }
        }
    }
}

fn parse_query_bool(raw: Option<&str>, default: bool) -> Result<bool, LocalApiError> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(default);
    };
    match val.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(LocalApiError::Validation(format!(
            "Invalid boolean query value: {val}"
        ))),
    }
}

fn parse_query_limit(raw: Option<&str>, default: usize) -> Result<usize, LocalApiError> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(default);
    };
    let parsed = val
        .parse::<isize>()
        .map_err(|_| LocalApiError::Validation(format!("Invalid integer query value: {val}")))?;
    Ok(if parsed <= 1 {
        1
    } else {
        usize::try_from(parsed).unwrap_or(50)
    })
}

async fn health(State(service): State<Arc<LocalApiService>>) -> Json<Value> {
    Json(service.health())
}

async fn modules(State(service): State<Arc<LocalApiService>>) -> Json<Value> {
    Json(service.modules())
}

async fn status(
    State(service): State<Arc<LocalApiService>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, LocalApiError> {
    let force = parse_query_bool(query.get("force").map(String::as_str), false)?;
    Ok(Json(service.status(force).await?))
}

async fn refresh_github(
    State(service): State<Arc<LocalApiService>>,
) -> Result<Json<Value>, LocalApiError> {
    Ok(Json(service.refresh_github().await?))
}

async fn github_contributions(
    State(service): State<Arc<LocalApiService>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, LocalApiError> {
    let date = query.get("date").map(String::as_str);
    let month = query.get("month").map(String::as_str);
    Ok(Json(service.github_contributions(date, month).await?))
}

async fn github_commits(
    State(service): State<Arc<LocalApiService>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, LocalApiError> {
    let repository = query.get("repository").map(String::as_str).ok_or_else(|| {
        LocalApiError::Validation("repository query parameter is required".to_string())
    })?;
    let date = query.get("date").map(String::as_str);
    let month = query.get("month").map(String::as_str);
    Ok(Json(service.github_commits(repository, date, month).await?))
}

async fn refresh_weather(
    State(service): State<Arc<LocalApiService>>,
    OptionalAppJson(location): OptionalAppJson<WeatherLocationInput>,
) -> Result<Json<Value>, LocalApiError> {
    Ok(Json(service.refresh_weather(location).await?))
}

async fn search_weather_locations(
    State(service): State<Arc<LocalApiService>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, LocalApiError> {
    let q = query.get("q").map(String::as_str).unwrap_or("");
    Ok(Json(service.search_weather_locations(q).await?))
}

async fn set_manual_weather_location(
    State(service): State<Arc<LocalApiService>>,
    AppJson(location): AppJson<ManualWeatherLocationInput>,
) -> Result<Json<Value>, LocalApiError> {
    Ok(Json(service.set_manual_weather_location(location).await?))
}

async fn get_weather_usage(
    State(service): State<Arc<LocalApiService>>,
) -> Result<Json<Value>, LocalApiError> {
    Ok(Json(service.get_weather_usage_async().await?))
}

async fn refresh_weather_official_usage(
    State(service): State<Arc<LocalApiService>>,
) -> Result<Json<Value>, LocalApiError> {
    Ok(Json(service.refresh_weather_official_usage().await?))
}

async fn get_weather_alerts(
    State(service): State<Arc<LocalApiService>>,
) -> Result<Json<Value>, LocalApiError> {
    Ok(Json(service.get_weather_alerts().await?))
}

async fn get_weather_alert_detail(
    State(service): State<Arc<LocalApiService>>,
    Path(alert_id): Path<String>,
) -> Result<Json<Value>, LocalApiError> {
    Ok(Json(service.get_weather_alert_detail(&alert_id).await?))
}

async fn get_mail_settings(
    State(service): State<Arc<LocalApiService>>,
) -> impl axum::response::IntoResponse {
    Json(service.get_mail_settings())
}

async fn connect_mail(
    State(service): State<Arc<LocalApiService>>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(service.connect_mail().await?))
}

async fn get_mail_outline(
    State(service): State<Arc<LocalApiService>>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(service.get_mail_outline().await?))
}

async fn refresh_mail_outline(
    State(service): State<Arc<LocalApiService>>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(service.refresh_mail_outline().await?))
}

async fn mark_mail_messages_read(
    State(service): State<Arc<LocalApiService>>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(service.mark_mail_messages_read().await?))
}

async fn read_mail_message_detail(
    State(service): State<Arc<LocalApiService>>,
    Path(uid): Path<String>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(service.read_mail_message_detail(&uid).await?))
}

async fn mark_mail_message_unread(
    State(service): State<Arc<LocalApiService>>,
    Path(uid): Path<String>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(service.mark_mail_message_unread(&uid).await?))
}

async fn get_mail_message_detail(
    State(service): State<Arc<LocalApiService>>,
    Path(uid): Path<String>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(service.get_mail_message_detail(&uid).await?))
}

async fn get_notifications(
    State(service): State<Arc<LocalApiService>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    let limit = parse_query_limit(query.get("limit").map(String::as_str), 50)?;
    Ok(Json(service.notification_summary(limit).await?))
}

async fn create_notification(
    State(service): State<Arc<LocalApiService>>,
    AppJson(payload): AppJson<NotificationPayload>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(service.push_notification_async(payload).await?))
}

async fn mark_notification_as_read(
    State(service): State<Arc<LocalApiService>>,
    Path(notification_id): Path<String>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(
        service.mark_notification_read(&notification_id).await?,
    ))
}

async fn mark_development_notifications_as_read(
    State(service): State<Arc<LocalApiService>>,
    AppJson(payload): AppJson<NotificationReadManyPayload>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(
        service
            .mark_development_notifications_read(&payload.ids)
            .await?,
    ))
}

async fn mark_notifications_as_read(
    State(service): State<Arc<LocalApiService>>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(service.mark_all_notifications_read().await?))
}

async fn delete_read_notifications(
    State(service): State<Arc<LocalApiService>>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(service.clear_read_notifications().await?))
}

async fn delete_notifications(
    State(service): State<Arc<LocalApiService>>,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    Ok(Json(service.clear_notifications().await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Clock, MemoryConfigProvider};
    use crate::db::Database;
    use crate::github::{
        BoxGitHubFuture, GitHubHttpResponse, GitHubHttpTransport, GitHubTransportError,
    };
    use crate::mail::{parse_imap_message, MailConfig, MailOutlineItem, MailTransport};
    use crate::weather::{
        BoxWeatherFuture, WeatherAuthKind, WeatherHttpResponse, WeatherHttpTransport,
    };
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use serde_json::json;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::time::Duration;
    use tempfile::TempDir;
    use tower::ServiceExt as _;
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

    struct MockMailTransport;
    impl MailTransport for MockMailTransport {
        fn probe_inbox(&self, _config: &MailConfig) -> Result<(), LocalApiError> {
            Ok(())
        }
        fn fetch_outline(
            &self,
            _config: &MailConfig,
            _since_imap_date: &str,
        ) -> Result<(Vec<MailOutlineItem>, usize), LocalApiError> {
            let raw = b"From: Dev <dev@example.com>\r\nSubject: Sprint Update\r\nMessage-ID: <m1@ex>\r\n\r\nReady for review";
            Ok((vec![parse_imap_message("101", raw, &[])], 1))
        }
        fn fetch_message(
            &self,
            _config: &MailConfig,
            uid: &str,
            mark_read: bool,
        ) -> Result<(Vec<u8>, Vec<String>, bool), LocalApiError> {
            let raw = format!(
                "From: Dev <dev@example.com>\r\nTo: User <user@qq.com>\r\nSubject: Detail {uid}\r\n\r\nMessage body {uid}"
            );
            let flags = if mark_read {
                vec!["\\Seen".to_string()]
            } else {
                Vec::new()
            };
            Ok((raw.into_bytes(), flags, mark_read))
        }
        fn set_seen_flag(
            &self,
            _config: &MailConfig,
            _uid: &str,
            _seen: bool,
        ) -> Result<(), LocalApiError> {
            Ok(())
        }
        fn mark_all_seen(&self, _config: &MailConfig) -> Result<usize, LocalApiError> {
            Ok(1)
        }
    }

    struct MockWeatherTransport;
    impl WeatherHttpTransport for MockWeatherTransport {
        fn get<'a>(
            &'a self,
            url: &'a str,
            _auth_kind: WeatherAuthKind,
            _auth_token: &'a str,
            _timeout: Duration,
        ) -> BoxWeatherFuture<'a, Result<WeatherHttpResponse, String>> {
            Box::pin(async move {
                let body = if url.contains("/geo/v2/city/lookup") {
                    json!({
                        "code": "200",
                        "location": [{
                            "id": "101280101",
                            "name": "广州",
                            "adm1": "广东省",
                            "adm2": "广州",
                            "country": "中国",
                            "lat": "23.13",
                            "lon": "113.26"
                        }]
                    })
                } else if url.contains("/v7/weather/now") {
                    json!({
                        "code": "200",
                        "updateTime": "2026-07-15T10:00+08:00",
                        "now": {
                            "temp": "28",
                            "feelsLike": "30",
                            "icon": "101",
                            "text": "晴",
                            "humidity": "60",
                            "precip": "0.0",
                            "pressure": "1010",
                            "vis": "20",
                            "windDir": "南风",
                            "windScale": "2"
                        }
                    })
                } else if url.contains("/v7/weather/24h") {
                    json!({"code": "200", "hourly": [{"pop": "10"}]})
                } else if url.contains("/v7/weather/7d") {
                    json!({
                        "code": "200",
                        "daily": [{
                            "fxDate": "2026-07-15",
                            "iconDay": "100",
                            "textDay": "晴",
                            "textNight": "晴",
                            "tempMax": "32",
                            "tempMin": "24",
                            "precip": "0"
                        }]
                    })
                } else {
                    json!({"code": "200"})
                };
                Ok(WeatherHttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&body).unwrap(),
                })
            })
        }
    }

    struct MockGitHubTransport;
    impl GitHubHttpTransport for MockGitHubTransport {
        fn get<'a>(
            &'a self,
            url: &'a str,
            _headers: &'a [(String, String)],
            _timeout: Duration,
        ) -> BoxGitHubFuture<'a, Result<GitHubHttpResponse, GitHubTransportError>> {
            Box::pin(async move {
                if url.ends_with("/users/kibuouo") {
                    Ok(GitHubHttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&json!({
                            "login": "kibuouo",
                            "name": "Kibo",
                            "public_repos": 2,
                            "followers": 3
                        }))
                        .unwrap(),
                    })
                } else if url.contains("/users/kibuouo/repos") {
                    Ok(GitHubHttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&json!([{
                            "name": "winPlate",
                            "full_name": "kibuouo/winPlate",
                            "language": "Rust",
                            "stargazers_count": 10,
                            "forks_count": 1,
                            "pushed_at": "2026-07-15T00:00:00Z"
                        }]))
                        .unwrap(),
                    })
                } else if url.contains("/contributions?") {
                    Ok(GitHubHttpResponse {
                        status: 200,
                        body: b"".to_vec(),
                    })
                } else {
                    Ok(GitHubHttpResponse {
                        status: 404,
                        body: b"{}".to_vec(),
                    })
                }
            })
        }
        fn post_json<'a>(
            &'a self,
            _url: &'a str,
            _headers: &'a [(String, String)],
            _body: &'a [u8],
            _timeout: Duration,
        ) -> BoxGitHubFuture<'a, Result<GitHubHttpResponse, GitHubTransportError>> {
            Box::pin(async {
                Ok(GitHubHttpResponse {
                    status: 404,
                    body: b"{}".to_vec(),
                })
            })
        }
    }

    fn setup_router() -> (TempDir, Router, Arc<LocalApiService>) {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("router.db"));
        let clock = Arc::new(TestClock::new(1_784_116_800_000));
        let settings = ServiceSettings {
            qweather_api_key: "qw-key".to_string(),
            qq_mail_address: "user@qq.com".to_string(),
            qq_mail_auth_code: "auth".to_string(),
            ..Default::default()
        };
        let config = Arc::new(MemoryConfigProvider::new(settings));
        config.set_github_username("kibuouo");
        let service = Arc::new(LocalApiService::with_dependencies(
            db,
            config,
            clock,
            Arc::new(MockMailTransport),
            Arc::new(MockWeatherTransport),
            Arc::new(MockGitHubTransport),
        ));
        service.startup().unwrap();
        let router = build_router(service.clone());
        (dir, router, service)
    }

    async fn call_json(
        router: &Router,
        method: Method,
        uri: &str,
        body: Option<&str>,
    ) -> (StatusCode, axum::http::HeaderMap, Value) {
        let req = match body {
            Some(raw) => Request::builder()
                .method(method)
                .uri(uri)
                .header("host", "127.0.0.1:8765")
                .header("content-type", "application/json")
                .body(Body::from(raw.to_string()))
                .unwrap(),
            None => Request::builder()
                .method(method)
                .uri(uri)
                .header("host", "127.0.0.1:8765")
                .body(Body::empty())
                .unwrap(),
        };
        let resp = router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json_val = serde_json::from_slice(&bytes).unwrap();
        (status, headers, json_val)
    }

    #[test]
    fn resolve_backend_port_validates_and_defaults_to_8765() {
        assert_eq!(resolve_backend_port_from(None), 8765);
        assert_eq!(resolve_backend_port_from(Some("")), 8765);
        assert_eq!(resolve_backend_port_from(Some("0")), 8765);
        assert_eq!(resolve_backend_port_from(Some("abc")), 8765);
        assert_eq!(resolve_backend_port_from(Some("19001")), 19001);
    }

    #[tokio::test]
    async fn router_exposes_all_28_endpoints_without_cors_and_matches_json_contracts() {
        let (_dir, router, _svc) = setup_router();

        // 1. Health & no browser CORS headers
        let (st, headers, val) = call_json(&router, Method::GET, "/api/health", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["status"], "ok");
        assert!(headers.get("access-control-allow-origin").is_none());

        // 2. Modules
        let (st, _, val) = call_json(&router, Method::GET, "/api/modules", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["modules"].as_array().unwrap().len(), 7);

        // 3. Status & GitHub endpoints
        let (st, _, val) = call_json(&router, Method::GET, "/api/status", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["github"]["source"], "github");
        assert_eq!(val["weather"]["source"], "unconfigured");

        let (st, _, val) = call_json(&router, Method::POST, "/api/github/refresh", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["username"], "@kibuouo");

        let (st, _, val) = call_json(
            &router,
            Method::GET,
            "/api/github/contributions?date=2026-07-15",
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["rangeType"], "date");

        let (st, _, _) = call_json(&router, Method::GET, "/api/github/contributions", None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, _, val) = call_json(
            &router,
            Method::GET,
            "/api/github/commits?repository=kibuouo/winPlate&month=2026-07",
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["repository"], "kibuouo/winPlate");

        let (st, _, _) = call_json(&router, Method::GET, "/api/github/commits", None).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

        // 4. Weather endpoints (including empty-body POST without Content-Type!)
        let (st, _, _) = call_json(&router, Method::POST, "/api/weather/refresh", None).await;
        assert_eq!(st, StatusCode::OK);

        let (st, _, val) = call_json(
            &router,
            Method::POST,
            "/api/weather/refresh",
            Some(r#"{"latitude":23.13,"longitude":113.26}"#),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["location"], "广州, 广东省");

        let (st, _, _) = call_json(
            &router,
            Method::POST,
            "/api/weather/refresh",
            Some(r#"{"latitude":95,"longitude":113.26}"#),
        )
        .await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

        let (st, _, val) = call_json(
            &router,
            Method::GET,
            "/api/weather/locations/search?q=Guangzhou",
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["locations"][0]["id"], "101280101");

        let (st, _, val) = call_json(
            &router,
            Method::POST,
            "/api/weather/location/manual",
            Some(r#"{"locationId":"101280101","name":"广州","adm1":"广东省","latitude":23.13,"longitude":113.26}"#),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["locationQuery"], "101280101");

        let (st, _, val) = call_json(&router, Method::GET, "/api/weather/usage", None).await;
        assert_eq!(st, StatusCode::OK);
        assert!(val["used"].as_i64().unwrap() > 0);

        let (st, _, val) =
            call_json(&router, Method::POST, "/api/weather/usage/official", None).await;
        assert_eq!(st, StatusCode::BAD_GATEWAY);
        assert!(val["detail"].as_str().is_some());

        let (st, _, val) = call_json(&router, Method::GET, "/api/weather/alerts", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["availability"], "unconfigured");

        let (st, _, _) =
            call_json(&router, Method::GET, "/api/weather/alerts/missing-id", None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // 5. Mail endpoints
        let (st, _, val) = call_json(&router, Method::GET, "/api/mail/settings", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["configured"], true);
        assert_eq!(val["connected"], false);

        let (st, _, val) = call_json(&router, Method::POST, "/api/mail/connect", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["connected"], true);

        let (st, _, val) = call_json(&router, Method::GET, "/api/mail/outline", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["items"][0]["uid"], "101");

        let (st, _, val) = call_json(&router, Method::POST, "/api/mail/refresh", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["unreadCount"], 1);

        let (st, _, val) = call_json(&router, Method::GET, "/api/mail/messages/101", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["markedRead"], false);

        let (st, _, val) =
            call_json(&router, Method::POST, "/api/mail/messages/101/read", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["markedRead"], true);

        let (st, _, val) =
            call_json(&router, Method::POST, "/api/mail/messages/101/unread", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["markedUnread"], true);

        let (st, _, val) = call_json(&router, Method::POST, "/api/mail/read-all", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["markedCount"], 1);

        // 6. Notification endpoints
        let (st, _, val) = call_json(
            &router,
            Method::POST,
            "/api/notifications",
            Some(r#"{"id":"codex:1","source":"codex","title":"Done","message":"OK","level":"success"}"#),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["id"], "codex:1");

        let (st, _, val) =
            call_json(&router, Method::GET, "/api/notifications?limit=10", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["unreadCount"], 1);

        let (st, _, val) = call_json(
            &router,
            Method::POST,
            "/api/notifications/read-many",
            Some(r#"{"ids":["codex:1"]}"#),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["unreadCount"], 0);

        let _ = call_json(
            &router,
            Method::POST,
            "/api/notifications",
            Some(r#"{"id":"sys:1","source":"system","title":"Info","message":"Hi"}"#),
        )
        .await;

        let (st, _, val) =
            call_json(&router, Method::POST, "/api/notifications/sys:1/read", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["unreadCount"], 0);

        let _ = call_json(
            &router,
            Method::POST,
            "/api/notifications",
            Some(r#"{"id":"sys:2","source":"system","title":"Unread"}"#),
        )
        .await;
        let (st, _, val) =
            call_json(&router, Method::POST, "/api/notifications/read-all", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["unreadCount"], 0);

        let (st, _, val) =
            call_json(&router, Method::DELETE, "/api/notifications/read", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["items"].as_array().unwrap().len(), 0);

        let _ = call_json(
            &router,
            Method::POST,
            "/api/notifications",
            Some(r#"{"id":"sys:3","source":"system","title":"Clear Me"}"#),
        )
        .await;
        let (st, _, val) = call_json(&router, Method::DELETE, "/api/notifications", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(val["items"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn bind_local_listener_binds_loopback_ipv4_only() {
        let listener = bind_local_listener(0).await.unwrap();
        let addr = listener.local_addr().unwrap();
        assert_eq!(addr.ip(), std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    #[tokio::test]
    async fn router_blocks_dns_rebinding_host_and_cross_site_origins() {
        let (_dir, _router, svc) = setup_router();
        let router = build_router_for_port(svc, Some(8765));

        // Missing Host -> 403
        let req = Request::builder()
            .method(Method::GET)
            .uri("/api/health")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            router.clone().oneshot(req).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        // Untrusted Host / mismatched port -> 403
        for bad_host in [
            "attacker.example:8765",
            "127.0.0.1.evil.com:8765",
            "127.0.0.1:9999",
            "127.0.0.1",
            "192.168.1.2:8765",
            "localhost:8765@evil.com",
        ] {
            let req = Request::builder()
                .method(Method::GET)
                .uri("/api/health")
                .header("host", bad_host)
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                router.clone().oneshot(req).await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "expected 403 for host {bad_host}"
            );
        }

        // Allowed loopback Hosts -> 200
        for ok_host in [
            "127.0.0.1:8765",
            "localhost:8765",
            "LOCALHOST:8765",
            "[::1]:8765",
        ] {
            let req = Request::builder()
                .method(Method::GET)
                .uri("/api/health")
                .header("host", ok_host)
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                router.clone().oneshot(req).await.unwrap().status(),
                StatusCode::OK,
                "expected 200 for host {ok_host}"
            );
        }

        // Cross-site Origin -> 403
        for bad_origin in [
            "https://evil.example",
            "http://evil.example:8765",
            "http://192.168.1.5:8765",
            "file://",
            "http://tauri.localhost:8765",
        ] {
            let req = Request::builder()
                .method(Method::POST)
                .uri("/api/mail/read-all")
                .header("host", "127.0.0.1:8765")
                .header("origin", bad_origin)
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                router.clone().oneshot(req).await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "expected 403 for origin {bad_origin}"
            );
        }

        // Sec-Fetch-Site: cross-site (even with Origin: null) -> 403
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/mail/read-all")
            .header("host", "127.0.0.1:8765")
            .header("origin", "null")
            .header("sec-fetch-site", "cross-site")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            router.clone().oneshot(req).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        // Allowed Tauri & loopback origins -> allowed
        for ok_origin in [
            "http://tauri.localhost",
            "https://tauri.localhost",
            "http://ipc.localhost",
            "tauri://localhost",
            "http://127.0.0.1:8765",
            "http://localhost:5173",
            "null",
        ] {
            let req = Request::builder()
                .method(Method::GET)
                .uri("/api/health")
                .header("host", "127.0.0.1:8765")
                .header("origin", ok_origin)
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                router.clone().oneshot(req).await.unwrap().status(),
                StatusCode::OK,
                "expected 200 for origin {ok_origin}"
            );
        }
    }

    #[tokio::test]
    async fn router_enforces_json_content_type_and_rejects_injection_and_sanitizes_500() {
        let (dir, router, _svc) = setup_router();

        // Missing or text/plain Content-Type on JSON POST routes -> 415 Unsupported Media Type.
        for (uri, body) in [
            (
                "/api/notifications",
                r#"{"id":"x","source":"system","title":"Hi"}"#,
            ),
            ("/api/notifications/read-many", r#"{"ids":["x"]}"#),
            (
                "/api/weather/location/manual",
                r#"{"locationId":"101280101"}"#,
            ),
            (
                "/api/weather/refresh",
                r#"{"latitude":23.13,"longitude":113.26}"#,
            ),
        ] {
            let req_plain = Request::builder()
                .method(Method::POST)
                .uri(uri)
                .header("host", "127.0.0.1:8765")
                .header("content-type", "text/plain")
                .body(Body::from(body))
                .unwrap();
            assert_eq!(
                router.clone().oneshot(req_plain).await.unwrap().status(),
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "expected 415 for text/plain on {uri}"
            );

            let req_no_ct = Request::builder()
                .method(Method::POST)
                .uri(uri)
                .header("host", "127.0.0.1:8765")
                .body(Body::from(body))
                .unwrap();
            assert_eq!(
                router.clone().oneshot(req_no_ct).await.unwrap().status(),
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "expected 415 for missing Content-Type on {uri}"
            );
        }

        // Mail UID sequence-range injection (`1:99`) -> 400 Bad Request.
        for (method, uri) in [
            (Method::GET, "/api/mail/messages/1:99"),
            (Method::POST, "/api/mail/messages/1:99/read"),
            (Method::POST, "/api/mail/messages/1:99/unread"),
        ] {
            let (st, _, _) = call_json(&router, method, uri, None).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {uri}");
        }

        // GitHub path traversal (`../..`) and extreme date (`+262142-12-31`) -> 400 without panic.
        let (st, _, _) = call_json(
            &router,
            Method::GET,
            "/api/github/commits?repository=../..&date=2026-07-11",
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, _, _) = call_json(
            &router,
            Method::GET,
            "/api/github/contributions?date=+262142-12-31",
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // Sanitized HTTP 500: remove DB directory and pass a path inside a file so SQLite open fails.
        let file_instead_of_dir = dir.path().join("not-a-dir");
        std::fs::write(&file_instead_of_dir, b"x").unwrap();
        let broken_db = Database::new(file_instead_of_dir.join("broken.db"));
        let broken_svc = Arc::new(LocalApiService::with_dependencies(
            broken_db,
            Arc::new(MemoryConfigProvider::new(ServiceSettings::default())),
            Arc::new(TestClock::new(1_784_116_800_000)),
            Arc::new(MockMailTransport),
            Arc::new(MockWeatherTransport),
            Arc::new(MockGitHubTransport),
        ));
        let broken_router = build_router(broken_svc);
        let (st, _, val) = call_json(&broken_router, Method::GET, "/api/notifications", None).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(val["detail"], "Internal server error");
    }

    #[tokio::test]
    async fn serve_router_with_shutdown_stops_cleanly_on_signal() {
        let (_dir, _router, svc) = setup_router();
        let listener = bind_local_listener(0).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();

        let server_task = tokio::spawn(async move {
            serve_router_with_shutdown(listener, svc, async move {
                let _ = rx.await;
            })
            .await
        });

        let client = reqwest::Client::new();
        let resp = client
            .get(format!("http://{addr}/api/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let _ = tx.send(());
        let outcome = tokio::time::timeout(Duration::from_secs(5), server_task)
            .await
            .unwrap()
            .unwrap();
        assert!(outcome.is_ok());
    }
}
