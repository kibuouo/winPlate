pub mod digest;
pub mod health;
pub mod icons;
pub mod modules;
pub mod notification;
pub mod taxonomy;
pub mod usage;

pub use digest::{
    build_groups, category_for_source, create_local_digest, dedupe_notifications, digest_hash,
    highest_severity, highest_severity_values, score_notification, severity_for_notification,
    weather_alert_color_from_meta, DigestGroup, DigestGroupDefinition, DigestPriority, LocalDigest,
    GROUPS,
};
pub use health::{
    build_heart_rate_csv, build_heart_rate_export_filename, escape_csv_field,
    filter_heart_rate_history, format_export_timestamp, format_iso_millis, heart_rate_range,
    heart_rate_stats, merge_heart_rate_history, normalize_heart_rate_history,
    normalize_incoming_heart_rate_samples, parse_health_date, parse_health_timestamp,
    read_heart_rate, HealthError, HeartRatePoint, HeartRateRangeConfig, HeartRateSnapshotInput,
    HeartRateStats, RawHeartRatePoint, CSV_HEADERS, DAY_WINDOW_MS, HEART_RATE_HISTORY_WINDOW_MS,
    MAX_HEART_RATE, MAX_HEART_RATE_HISTORY_POINTS, MIN_HEART_RATE,
    SWIFT_REFERENCE_DATE_OFFSET_SECONDS,
};
pub use icons::{is_smart_notification_icon_key, normalize_smart_notification_icon_key, ICON_KEYS};
pub use modules::{
    clamp_refresh_seconds, default_module_order, get_module_meta, modules_for_view,
    normalize_module_order, ordered_modules, ModuleView, StatusModule, MODULES,
};
pub use notification::{
    build_copy_text, classify_weather_alert, conversation_for_notification_id,
    fold_notification_conversations, get_actions_for_notification, normalize_notification_summary,
    normalize_raw_notification, normalized_conversation_title, notification_route,
    weather_alert_color, weather_lifecycle, Notification, NotificationAction,
    NotificationConversation, NotificationRoute, NotificationSummary, RawLatestRef,
    RawNotificationInput, RawNotificationSummary, WeatherAlertClassification, FOUR_HOURS_MS,
};
pub use taxonomy::{
    canonical_alert_color, is_resolved_lifecycle_value, is_upgraded_lifecycle_value,
    normalize_level, normalize_severity, normalize_source, notification_taxonomy,
    weather_color_from_title, weather_display_severity, weather_storage_level, DisplaySeverity,
    NotificationLevel, NotificationSource, NotificationTaxonomy, WeatherAlertColor,
    WeatherLifecycle, WeatherLifecycleTaxonomy, WeatherTaxonomy, NOTIFICATION_TAXONOMY_JSON,
};
pub use usage::{UsageBalance, UsageSummary, UsageWindow, UsageWindows};
