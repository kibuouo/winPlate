"""Domain transformations independent of API routing and persistence."""
from __future__ import annotations

import re
import email.utils
from datetime import timezone
from email import message_from_bytes, policy
from email.header import decode_header, make_header
from email.message import Message
from html import unescape


def decode_mail_entities(value: str) -> str:
    text = str(value or "")
    # QQ mail content can encode entities twice (for example, &amp;nbsp;).
    # Decode twice so that summaries never expose markup such as "&nbsp;".
    for _ in range(2):
        decoded = unescape(text)
        if decoded == text:
            break
        text = decoded
    return text


def clean_mail_text(value: str, limit: int = 220) -> str:
    text = re.sub(r"<[^>]+>", " ", decode_mail_entities(value))
    text = re.sub(r"\s+", " ", text).strip()
    return text[:limit].rstrip()


def clean_mail_header_text(value: str, limit: int = 220) -> str:
    text = unescape(re.sub(r"\s+", " ", value or "")).strip()
    return text[:limit].rstrip()


def classify_mail_action(subject: str, snippet: str, label_ids: list[str]) -> str:
    text = f"{subject} {snippet}".lower()
    if "UNREAD" in label_ids:
        return "查看"
    if re.search(r"\b(action required|please reply|respond|confirm|approval|deadline|due)\b", text):
        return "需处理"
    if re.search(r"\b(invoice|receipt|statement|security alert|verification)\b", text):
        return "检查"
    return "归档参考"


def decode_mail_header(value: str | None, default: str = "") -> str:
    if not value:
        return default
    try:
        return str(make_header(decode_header(str(value))))
    except (UnicodeDecodeError, ValueError, LookupError):
        return value


def extract_message_text(message: Message, limit: int = 220) -> str:
    if message.is_multipart():
        for part in message.walk():
            content_type = part.get_content_type()
            disposition = str(part.get("Content-Disposition") or "").lower()
            if content_type in {"text/plain", "text/html"} and "attachment" not in disposition:
                text = extract_message_text(part, limit)
                if text:
                    return text
        return ""
    try:
        payload = message.get_content()
    except (KeyError, LookupError, UnicodeDecodeError):
        payload_bytes = message.get_payload(decode=True) or b""
        charset = message.get_content_charset() or "utf-8"
        payload = payload_bytes.decode(charset, "replace")
    return clean_mail_text(str(payload), limit=limit)


def message_body_parts(message: Message) -> tuple[str, str, list[dict]]:
    text_parts = []
    html_parts = []
    attachments = []
    parts = message.walk() if message.is_multipart() else [message]
    for part in parts:
        if part.is_multipart():
            continue
        content_type = part.get_content_type()
        disposition = str(part.get("Content-Disposition") or "").lower()
        filename = decode_mail_header(part.get_filename() or "")
        if filename or "attachment" in disposition:
            payload = part.get_payload(decode=True) or b""
            attachments.append({
                "filename": clean_mail_header_text(filename or "attachment", limit=180),
                "contentType": content_type,
                "size": len(payload),
            })
            continue
        if content_type not in {"text/plain", "text/html"}:
            continue
        try:
            payload = part.get_content()
        except (KeyError, LookupError, UnicodeDecodeError):
            payload_bytes = part.get_payload(decode=True) or b""
            charset = part.get_content_charset() or "utf-8"
            payload = payload_bytes.decode(charset, "replace")
        if content_type == "text/plain":
            text_parts.append(decode_mail_entities(payload).replace("\xa0", " ").strip())
        else:
            html_parts.append(str(payload).strip())
    return "\n\n".join(part for part in text_parts if part), "\n\n".join(part for part in html_parts if part), attachments


def parse_imap_message(uid: str, raw_message: bytes, flags: list[str] | None = None) -> dict:
    message = message_from_bytes(raw_message, policy=policy.default)
    label_ids = ["INBOX"]
    normalized_flags = {flag.upper() for flag in (flags or [])}
    if "\\SEEN" not in normalized_flags:
        label_ids.append("UNREAD")
    subject = clean_mail_text(decode_mail_header(message.get("Subject"), "(无主题)"), limit=160) or "(无主题)"
    from_value = message.get("From")
    if hasattr(from_value, "addresses") and from_value.addresses:
        first_address = from_value.addresses[0]
        display_name = first_address.display_name
        address = first_address.addr_spec
        from_header = f"{display_name} <{address}>".strip() if display_name else address
    else:
        from_header = str(from_value or "Unknown sender")
        display_name, address = email.utils.parseaddr(from_header)
    sender = clean_mail_header_text(f"{display_name} <{address}>".strip() if display_name else address or from_header, limit=160) or "Unknown sender"
    summary = extract_message_text(message, limit=220) or "暂无可用摘要"
    sent_at = 0
    try:
        sent_datetime = email.utils.parsedate_to_datetime(message.get("Date"))
        if sent_datetime:
            if sent_datetime.tzinfo is None:
                sent_datetime = sent_datetime.replace(tzinfo=timezone.utc)
            sent_at = int(sent_datetime.timestamp() * 1000)
    except (TypeError, ValueError, OverflowError):
        sent_at = 0
    return {
        "uid": uid,
        "messageId": uid,
        "threadId": uid,
        "sender": sender,
        "subject": subject,
        "sentAt": sent_at,
        "snippet": summary,
        "summary": summary,
        "action": classify_mail_action(subject, summary, label_ids),
        "labels": label_ids,
        "unread": "UNREAD" in label_ids,
    }
