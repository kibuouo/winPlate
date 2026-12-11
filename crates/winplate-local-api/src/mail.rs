use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Local};
use imap::types::Flag;
use mail_parser::{HeaderName, Message, MessageParser, PartKind};
use regex::Regex;
use rustls_connector::RustlsConnector;
use serde::{Deserialize, Serialize};

use crate::config::{clean_mail_header_text, clean_mail_text, Clock, ConfigProvider};
use crate::db::{Database, MailCacheWriteRow};
use crate::error::LocalApiError;
use crate::notifications::{NotificationManager, PublishNotification};

pub const MAIL_QUERY: &str = "IMAP INBOX SINCE 30 days";
pub const MAIL_WINDOW_DAYS: i64 = 30;
pub const MAIL_MAX_RESULTS: usize = 20;
pub const MAIL_CANDIDATE_RESULTS: usize = 50;
pub const MAIL_SEEN_STORE_CHUNK: usize = 80;
pub const QQ_IMAP_HOST: &str = "imap.qq.com";
pub const QQ_IMAP_PORT: u16 = 993;
pub const QQ_IMAP_SECURE: bool = true;
pub const QQ_SMTP_HOST: &str = "smtp.qq.com";
pub const QQ_SMTP_PORT: u16 = 465;
pub const QQ_SMTP_SECURE: bool = true;
const IMAP_TIMEOUT: Duration = Duration::from_secs(12);

static MAIL_UID_RE: OnceLock<Regex> = OnceLock::new();
static ACTION_REQUIRED_RE: OnceLock<Regex> = OnceLock::new();
static CHECK_ACTION_RE: OnceLock<Regex> = OnceLock::new();

fn mail_uid_re() -> &'static Regex {
    MAIL_UID_RE.get_or_init(|| Regex::new(r"^[1-9][0-9]{0,9}$").unwrap())
}

fn action_required_re() -> &'static Regex {
    ACTION_REQUIRED_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(action required|please reply|respond|confirm|approval|deadline|due)\b")
            .unwrap()
    })
}

fn check_action_re() -> &'static Regex {
    CHECK_ACTION_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(invoice|receipt|statement|security alert|verification)\b").unwrap()
    })
}

pub fn validate_mail_uid(uid: &str) -> Result<String, LocalApiError> {
    let trimmed = uid.trim();
    if trimmed.is_empty()
        || !mail_uid_re().is_match(trimmed)
        || trimmed.parse::<u32>().ok().filter(|&n| n > 0).is_none()
    {
        return Err(LocalApiError::BadRequest("邮件 UID 无效".to_string()));
    }
    Ok(trimmed.to_string())
}

#[derive(Clone, PartialEq, Eq)]
pub struct MailConfig {
    pub address: String,
    pub auth_code: String,
    pub protocol: &'static str,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_secure: bool,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_secure: bool,
}

impl std::fmt::Debug for MailConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailConfig")
            .field("address", &self.address)
            .field(
                "auth_code",
                &if self.auth_code.trim().is_empty() {
                    ""
                } else {
                    "<redacted>"
                },
            )
            .field("protocol", &self.protocol)
            .field("imap_host", &self.imap_host)
            .field("imap_port", &self.imap_port)
            .field("imap_secure", &self.imap_secure)
            .field("smtp_host", &self.smtp_host)
            .field("smtp_port", &self.smtp_port)
            .field("smtp_secure", &self.smtp_secure)
            .finish()
    }
}

impl MailConfig {
    pub fn from_config(config: &dyn ConfigProvider) -> Self {
        let s = config.effective_service_settings();
        let imap_port = s
            .qq_mail_imap_port
            .trim()
            .parse::<u16>()
            .unwrap_or(QQ_IMAP_PORT);
        let smtp_port = s
            .qq_mail_smtp_port
            .trim()
            .parse::<u16>()
            .unwrap_or(QQ_SMTP_PORT);
        let imap_host = s.qq_mail_imap_host.trim();
        let smtp_host = s.qq_mail_smtp_host.trim();
        Self {
            address: s.qq_mail_address,
            auth_code: s.qq_mail_auth_code,
            protocol: "IMAP",
            imap_host: if imap_host.is_empty() {
                QQ_IMAP_HOST.to_string()
            } else {
                imap_host.to_string()
            },
            imap_port,
            imap_secure: QQ_IMAP_SECURE,
            smtp_host: if smtp_host.is_empty() {
                QQ_SMTP_HOST.to_string()
            } else {
                smtp_host.to_string()
            },
            smtp_port,
            smtp_secure: QQ_SMTP_SECURE,
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.address.trim().is_empty() && !self.auth_code.trim().is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailEndpointSettings {
    pub host: String,
    pub port: u16,
    pub secure: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailSettingsResponse {
    pub configured: bool,
    pub connected: bool,
    pub address: String,
    pub protocol: String,
    pub query: String,
    pub window_days: i64,
    pub imap: MailEndpointSettings,
    pub smtp: MailEndpointSettings,
    pub updated_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailOutlineItem {
    pub uid: String,
    pub message_id: String,
    pub thread_id: String,
    pub sender: String,
    pub subject: String,
    pub sent_at: i64,
    pub snippet: String,
    pub summary: String,
    pub action: String,
    pub labels: Vec<String>,
    pub unread: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailAttachment {
    pub filename: String,
    pub content_type: String,
    pub size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailMessageDetail {
    #[serde(flatten)]
    pub outline: MailOutlineItem,
    pub from: String,
    pub to: String,
    pub date: String,
    pub text_body: String,
    pub html_body: String,
    pub attachments: Vec<MailAttachment>,
    pub marked_read: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailOutlineResponse {
    pub source: String,
    pub availability: String,
    pub query: String,
    pub window_days: i64,
    pub items: Vec<MailOutlineItem>,
    pub unread_count: Option<usize>,
    pub updated_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailMarkAllReadResponse {
    pub source: String,
    pub availability: String,
    pub query: String,
    pub window_days: i64,
    pub items: Vec<MailOutlineItem>,
    pub unread_count: usize,
    pub marked_count: usize,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailMarkUnreadResponse {
    pub uid: String,
    pub unread: bool,
    pub marked_unread: bool,
}

/// Abstracted IMAP transport for testing without live QQ Mail network calls.
pub trait MailTransport: Send + Sync {
    fn probe_inbox(&self, config: &MailConfig) -> Result<(), LocalApiError>;
    fn fetch_outline(
        &self,
        config: &MailConfig,
        since_imap_date: &str,
    ) -> Result<(Vec<MailOutlineItem>, usize), LocalApiError>;
    fn fetch_message(
        &self,
        config: &MailConfig,
        uid: &str,
        mark_read: bool,
    ) -> Result<(Vec<u8>, Vec<String>, bool), LocalApiError>;
    fn set_seen_flag(
        &self,
        config: &MailConfig,
        uid: &str,
        seen: bool,
    ) -> Result<(), LocalApiError>;
    fn mark_uids_seen(
        &self,
        config: &MailConfig,
        uids: &[String],
        seen: bool,
    ) -> Result<(), LocalApiError> {
        for uid in uids {
            self.set_seen_flag(config, uid, seen)?;
        }
        Ok(())
    }
    fn mark_all_seen(&self, config: &MailConfig) -> Result<usize, LocalApiError>;
}

fn connect_tcp_with_fallback<I>(addrs: I, timeout: Duration) -> Result<TcpStream, LocalApiError>
where
    I: IntoIterator<Item = SocketAddr>,
{
    let mut saw_addr = false;
    let mut last_err = None;
    for addr in addrs {
        saw_addr = true;
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                last_err = Some(err);
            }
        }
    }
    if !saw_addr {
        return Err(LocalApiError::BadRequest(
            "QQ 邮箱 IMAP 连接失败：无法解析主机地址".to_string(),
        ));
    }
    let detail = last_err
        .map(|err| err.to_string())
        .unwrap_or_else(|| "无法连接".to_string());
    Err(LocalApiError::BadRequest(format!(
        "QQ 邮箱 IMAP 连接失败：{detail}"
    )))
}

/// Production QQ Mail IMAP-over-TLS transport using `rustls-connector` + `imap`.
#[derive(Debug, Default)]
pub struct ImapMailTransport;

impl ImapMailTransport {
    fn open_session(
        config: &MailConfig,
    ) -> Result<imap::Session<Box<dyn ReadWriteStream>>, LocalApiError> {
        if !config.is_configured() {
            return Err(LocalApiError::BadRequest(
                "请先配置 QQ 邮箱地址和授权码".to_string(),
            ));
        }

        let addr_str = format!("{}:{}", config.imap_host, config.imap_port);
        let addrs: Vec<SocketAddr> = addr_str
            .to_socket_addrs()
            .map_err(|err| LocalApiError::BadRequest(format!("QQ 邮箱 IMAP 连接失败：{err}")))?
            .collect();
        let tcp = connect_tcp_with_fallback(addrs, IMAP_TIMEOUT)?;
        let _ = tcp.set_read_timeout(Some(IMAP_TIMEOUT));
        let _ = tcp.set_write_timeout(Some(IMAP_TIMEOUT));

        let stream: Box<dyn ReadWriteStream> = if config.imap_secure {
            let connector = RustlsConnector::new_with_platform_verifier().map_err(|err| {
                LocalApiError::BadRequest(format!("QQ 邮箱 IMAP 连接失败：{err}"))
            })?;
            let tls = connector.connect(&config.imap_host, tcp).map_err(|err| {
                LocalApiError::BadRequest(format!("QQ 邮箱 IMAP 连接失败：{err}"))
            })?;
            Box::new(tls)
        } else {
            Box::new(tcp)
        };

        let mut client = imap::Client::new(stream);
        client
            .read_greeting()
            .map_err(|err| LocalApiError::BadRequest(format!("QQ 邮箱 IMAP 连接失败：{err}")))?;
        let session = client
            .login(&config.address, &config.auth_code)
            .map_err(|(err, _)| {
                LocalApiError::BadRequest(format!("QQ 邮箱 IMAP 连接失败：{err}"))
            })?;
        Ok(session)
    }
}

trait ReadWriteStream: Read + Write + Send {}
impl<T: Read + Write + Send> ReadWriteStream for T {}

fn imap_flags_to_strings(flags: &[Flag<'_>]) -> Vec<String> {
    flags
        .iter()
        .map(|flag| match flag {
            Flag::Seen => "\\Seen".to_string(),
            Flag::Answered => "\\Answered".to_string(),
            Flag::Flagged => "\\Flagged".to_string(),
            Flag::Deleted => "\\Deleted".to_string(),
            Flag::Draft => "\\Draft".to_string(),
            Flag::Recent => "\\Recent".to_string(),
            Flag::MayCreate => "\\*".to_string(),
            Flag::Custom(s) => s.to_string(),
            _ => String::new(),
        })
        .filter(|s| !s.is_empty())
        .collect()
}

impl MailTransport for ImapMailTransport {
    fn probe_inbox(&self, config: &MailConfig) -> Result<(), LocalApiError> {
        let mut session = Self::open_session(config)?;
        let res = session
            .examine("INBOX")
            .map(|_| ())
            .map_err(|_| LocalApiError::BadRequest("QQ 邮箱 INBOX 打开失败".to_string()));
        let _ = session.logout();
        res
    }

    fn fetch_outline(
        &self,
        config: &MailConfig,
        since_imap_date: &str,
    ) -> Result<(Vec<MailOutlineItem>, usize), LocalApiError> {
        let mut session = Self::open_session(config)?;
        let outcome = (|| {
            session
                .examine("INBOX")
                .map_err(|_| LocalApiError::BadRequest("QQ 邮箱 INBOX 打开失败".to_string()))?;
            let unseen_set = session
                .uid_search("UNSEEN")
                .map_err(|_| LocalApiError::BadRequest("QQ 邮箱未读邮件查询失败".to_string()))?;
            let unread_count = unseen_set.len();

            let since_set = session
                .uid_search(format!("SINCE {since_imap_date}"))
                .map_err(|_| LocalApiError::BadRequest("QQ 邮箱邮件查询失败".to_string()))?;
            let mut uids: Vec<u32> = since_set.into_iter().collect();
            uids.sort_unstable();
            if uids.len() > MAIL_CANDIDATE_RESULTS {
                uids = uids.split_off(uids.len() - MAIL_CANDIDATE_RESULTS);
            }
            uids.reverse();

            let mut outlines = Vec::new();
            for uid in uids {
                let uid_str = uid.to_string();
                let Ok(fetches) = session.uid_fetch(&uid_str, "(BODY.PEEK[] FLAGS)") else {
                    continue;
                };
                let Some(fetch) = fetches.iter().next() else {
                    continue;
                };
                let Some(raw) = fetch.body() else {
                    continue;
                };
                let flags = imap_flags_to_strings(fetch.flags());
                outlines.push(parse_imap_message(&uid_str, raw, &flags));
                if outlines.len() >= MAIL_MAX_RESULTS {
                    break;
                }
            }
            outlines.sort_by_key(|a| std::cmp::Reverse(a.sent_at));
            Ok((outlines, unread_count))
        })();
        let _ = session.logout();
        outcome
    }

    fn fetch_message(
        &self,
        config: &MailConfig,
        uid: &str,
        mark_read: bool,
    ) -> Result<(Vec<u8>, Vec<String>, bool), LocalApiError> {
        let mut session = Self::open_session(config)?;
        let outcome = (|| {
            if mark_read {
                session.select("INBOX")
            } else {
                session.examine("INBOX")
            }
            .map_err(|_| LocalApiError::BadRequest("QQ 邮箱 INBOX 打开失败".to_string()))?;

            let fetches = session
                .uid_fetch(uid, "(BODY.PEEK[] FLAGS)")
                .map_err(|_| LocalApiError::BadRequest("邮件读取失败".to_string()))?;
            let Some(fetch) = fetches.iter().next() else {
                return Err(LocalApiError::BadRequest(
                    "邮件不存在或已无法读取".to_string(),
                ));
            };
            let Some(raw) = fetch.body() else {
                return Err(LocalApiError::BadRequest(
                    "邮件不存在或已无法读取".to_string(),
                ));
            };
            let flags = imap_flags_to_strings(fetch.flags());
            let unread_before = !flags.iter().any(|f| f.eq_ignore_ascii_case("\\Seen"));
            let mut marked_read = false;
            if mark_read && unread_before {
                session
                    .uid_store(uid, "+FLAGS.SILENT (\\Seen)")
                    .map_err(|_| LocalApiError::BadRequest("邮件已读状态同步失败".to_string()))?;
                marked_read = true;
            }
            Ok((raw.to_vec(), flags, marked_read))
        })();
        let _ = session.logout();
        outcome
    }

    fn set_seen_flag(
        &self,
        config: &MailConfig,
        uid: &str,
        seen: bool,
    ) -> Result<(), LocalApiError> {
        self.mark_uids_seen(config, &[uid.to_string()], seen)
    }

    fn mark_uids_seen(
        &self,
        config: &MailConfig,
        uids: &[String],
        seen: bool,
    ) -> Result<(), LocalApiError> {
        if uids.is_empty() {
            return Ok(());
        }
        let safe_uids: Vec<String> = uids
            .iter()
            .map(|uid| validate_mail_uid(uid))
            .collect::<Result<Vec<_>, _>>()?;
        let mut session = Self::open_session(config)?;
        let outcome = (|| {
            session
                .select("INBOX")
                .map_err(|_| LocalApiError::BadRequest("QQ 邮箱 INBOX 打开失败".to_string()))?;
            let op = if seen {
                "+FLAGS.SILENT (\\Seen)"
            } else {
                "-FLAGS.SILENT (\\Seen)"
            };
            for chunk in safe_uids.chunks(MAIL_SEEN_STORE_CHUNK) {
                let set = chunk.join(",");
                session
                    .uid_store(&set, op)
                    .map_err(|_| LocalApiError::BadRequest("邮件已读状态同步失败".to_string()))?;
            }
            Ok(())
        })();
        let _ = session.logout();
        outcome
    }

    fn mark_all_seen(&self, config: &MailConfig) -> Result<usize, LocalApiError> {
        let mut session = Self::open_session(config)?;
        let outcome = (|| {
            session
                .select("INBOX")
                .map_err(|_| LocalApiError::BadRequest("QQ 邮箱 INBOX 打开失败".to_string()))?;
            let unseen = session
                .uid_search("UNSEEN")
                .map_err(|_| LocalApiError::BadRequest("QQ 邮箱未读邮件查询失败".to_string()))?;
            let mut uids: Vec<u32> = unseen.into_iter().collect();
            uids.sort_unstable();
            let count = uids.len();
            for chunk in uids.chunks(MAIL_SEEN_STORE_CHUNK) {
                let set = chunk
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                session
                    .uid_store(&set, "+FLAGS.SILENT (\\Seen)")
                    .map_err(|_| LocalApiError::BadRequest("邮件已读状态同步失败".to_string()))?;
            }
            Ok(count)
        })();
        let _ = session.logout();
        outcome
    }
}

pub fn classify_mail_action(subject: &str, snippet: &str, labels: &[String]) -> &'static str {
    if labels.iter().any(|l| l == "UNREAD") {
        return "查看";
    }
    let text = format!("{subject} {snippet}").to_lowercase();
    if action_required_re().is_match(&text) {
        return "需处理";
    }
    if check_action_re().is_match(&text) {
        return "检查";
    }
    "归档参考"
}

fn format_address_list(list: Option<mail_parser::AddressList<'_>>) -> Option<String> {
    let list = list?;
    let mut formatted = Vec::new();
    for mailbox in list.mailboxes() {
        let name = mailbox.name().map(str::trim).filter(|s| !s.is_empty());
        let addr = mailbox.address().map(str::trim).filter(|s| !s.is_empty());
        match (name, addr) {
            (Some(n), Some(a)) => formatted.push(format!("{n} <{a}>")),
            (None, Some(a)) => formatted.push(a.to_string()),
            (Some(n), None) => formatted.push(n.to_string()),
            (None, None) => {}
        }
    }
    if formatted.is_empty() {
        None
    } else {
        Some(formatted.join(", "))
    }
}

fn part_is_attachment(part: &mail_parser::MessagePart<'_>) -> bool {
    if part.attachment_name().is_some() {
        return true;
    }
    if let Some(disp) = part.content_disposition() {
        if disp.ctype().eq_ignore_ascii_case("attachment") {
            return true;
        }
    }
    false
}

fn part_text_string(part: &mail_parser::MessagePart<'_>) -> String {
    if let Some(text) = part.text() {
        text.into_owned()
    } else {
        String::from_utf8_lossy(&part.decoded()).into_owned()
    }
}

pub fn extract_message_text(message: &Message<'_>, limit: usize) -> String {
    for part in message.parts() {
        if matches!(part.kind(), PartKind::Multipart | PartKind::Message(_)) {
            continue;
        }
        if part_is_attachment(&part) {
            continue;
        }
        let is_plain = part.is_content_type("text", "plain")
            || (part.content_type().is_none() && matches!(part.kind(), PartKind::Text));
        let is_html = part.is_content_type("text", "html") || matches!(part.kind(), PartKind::Html);
        if is_plain || is_html {
            let text = clean_mail_text(&part_text_string(&part), limit);
            if !text.is_empty() {
                return text;
            }
        }
    }
    String::new()
}

pub fn message_body_parts(message: &Message<'_>) -> (String, String, Vec<MailAttachment>) {
    let mut text_parts = Vec::new();
    let mut html_parts = Vec::new();
    let mut attachments = Vec::new();

    for part in message.parts() {
        if matches!(part.kind(), PartKind::Multipart | PartKind::Message(_)) {
            continue;
        }
        let content_type = part
            .content_type()
            .map(|ct| {
                if let Some(sub) = ct.subtype() {
                    format!("{}/{}", ct.ctype(), sub)
                } else {
                    ct.ctype().to_string()
                }
            })
            .unwrap_or_else(|| "application/octet-stream".to_string());

        if part_is_attachment(&part) {
            let payload_len = part.decoded().len();
            let filename =
                clean_mail_header_text(part.attachment_name().unwrap_or("attachment"), 180);
            attachments.push(MailAttachment {
                filename: if filename.is_empty() {
                    "attachment".to_string()
                } else {
                    filename
                },
                content_type,
                size: payload_len,
            });
            continue;
        }

        let is_plain = part.is_content_type("text", "plain")
            || (part.content_type().is_none() && matches!(part.kind(), PartKind::Text));
        let is_html = part.is_content_type("text", "html") || matches!(part.kind(), PartKind::Html);
        if is_plain {
            let decoded = crate::config::decode_mail_entities(&part_text_string(&part))
                .replace('\u{00a0}', " ");
            let trimmed = decoded.trim().to_string();
            if !trimmed.is_empty() {
                text_parts.push(trimmed);
            }
        } else if is_html {
            let trimmed = part_text_string(&part).trim().to_string();
            if !trimmed.is_empty() {
                html_parts.push(trimmed);
            }
        }
    }

    (
        text_parts.join("\n\n"),
        html_parts.join("\n\n"),
        attachments,
    )
}

pub fn parse_imap_message(uid: &str, raw_message: &[u8], flags: &[String]) -> MailOutlineItem {
    let parsed = MessageParser::default().parse(raw_message);
    let mut labels = vec!["INBOX".to_string()];
    let has_seen = flags.iter().any(|f| f.eq_ignore_ascii_case("\\Seen"));
    if !has_seen {
        labels.push("UNREAD".to_string());
    }

    let Some(message) = parsed else {
        return MailOutlineItem {
            uid: uid.to_string(),
            message_id: uid.to_string(),
            thread_id: uid.to_string(),
            sender: "Unknown sender".to_string(),
            subject: "(无主题)".to_string(),
            sent_at: 0,
            snippet: "暂无可用摘要".to_string(),
            summary: "暂无可用摘要".to_string(),
            action: classify_mail_action("(无主题)", "暂无可用摘要", &labels).to_string(),
            labels,
            unread: !has_seen,
            cached_at: None,
        };
    };

    let raw_subject = message.subject().unwrap_or("(无主题)");
    let subject = {
        let cleaned = clean_mail_text(raw_subject, 160);
        if cleaned.is_empty() {
            "(无主题)".to_string()
        } else {
            cleaned
        }
    };
    let raw_sender =
        format_address_list(message.from()).unwrap_or_else(|| "Unknown sender".to_string());
    let sender = {
        let cleaned = clean_mail_header_text(&raw_sender, 160);
        if cleaned.is_empty() {
            "Unknown sender".to_string()
        } else {
            cleaned
        }
    };
    let summary = {
        let extracted = extract_message_text(&message, 220);
        if extracted.is_empty() {
            "暂无可用摘要".to_string()
        } else {
            extracted
        }
    };
    let sent_at = message
        .date()
        .filter(|dt| dt.is_valid())
        .map(|dt| dt.to_timestamp() * 1000)
        .unwrap_or(0);
    let action = classify_mail_action(&subject, &summary, &labels).to_string();
    let unread = labels.iter().any(|l| l == "UNREAD");

    MailOutlineItem {
        uid: uid.to_string(),
        message_id: uid.to_string(),
        thread_id: uid.to_string(),
        sender,
        subject,
        sent_at,
        snippet: summary.clone(),
        summary,
        action,
        labels,
        unread,
        cached_at: None,
    }
}

pub fn build_mail_message_detail(
    uid: &str,
    raw_message: &[u8],
    flags: &[String],
    marked_read: bool,
) -> MailMessageDetail {
    let mut outline = parse_imap_message(uid, raw_message, flags);
    let parsed = MessageParser::default().parse(raw_message);
    let (to, date, text_body, html_body, attachments) = if let Some(ref msg) = parsed {
        let to_raw = format_address_list(msg.to())
            .or_else(|| {
                msg.headers().get(HeaderName::To).and_then(|h| {
                    h.value().as_text().map(ToOwned::to_owned).or_else(|| {
                        let raw = String::from_utf8_lossy(h.raw_value()).trim().to_string();
                        if raw.is_empty() {
                            None
                        } else {
                            Some(raw)
                        }
                    })
                })
            })
            .unwrap_or_default();
        let date_raw = msg
            .headers()
            .get(HeaderName::Date)
            .and_then(|h| {
                h.value()
                    .as_text()
                    .map(ToOwned::to_owned)
                    .or_else(|| h.value().as_datetime().map(|d| d.to_rfc822()))
                    .or_else(|| {
                        let raw = String::from_utf8_lossy(h.raw_value()).trim().to_string();
                        if raw.is_empty() {
                            None
                        } else {
                            Some(raw)
                        }
                    })
            })
            .or_else(|| msg.date().map(|d| d.to_rfc822()))
            .unwrap_or_default();
        let (tb, hb, att) = message_body_parts(msg);
        (
            clean_mail_header_text(&to_raw, 320),
            clean_mail_header_text(&date_raw, 120),
            tb,
            hb,
            att,
        )
    } else {
        (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            Vec::new(),
        )
    };

    if marked_read {
        outline.labels.retain(|l| l != "UNREAD");
        outline.unread = false;
        outline.action =
            classify_mail_action(&outline.subject, &outline.summary, &outline.labels).to_string();
    }
    let from = outline.sender.clone();

    MailMessageDetail {
        outline,
        from,
        to,
        date,
        text_body,
        html_body,
        attachments,
        marked_read,
    }
}

pub struct MailService {
    db: Database,
    config: Arc<dyn ConfigProvider>,
    clock: Arc<dyn Clock>,
    notifications: NotificationManager,
    transport: Arc<dyn MailTransport>,
}

impl MailService {
    pub fn new(
        db: Database,
        config: Arc<dyn ConfigProvider>,
        clock: Arc<dyn Clock>,
        notifications: NotificationManager,
        transport: Arc<dyn MailTransport>,
    ) -> Self {
        Self {
            db,
            config,
            clock,
            notifications,
            transport,
        }
    }

    pub fn mail_settings(&self) -> MailSettingsResponse {
        let cfg = MailConfig::from_config(self.config.as_ref());
        let configured = cfg.is_configured();
        MailSettingsResponse {
            configured,
            connected: false,
            address: if configured {
                cfg.address
            } else {
                String::new()
            },
            protocol: cfg.protocol.to_string(),
            query: MAIL_QUERY.to_string(),
            window_days: MAIL_WINDOW_DAYS,
            imap: MailEndpointSettings {
                host: cfg.imap_host,
                port: cfg.imap_port,
                secure: cfg.imap_secure,
            },
            smtp: MailEndpointSettings {
                host: cfg.smtp_host,
                port: cfg.smtp_port,
                secure: cfg.smtp_secure,
            },
            updated_at: None,
        }
    }

    pub async fn connect(&self) -> Result<MailSettingsResponse, LocalApiError> {
        let cfg = MailConfig::from_config(self.config.as_ref());
        let transport = Arc::clone(&self.transport);
        tokio::task::spawn_blocking(move || transport.probe_inbox(&cfg))
            .await
            .map_err(|e| LocalApiError::Internal(format!("Mail task panicked: {e}")))??;

        let mut settings = self.mail_settings();
        settings.connected = true;
        Ok(settings)
    }

    pub fn cached_mail_outline(&self) -> Result<Vec<MailOutlineItem>, LocalApiError> {
        let rows = self.db.cached_mail_outline(MAIL_MAX_RESULTS)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let labels: Vec<String> =
                    serde_json::from_str(&row.labels_json).unwrap_or_default();
                let unread = labels.iter().any(|l| l == "UNREAD");
                MailOutlineItem {
                    uid: row.message_id.clone(),
                    message_id: row.message_id,
                    thread_id: row.thread_id,
                    sender: row.sender,
                    subject: row.subject,
                    sent_at: row.sent_at,
                    snippet: row.snippet,
                    summary: row.summary,
                    action: row.action,
                    labels,
                    unread,
                    cached_at: Some(row.updated_at),
                }
            })
            .collect())
    }

    pub fn persist_mail_outline(&self, items: &[MailOutlineItem]) -> Result<(), LocalApiError> {
        let rows: Vec<MailCacheWriteRow> = items
            .iter()
            .filter(|i| !i.message_id.is_empty())
            .map(|i| MailCacheWriteRow {
                message_id: i.message_id.clone(),
                thread_id: i.thread_id.clone(),
                sender: i.sender.clone(),
                subject: i.subject.clone(),
                sent_at: i.sent_at,
                snippet: i.snippet.clone(),
                summary: i.summary.clone(),
                action: i.action.clone(),
                labels: i.labels.clone(),
            })
            .collect();
        self.db.replace_mail_outline(&rows, self.clock.now_ms())
    }

    pub fn sync_mail_notifications(&self, items: &[MailOutlineItem]) -> Result<(), LocalApiError> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.db.connect()?;
        let tx = conn.transaction()?;
        for item in items {
            if item.message_id.is_empty() {
                continue;
            }
            let notification_id = format!("mail:{}", item.message_id);
            if !item.unread {
                tx.execute(
                    "DELETE FROM notifications WHERE id = ?1",
                    rusqlite::params![&notification_id],
                )?;
                continue;
            }
            let title = clean_mail_text(&format!("新邮件：{}", item.subject), 180);
            let message_raw = if item.sender.is_empty() {
                item.summary.as_str()
            } else {
                item.sender.as_str()
            };
            let message = clean_mail_text(message_raw, 360);
            let external_url = if item.thread_id.is_empty() {
                None
            } else {
                Some("https://mail.qq.com/")
            };
            self.notifications.publish_with_connection(
                &tx,
                PublishNotification {
                    id: &notification_id,
                    source: "mail",
                    title: &title,
                    message: &message,
                    level: "info",
                    created_at: if item.sent_at > 0 {
                        Some(item.sent_at)
                    } else {
                        None
                    },
                    external_url,
                    metadata: None,
                    unread: Some(true),
                },
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub async fn outline(&self, force: bool) -> Result<MailOutlineResponse, LocalApiError> {
        let cfg = MailConfig::from_config(self.config.as_ref());
        if !cfg.is_configured() {
            let this = self.clone_parts();
            let cached = tokio::task::spawn_blocking(move || this.cached_mail_outline())
                .await
                .map_err(|e| LocalApiError::Internal(format!("Mail cache task panicked: {e}")))??;
            return Ok(MailOutlineResponse {
                source: "unconfigured".to_string(),
                availability: "unconfigured".to_string(),
                query: MAIL_QUERY.to_string(),
                window_days: MAIL_WINDOW_DAYS,
                items: cached,
                unread_count: Some(0),
                updated_at: None,
                error: Some("请先配置 QQ 邮箱地址和授权码".to_string()),
            });
        }

        if !force {
            let this = self.clone_parts();
            let cached = tokio::task::spawn_blocking(move || this.cached_mail_outline())
                .await
                .map_err(|e| LocalApiError::Internal(format!("Mail cache task panicked: {e}")))??;
            if !cached.is_empty() {
                let updated_at = cached.iter().filter_map(|i| i.cached_at).max();
                return Ok(MailOutlineResponse {
                    source: "qq-mail".to_string(),
                    availability: "live".to_string(),
                    query: MAIL_QUERY.to_string(),
                    window_days: MAIL_WINDOW_DAYS,
                    items: cached,
                    unread_count: None,
                    updated_at,
                    error: None,
                });
            }
        }

        let since_secs = (self.clock.now_ms() / 1000) - MAIL_WINDOW_DAYS * 86_400;
        let since_date = DateTime::from_timestamp(since_secs, 0)
            .map(|dt| dt.with_timezone(&Local).format("%d-%b-%Y").to_string())
            .unwrap_or_else(|| {
                (Local::now() - ChronoDuration::days(MAIL_WINDOW_DAYS))
                    .format("%d-%b-%Y")
                    .to_string()
            });

        let transport = Arc::clone(&self.transport);
        let fetched =
            tokio::task::spawn_blocking(move || transport.fetch_outline(&cfg, &since_date))
                .await
                .map_err(|e| LocalApiError::Internal(format!("Mail fetch task panicked: {e}")))?;

        match fetched {
            Ok((items, unread_count)) => {
                let this = self.clone_parts();
                let items_for_db = items.clone();
                tokio::task::spawn_blocking(move || {
                    this.persist_mail_outline(&items_for_db)?;
                    this.sync_mail_notifications(&items_for_db)
                })
                .await
                .map_err(|e| {
                    LocalApiError::Internal(format!("Mail persist task panicked: {e}"))
                })??;
                Ok(MailOutlineResponse {
                    source: "qq-mail".to_string(),
                    availability: "live".to_string(),
                    query: MAIL_QUERY.to_string(),
                    window_days: MAIL_WINDOW_DAYS,
                    items,
                    unread_count: Some(unread_count),
                    updated_at: Some(self.clock.now_ms()),
                    error: None,
                })
            }
            Err(err) => {
                let this = self.clone_parts();
                let cached = tokio::task::spawn_blocking(move || this.cached_mail_outline())
                    .await
                    .map_err(|e| {
                        LocalApiError::Internal(format!("Mail cache task panicked: {e}"))
                    })??;
                let updated_at = cached.iter().filter_map(|i| i.cached_at).max();
                let is_cached = !cached.is_empty();
                Ok(MailOutlineResponse {
                    source: if is_cached {
                        "qq-mail-cache"
                    } else {
                        "unavailable"
                    }
                    .to_string(),
                    availability: if is_cached { "cached" } else { "unavailable" }.to_string(),
                    query: MAIL_QUERY.to_string(),
                    window_days: MAIL_WINDOW_DAYS,
                    items: cached,
                    unread_count: None,
                    updated_at,
                    error: Some(err.to_string()),
                })
            }
        }
    }

    fn clone_parts(&self) -> Self {
        Self {
            db: self.db.clone(),
            config: Arc::clone(&self.config),
            clock: Arc::clone(&self.clock),
            notifications: self.notifications.clone(),
            transport: Arc::clone(&self.transport),
        }
    }

    pub async fn read_message(
        &self,
        uid: &str,
        mark_read: bool,
    ) -> Result<MailMessageDetail, LocalApiError> {
        let safe_uid = validate_mail_uid(uid)?;
        let cfg = MailConfig::from_config(self.config.as_ref());
        if !cfg.is_configured() {
            return Err(LocalApiError::BadRequest(
                "请先配置 QQ 邮箱地址和授权码".to_string(),
            ));
        }
        let transport = Arc::clone(&self.transport);
        let uid_clone = safe_uid.clone();
        let (raw, flags, marked_read) = tokio::task::spawn_blocking(move || {
            transport.fetch_message(&cfg, &uid_clone, mark_read)
        })
        .await
        .map_err(|e| LocalApiError::Internal(format!("Mail task panicked: {e}")))??;

        let detail = build_mail_message_detail(&safe_uid, &raw, &flags, marked_read);
        if marked_read {
            let db = self.db.clone();
            let notifications = self.notifications.clone();
            let now_ms = self.clock.now_ms();
            let uid_db = safe_uid.clone();
            tokio::task::spawn_blocking(move || {
                db.update_cached_mail_read_state(&uid_db, false, now_ms)?;
                notifications.set_unread(&format!("mail:{uid_db}"), false)
            })
            .await
            .map_err(|e| LocalApiError::Internal(format!("Mail cache task panicked: {e}")))??;
        }
        Ok(detail)
    }

    pub async fn mark_mail_notification_read(&self, uid: &str) -> Result<(), LocalApiError> {
        self.mark_mail_notifications_read(&[uid.to_string()]).await
    }

    pub async fn mark_mail_notifications_read(&self, uids: &[String]) -> Result<(), LocalApiError> {
        let mut seen_set = HashSet::with_capacity(uids.len());
        let mut safe_uids = Vec::with_capacity(uids.len());
        for raw_uid in uids {
            let valid = validate_mail_uid(raw_uid)?;
            if seen_set.insert(valid.clone()) {
                safe_uids.push(valid);
            }
        }
        if safe_uids.is_empty() {
            return Ok(());
        }
        let cfg = MailConfig::from_config(self.config.as_ref());
        if !cfg.is_configured() {
            return Err(LocalApiError::BadRequest(
                "请先配置 QQ 邮箱地址和授权码".to_string(),
            ));
        }
        let transport = Arc::clone(&self.transport);
        let uids_imap = safe_uids.clone();
        tokio::task::spawn_blocking(move || transport.mark_uids_seen(&cfg, &uids_imap, true))
            .await
            .map_err(|e| LocalApiError::Internal(format!("Mail task panicked: {e}")))??;

        let db = self.db.clone();
        let notifications = self.notifications.clone();
        let now_ms = self.clock.now_ms();
        tokio::task::spawn_blocking(move || {
            for uid in &safe_uids {
                db.update_cached_mail_read_state(uid, false, now_ms)?;
            }
            let notif_ids: Vec<String> = safe_uids.iter().map(|u| format!("mail:{u}")).collect();
            for notif_id in &notif_ids {
                notifications.set_unread(notif_id, false)?;
            }
            Ok::<_, LocalApiError>(())
        })
        .await
        .map_err(|e| LocalApiError::Internal(format!("Mail cache task panicked: {e}")))??;
        Ok(())
    }

    pub async fn mark_unread(&self, uid: &str) -> Result<MailMarkUnreadResponse, LocalApiError> {
        let safe_uid = validate_mail_uid(uid)?;
        let cfg = MailConfig::from_config(self.config.as_ref());
        if !cfg.is_configured() {
            return Err(LocalApiError::BadRequest(
                "请先配置 QQ 邮箱地址和授权码".to_string(),
            ));
        }
        let transport = Arc::clone(&self.transport);
        let uid_clone = safe_uid.clone();
        tokio::task::spawn_blocking(move || transport.set_seen_flag(&cfg, &uid_clone, false))
            .await
            .map_err(|e| LocalApiError::Internal(format!("Mail task panicked: {e}")))??;

        let this = self.clone_parts();
        let uid_db = safe_uid.clone();
        tokio::task::spawn_blocking(move || {
            this.db
                .update_cached_mail_read_state(&uid_db, true, this.clock.now_ms())?;
            let cached = this.cached_mail_outline()?;
            if let Some(mut item) = cached
                .into_iter()
                .find(|c| c.uid == uid_db || c.message_id == uid_db)
            {
                item.unread = true;
                this.sync_mail_notifications(&[item])?;
            } else {
                this.notifications
                    .set_unread(&format!("mail:{uid_db}"), true)?;
            }
            Ok::<_, LocalApiError>(())
        })
        .await
        .map_err(|e| LocalApiError::Internal(format!("Mail cache task panicked: {e}")))??;

        Ok(MailMarkUnreadResponse {
            uid: safe_uid,
            unread: true,
            marked_unread: true,
        })
    }

    pub async fn mark_all_read(&self) -> Result<MailMarkAllReadResponse, LocalApiError> {
        let cfg = MailConfig::from_config(self.config.as_ref());
        if !cfg.is_configured() {
            return Err(LocalApiError::BadRequest(
                "请先配置 QQ 邮箱地址和授权码".to_string(),
            ));
        }
        let transport = Arc::clone(&self.transport);
        let marked_count = tokio::task::spawn_blocking(move || transport.mark_all_seen(&cfg))
            .await
            .map_err(|e| LocalApiError::Internal(format!("Mail task panicked: {e}")))??;

        let this = self.clone_parts();
        let items = tokio::task::spawn_blocking(move || {
            let existing = this.cached_mail_outline()?;
            if !existing.is_empty() {
                let updated: Vec<MailOutlineItem> = existing
                    .into_iter()
                    .map(|mut item| {
                        item.labels.retain(|l| l != "UNREAD");
                        item.action = "归档参考".to_string();
                        item.unread = false;
                        item
                    })
                    .collect();
                this.persist_mail_outline(&updated)?;
            }

            let mail_ids = this.notifications.unread_ids(Some("mail"))?;
            if !mail_ids.is_empty() {
                this.notifications.mark_many_read(&mail_ids, None)?;
            }
            this.cached_mail_outline()
        })
        .await
        .map_err(|e| LocalApiError::Internal(format!("Mail cache task panicked: {e}")))??;

        Ok(MailMarkAllReadResponse {
            source: "qq-mail".to_string(),
            availability: "live".to_string(),
            query: MAIL_QUERY.to_string(),
            window_days: MAIL_WINDOW_DAYS,
            items,
            unread_count: 0,
            marked_count,
            updated_at: self.clock.now_ms(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MemoryConfigProvider;
    use std::sync::Mutex;
    use tempfile::TempDir;
    use winplate_settings::ServiceSettings;

    struct FixedClock(i64);
    impl Clock for FixedClock {
        fn now_ms(&self) -> i64 {
            self.0
        }
    }

    type MockOutlineResult = Result<(Vec<MailOutlineItem>, usize), String>;
    type MockMessageResult = Result<(Vec<u8>, Vec<String>, bool), String>;

    #[derive(Default)]
    struct MockMailTransport {
        probe_result: Mutex<Option<Result<(), String>>>,
        outline_result: Mutex<Option<MockOutlineResult>>,
        message_result: Mutex<Option<MockMessageResult>>,
        mark_all_result: Mutex<Option<Result<usize, String>>>,
        seen_calls: Mutex<Vec<(String, bool)>>,
        seen_batches: Mutex<Vec<(Vec<String>, bool)>>,
        probe_called: Mutex<usize>,
        outline_called: Mutex<usize>,
    }

    impl MailTransport for MockMailTransport {
        fn probe_inbox(&self, _config: &MailConfig) -> Result<(), LocalApiError> {
            *self.probe_called.lock().unwrap() += 1;
            match self.probe_result.lock().unwrap().take() {
                Some(Err(msg)) => Err(LocalApiError::BadRequest(msg)),
                _ => Ok(()),
            }
        }

        fn fetch_outline(
            &self,
            _config: &MailConfig,
            _since_imap_date: &str,
        ) -> Result<(Vec<MailOutlineItem>, usize), LocalApiError> {
            *self.outline_called.lock().unwrap() += 1;
            match self.outline_result.lock().unwrap().take() {
                Some(Ok(res)) => Ok(res),
                Some(Err(msg)) => Err(LocalApiError::BadRequest(msg)),
                None => Ok((Vec::new(), 0)),
            }
        }

        fn fetch_message(
            &self,
            _config: &MailConfig,
            _uid: &str,
            _mark_read: bool,
        ) -> Result<(Vec<u8>, Vec<String>, bool), LocalApiError> {
            match self.message_result.lock().unwrap().take() {
                Some(Ok(res)) => Ok(res),
                Some(Err(msg)) => Err(LocalApiError::BadRequest(msg)),
                None => Err(LocalApiError::BadRequest("missing".into())),
            }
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
            match self.mark_all_result.lock().unwrap().take() {
                Some(Ok(count)) => Ok(count),
                Some(Err(msg)) => Err(LocalApiError::BadRequest(msg)),
                None => Ok(0),
            }
        }
    }

    fn setup_mail_service(
        configured: bool,
    ) -> (
        TempDir,
        MailService,
        Arc<MockMailTransport>,
        NotificationManager,
    ) {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("mail.db"));
        db.initialize("").unwrap();
        let clock = Arc::new(FixedClock(1_780_000_000_000));
        let notifications = NotificationManager::new(db.clone(), clock.clone());
        let mut settings = ServiceSettings::default();
        if configured {
            settings.qq_mail_address = "user@qq.com".to_string();
            settings.qq_mail_auth_code = "auth-code".to_string();
        }
        let config = Arc::new(MemoryConfigProvider::new(settings));
        let transport = Arc::new(MockMailTransport::default());
        let service = MailService::new(db, config, clock, notifications.clone(), transport.clone());
        (dir, service, transport, notifications)
    }

    #[test]
    fn parse_imap_message_handles_rfc2047_and_double_html_entities() {
        let raw = concat!(
            "Subject: =?UTF-8?B?TGF1bmNoIOa1i+ivlQ==?=\r\n",
            "From: Kiko <kiko@qq.com>\r\n",
            "Date: Thu, 18 Jun 2026 10:20:30 +0800\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<p>亲爱的用户：&amp;nbsp;请确认 launch checklist。</p>\r\n"
        );
        let item = parse_imap_message("m1", raw.as_bytes(), &[]);
        assert_eq!(item.uid, "m1");
        assert_eq!(item.sender, "Kiko <kiko@qq.com>");
        assert_eq!(item.subject, "Launch 测试");
        assert_eq!(item.summary, "亲爱的用户： 请确认 launch checklist。");
        assert_eq!(item.action, "查看");
        assert!(item.unread);
        assert!(item.labels.contains(&"UNREAD".to_string()));
        assert!(item.sent_at > 0);
    }

    #[test]
    fn message_body_parts_prefers_text_and_lists_attachments() {
        let raw = concat!(
            "Subject: Launch\r\n",
            "From: Kiko <kiko@qq.com>\r\n",
            "Content-Type: multipart/mixed; boundary=\"mix\"\r\n",
            "\r\n",
            "--mix\r\n",
            "Content-Type: multipart/alternative; boundary=\"alt\"\r\n",
            "\r\n",
            "--alt\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "\r\n",
            "亲爱的用户：&amp;nbsp;Plain body\r\n",
            "--alt\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<p>HTML body</p><script>alert(1)</script>\r\n",
            "--alt--\r\n",
            "--mix\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "Content-Disposition: attachment; filename=\"note.txt\"\r\n",
            "\r\n",
            "hello\r\n",
            "--mix--\r\n"
        );
        let msg = MessageParser::default().parse(raw.as_bytes()).unwrap();
        let (text_body, html_body, attachments) = message_body_parts(&msg);
        assert_eq!(text_body, "亲爱的用户： Plain body");
        assert!(html_body.contains("<p>HTML body</p>"));
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].filename, "note.txt");
        assert_eq!(attachments[0].size, 5);
    }

    #[tokio::test]
    async fn outline_caches_falls_back_on_error_and_syncs_unread_notifications() {
        let (_dir, service, transport, notifications) = setup_mail_service(true);

        *transport.outline_result.lock().unwrap() = Some(Ok((
            vec![MailOutlineItem {
                uid: "m1".into(),
                message_id: "m1".into(),
                thread_id: "t1".into(),
                sender: "a@example.com".into(),
                subject: "Launch".into(),
                sent_at: 1_780_000_000_000,
                snippet: "hello".into(),
                summary: "hello".into(),
                action: "查看".into(),
                labels: vec!["INBOX".into(), "UNREAD".into()],
                unread: true,
                cached_at: None,
            }],
            1,
        )));

        let live = service.outline(true).await.unwrap();
        assert_eq!(live.availability, "live");
        assert_eq!(live.unread_count, Some(1));
        let summary = notifications.summary(50).unwrap();
        assert_eq!(summary.latest.as_ref().unwrap().id, "mail:m1");
        assert_eq!(summary.latest.as_ref().unwrap().title, "新邮件：Launch");

        // Non-forced outline uses cached DB without calling IMAP transport again.
        let cached_live = service.outline(false).await.unwrap();
        assert_eq!(cached_live.availability, "live");
        assert_eq!(*transport.outline_called.lock().unwrap(), 1);

        // Forced outline failure falls back to cached payload.
        *transport.outline_result.lock().unwrap() = Some(Err("offline".into()));
        let fallback = service.outline(true).await.unwrap();
        assert_eq!(fallback.availability, "cached");
        assert_eq!(fallback.source, "qq-mail-cache");
        assert_eq!(fallback.error.as_deref(), Some("offline"));
    }

    #[tokio::test]
    async fn mark_unread_and_mark_all_read_update_cache_and_notifications() {
        let (_dir, service, transport, notifications) = setup_mail_service(true);
        service
            .persist_mail_outline(&[MailOutlineItem {
                uid: "11".into(),
                message_id: "11".into(),
                thread_id: "t1".into(),
                sender: "a@example.com".into(),
                subject: "One".into(),
                sent_at: 1_780_000_000_000,
                snippet: "hello".into(),
                summary: "hello".into(),
                action: "归档参考".into(),
                labels: vec!["INBOX".into()],
                unread: false,
                cached_at: None,
            }])
            .unwrap();

        let unread_res = service.mark_unread("11").await.unwrap();
        assert!(unread_res.unread);
        assert!(unread_res.marked_unread);
        assert_eq!(notifications.summary(50).unwrap().unread_count, 1);

        *transport.mark_all_result.lock().unwrap() = Some(Ok(3));
        let all_res = service.mark_all_read().await.unwrap();
        assert_eq!(all_res.marked_count, 3);
        assert_eq!(all_res.unread_count, 0);
        assert_eq!(notifications.summary(50).unwrap().unread_count, 0);
        assert!(!service.cached_mail_outline().unwrap()[0].unread);
    }

    #[tokio::test]
    async fn connect_and_read_message_surface_errors_and_preserve_readonly() {
        let (_dir, service, transport, _) = setup_mail_service(true);
        *transport.probe_result.lock().unwrap() = Some(Err("QQ 邮箱 INBOX 打开失败".into()));
        let err = service.connect().await.unwrap_err();
        assert!(err.to_string().contains("INBOX 打开失败"));

        let raw = b"Subject: Launch\r\nFrom: Kiko <kiko@qq.com>\r\nTo: team@example.com\r\nDate: Thu, 18 Jun 2026 10:20:30 +0800\r\n\r\nPlain body\r\n";
        *transport.message_result.lock().unwrap() = Some(Ok((raw.to_vec(), vec![], false)));
        let detail = service.read_message("101", false).await.unwrap();
        assert!(detail.outline.unread);
        assert!(!detail.marked_read);
        assert_eq!(detail.text_body, "Plain body");
    }

    #[test]
    fn validate_mail_uid_enforces_rfc3501_nz_number() {
        for valid in ["1", "11", "101", "4294967295", " 42 "] {
            assert!(
                validate_mail_uid(valid).is_ok(),
                "expected valid uid for {valid:?}"
            );
        }
        for invalid in [
            "",
            "   ",
            "0",
            "01",
            "1:99",
            "1:9999999",
            "1,2",
            "*",
            "m1",
            "4294967296",
            "-1",
            "1a",
        ] {
            assert!(
                validate_mail_uid(invalid).is_err(),
                "expected rejected uid for {invalid:?}"
            );
        }
    }

    #[test]
    fn mail_config_redacts_auth_code_in_debug_and_trims_hosts() {
        let settings = ServiceSettings {
            qq_mail_address: "user@qq.com".to_string(),
            qq_mail_auth_code: "super-secret-auth-code".to_string(),
            qq_mail_imap_host: "  imap.qq.com  ".to_string(),
            qq_mail_smtp_host: "  smtp.qq.com  ".to_string(),
            ..Default::default()
        };
        let config = MemoryConfigProvider::new(settings);
        let mail_cfg = MailConfig::from_config(&config);
        assert_eq!(mail_cfg.imap_host, "imap.qq.com");
        assert_eq!(mail_cfg.smtp_host, "smtp.qq.com");
        let debug_str = format!("{mail_cfg:?}");
        assert!(!debug_str.contains("super-secret-auth-code"));
        assert!(debug_str.contains("<redacted>"));
    }

    #[test]
    fn connect_tcp_with_fallback_tries_subsequent_resolved_addrs() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live_addr = listener.local_addr().unwrap();
        // Find a closed loopback port by binding and immediately dropping an ephemeral socket.
        let closed_addr = {
            let tmp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            tmp.local_addr().unwrap()
        };
        let stream =
            connect_tcp_with_fallback([closed_addr, live_addr], Duration::from_millis(500))
                .unwrap();
        assert_eq!(stream.peer_addr().unwrap(), live_addr);
    }

    #[tokio::test]
    async fn mark_mail_notifications_read_batches_uids_in_single_session() {
        let (_dir, service, transport, notifications) = setup_mail_service(true);
        for uid in ["101", "102", "103"] {
            notifications
                .publish(PublishNotification {
                    id: &format!("mail:{uid}"),
                    source: "mail",
                    title: "Mail",
                    unread: Some(true),
                    ..Default::default()
                })
                .unwrap();
        }
        service
            .mark_mail_notifications_read(&["101".into(), "102".into(), "103".into()])
            .await
            .unwrap();
        let batches = transport.seen_batches.lock().unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(
            batches[0],
            (
                vec!["101".to_string(), "102".to_string(), "103".to_string()],
                true
            )
        );
        assert_eq!(notifications.summary(50).unwrap().unread_count, 0);
    }
}
