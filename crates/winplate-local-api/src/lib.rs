//! WinPlate local API crate: SQLite storage, notifications, mail, weather, GitHub, and Axum HTTP router.

pub mod config;
pub mod db;
pub mod error;
pub mod github;
pub mod http_router;
pub mod mail;
pub mod notifications;
pub mod service;
pub mod weather;

pub use config::{
    Clock, ConfigProvider, MemoryConfigProvider, SettingsConfigProvider, SystemClock,
};
pub use db::{Database, CURRENT_SCHEMA_VERSION};
pub use error::LocalApiError;
pub use github::{GitHubHttpTransport, GitHubService, ReqwestGitHubTransport};
pub use http_router::{
    bind_local_listener, build_router, build_router_for_port, resolve_backend_port,
    resolve_backend_port_from, serve_router, serve_router_with_shutdown, DEFAULT_BACKEND_PORT,
};
pub use mail::{
    ImapMailTransport, MailConfig, MailMarkAllReadResponse, MailMarkUnreadResponse,
    MailMessageDetail, MailOutlineItem, MailOutlineResponse, MailService, MailSettingsResponse,
    MailTransport,
};
pub use notifications::{
    DigestSnapshot, NotificationApiSummary, NotificationDetail, NotificationDetailResponse,
    NotificationManager, NotificationPayload, NotificationReadManyPayload, NotificationRecord,
    NotificationSummaryService, PublishNotification,
};
pub use service::{public_modules, BackendModuleEntry, LocalApiService};
pub use weather::{
    ManualWeatherLocationInput, ReqwestWeatherTransport, StoredWeatherLocation,
    WeatherHttpTransport, WeatherLocationInput, WeatherService, QWEATHER_CACHE_SECONDS,
    QWEATHER_MONTHLY_LIMIT,
};
