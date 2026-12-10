/// Canonical 34 smart notification icon keys shared across Windows and macOS.
pub const ICON_KEYS: [&str; 34] = [
    "bell",
    "alert-triangle",
    "cloud-rain-alert",
    "cloud-lightning",
    "wind",
    "thermometer-sun",
    "thermometer-snowflake",
    "mail",
    "mail-unread",
    "mail-warning",
    "paperclip",
    "check-circle",
    "x-circle",
    "loader",
    "terminal",
    "codex",
    "chatgpt",
    "message-bot",
    "code",
    "bug",
    "monitor",
    "cpu",
    "memory-stick",
    "wifi",
    "download",
    "upload",
    "wallet",
    "plug",
    "github",
    "git-pull-request",
    "git-commit",
    "star",
    "tag",
    "sparkles",
];

pub fn is_smart_notification_icon_key(value: &str) -> bool {
    ICON_KEYS.contains(&value)
}

pub fn normalize_smart_notification_icon_key<'a>(
    value: Option<&'a str>,
    fallback: &'a str,
) -> &'a str {
    match value {
        Some(key) if is_smart_notification_icon_key(key) => key,
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_canonical_smart_notification_icon_keys() {
        assert_eq!(ICON_KEYS.len(), 34);
        assert!(is_smart_notification_icon_key("bell"));
        assert!(is_smart_notification_icon_key("cloud-rain-alert"));
        assert!(!is_smart_notification_icon_key("unknown-icon"));
        assert_eq!(
            normalize_smart_notification_icon_key(Some("github"), "bell"),
            "github"
        );
        assert_eq!(
            normalize_smart_notification_icon_key(Some("invalid"), "bell"),
            "bell"
        );
        assert_eq!(normalize_smart_notification_icon_key(None, "bell"), "bell");
    }
}
