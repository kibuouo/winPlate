use std::collections::HashMap;
use std::env;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::net::TcpListener;

use crate::error::LocalApiError;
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
    let app = build_router(service);
    axum::serve(listener, app)
        .await
        .map_err(|err| LocalApiError::Internal(format!("HTTP server error: {err}")))
}

/// Build the Axum router implementing all 28 WinPlate local-API endpoints (without browser CORS).
pub fn build_router(service: Arc<LocalApiService>) -> Router {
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
        .with_state(service)
}

fn decode_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, LocalApiError> {
    if body.trim_ascii().is_empty() {
        return Err(LocalApiError::Validation(
            "Request body is required".to_string(),
        ));
    }
    serde_json::from_slice::<T>(body)
        .map_err(|err| LocalApiError::Validation(format!("Invalid request payload: {err}")))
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
    body: Bytes,
) -> Result<Json<Value>, LocalApiError> {
    let trimmed = body.trim_ascii();
    let location = if trimmed.is_empty() || trimmed == b"null" {
        None
    } else {
        Some(decode_json::<WeatherLocationInput>(trimmed)?)
    };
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
    body: Bytes,
) -> Result<Json<Value>, LocalApiError> {
    let location = decode_json::<ManualWeatherLocationInput>(&body)?;
    Ok(Json(service.set_manual_weather_location(location).await?))
}

async fn get_weather_usage(
    State(service): State<Arc<LocalApiService>>,
) -> Result<Json<Value>, LocalApiError> {
    Ok(Json(service.get_weather_usage()?))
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
    body: Bytes,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    let payload = decode_json::<NotificationPayload>(&body)?;
    Ok(Json(service.push_notification(&payload)?))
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
    body: Bytes,
) -> Result<impl axum::response::IntoResponse, LocalApiError> {
    let payload = decode_json::<NotificationReadManyPayload>(&body)?;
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
                .header("content-type", "application/json")
                .body(Body::from(raw.to_string()))
                .unwrap(),
            None => Request::builder()
                .method(method)
                .uri(uri)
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
}
