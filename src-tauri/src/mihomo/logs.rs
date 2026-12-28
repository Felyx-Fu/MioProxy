use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
};

use super::{is_running, secret, CONTROLLER};

const EVENT: &str = "mihomo-log-entry";
const RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

pub struct LogStreamState {
    task: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
    buffer: Mutex<LogBuffer>,
}

impl Default for LogStreamState {
    fn default() -> Self {
        Self {
            task: Mutex::new(None),
            buffer: Mutex::new(LogBuffer::default()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    /// Monotonic sequence assigned when the entry enters the history
    /// buffer. The frontend deduplicates history/live overlap by `seq`,
    /// so an entry emitted before the logs listener mounted (early
    /// startup) shows up exactly once after the history pull. `0` only
    /// on the not-yet-recorded drafts built by the producers below.
    pub seq: u64,
    pub timestamp: u64,
    pub level: String,
    pub message: String,
}

const MAX_ENTRIES: usize = 3000;
const MAX_CONTROLLER_RESPONSE_CHARS: usize = 2048;
const REDACTED_VALUE: &str = "***";

/// Bounded ring of recent entries plus the next sequence number. Keeping
/// both behind one lock makes sequence order identical to insertion
/// order, which is what the frontend merge relies on.
#[derive(Default)]
struct LogBuffer {
    entries: VecDeque<LogEntry>,
    next_seq: u64,
}

impl LogBuffer {
    /// Assigns the next sequence, stores the entry (evicting the oldest
    /// beyond the cap) and returns the stored copy for live emission, so
    /// the emitted payload and the history snapshot always agree on `seq`.
    fn push(&mut self, mut entry: LogEntry) -> LogEntry {
        self.next_seq += 1;
        entry.seq = self.next_seq;
        self.entries.push_back(entry.clone());
        while self.entries.len() > MAX_ENTRIES {
            self.entries.pop_front();
        }
        entry
    }

    fn snapshot(&self) -> Vec<LogEntry> {
        self.entries.iter().cloned().collect()
    }
}

pub(crate) fn recent_entries(app: &AppHandle) -> Vec<LogEntry> {
    app.try_state::<LogStreamState>()
        .and_then(|state| state.buffer.lock().ok().map(|buffer| buffer.snapshot()))
        .unwrap_or_default()
}

/// History pull for the logs page: everything recorded since process
/// start (up to the ring cap), including entries emitted before the
/// frontend listener mounted. The frontend subscribes first and buffers
/// live events while this runs, then merges by `seq`, so nothing is
/// lost or duplicated in the gap.
#[tauri::command]
pub fn log_history(app: AppHandle) -> Result<Vec<LogEntry>, crate::error::AppError> {
    let state = app
        .try_state::<LogStreamState>()
        .ok_or_else(|| crate::error::AppError::internal("日志历史状态未初始化"))?;
    let buffer = state
        .buffer
        .lock()
        .map_err(|_| crate::error::AppError::internal("日志历史缓冲锁异常"))?;
    Ok(buffer.snapshot())
}

/// Records `entry` in the history buffer and returns the stored copy
/// (with its sequence) for emission. Without managed state (should not
/// happen in the GUI process) the draft is returned unchanged so the
/// live event still goes out.
fn record_entry(app: &AppHandle, entry: LogEntry) -> LogEntry {
    let Some(state) = app.try_state::<LogStreamState>() else {
        return entry;
    };
    let recorded = state
        .buffer
        .lock()
        .ok()
        .map(|mut buffer| buffer.push(entry.clone()));
    recorded.unwrap_or(entry)
}

/// Builds the logs-page entry for an application (non-Mihomo) log line.
/// `message` must already be redacted by the caller.
fn app_entry(level: &str, category: &str, message: &str, timestamp: u64) -> LogEntry {
    LogEntry {
        seq: 0,
        timestamp,
        level: normalize_level(level),
        message: format!("[{category}] {message}"),
    }
}

/// Records an application log line (from `crate::diagnostics::log`) in the
/// log stream state and emits it to the logs page, alongside Mihomo's own
/// lines. `message` must already be redacted by the caller.
pub(crate) fn record_app_entry(
    app: &AppHandle,
    level: &str,
    category: &str,
    message: &str,
    timestamp: u64,
) {
    let entry = record_entry(app, app_entry(level, category, message, timestamp));
    let _ = app.emit(EVENT, entry);
}

pub(crate) fn redact_text(input: &str) -> String {
    let mut redacted = input.to_string();
    redact_authorization(&mut redacted);
    // Bare key names: `redact_key_value` accepts `key=value`, `key: value`
    // and quoted-key/value spellings, which all show up in Mihomo log lines.
    for key in [
        "token",
        "secret",
        "password",
        "passwd",
        "api-key",
        "private-key",
    ] {
        redact_key_value(&mut redacted, key);
    }
    redact_all_bearers(&mut redacted);
    redacted
}

/// Redacts untrusted Controller response text before it reaches diagnostics or
/// user-visible errors. Keep parser locations and field names intact, but never
/// retain credentials or endpoints returned by Mihomo.
pub(crate) fn redact_controller_response(input: &str) -> String {
    let mut redacted = input.to_string();
    redact_all_bearers(&mut redacted);
    for key in [
        "subscription-url",
        "subscription_url",
        "subscriptionurl",
        "authorization",
        "private-key",
        "private_key",
        "password",
        "passwd",
        "api-key",
        "api_key",
        "apikey",
        "secret",
        "token",
        "uuid",
        "url",
    ] {
        redact_structured_value(&mut redacted, key);
    }
    redact_all_urls(&mut redacted);
    redact_all_uuids(&mut redacted);
    truncate_controller_response(redacted)
}

fn redact_structured_value(value: &mut String, key: &str) {
    // ASCII lowercasing preserves byte length, so `lower` stays index-aligned
    // with `value` as long as every replacement is mirrored into both.
    let mut lower = value.to_ascii_lowercase();
    let mut offset = 0;
    while offset < value.len() {
        let Some(relative) = lower[offset..].find(key) else {
            break;
        };
        let key_start = offset + relative;
        let key_end = key_start + key.len();
        let bytes = value.as_bytes();

        let mut cursor = key_end;
        if cursor < bytes.len() && matches!(bytes[cursor], b'\'' | b'"') {
            cursor += 1;
        }
        while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
            cursor += 1;
        }
        if cursor >= bytes.len() || !matches!(bytes[cursor], b':' | b'=') {
            offset = key_end;
            continue;
        }
        let delimiter = bytes[cursor];
        cursor += 1;
        while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
            cursor += 1;
        }

        let (start, mut end) = if cursor < bytes.len() && matches!(bytes[cursor], b'\'' | b'"') {
            let quote = bytes[cursor];
            let start = cursor + 1;
            let mut end = start;
            let mut escaped = false;
            while end < bytes.len() {
                let byte = bytes[end];
                if byte == quote && !escaped {
                    break;
                }
                escaped = byte == b'\\' && !escaped;
                if byte != b'\\' {
                    escaped = false;
                }
                end += 1;
            }
            (start, end)
        } else {
            let start = cursor;
            let mut end = start;
            while end < bytes.len() && !is_unquoted_value_terminator(bytes[end], delimiter) {
                end += 1;
            }
            while end > start && matches!(bytes[end - 1], b' ' | b'\t') {
                end -= 1;
            }
            (start, end)
        };

        if end == start {
            offset = end.max(key_end);
            continue;
        }
        value.replace_range(start..end, REDACTED_VALUE);
        lower.replace_range(start..end, REDACTED_VALUE);
        end = start + REDACTED_VALUE.len();
        offset = end;
    }
}

fn is_unquoted_value_terminator(byte: u8, delimiter: u8) -> bool {
    matches!(
        byte,
        b'\r' | b'\n' | b',' | b';' | b'}' | b']' | b'\'' | b'"'
    ) || (delimiter == b'=' && (byte.is_ascii_whitespace() || byte == b'&'))
}

fn redact_all_bearers(value: &mut String) {
    let mut lower = value.to_ascii_lowercase();
    let mut offset = 0;
    while offset < value.len() {
        let Some(relative) = lower[offset..].find("bearer ") else {
            break;
        };
        let start = offset + relative + "bearer ".len();
        let bytes = value.as_bytes();
        let mut end = start;
        while end < bytes.len()
            && !bytes[end].is_ascii_whitespace()
            && !b",;\"'}]".contains(&bytes[end])
        {
            end += 1;
        }
        if end == start {
            offset = start;
            continue;
        }
        value.replace_range(start..end, REDACTED_VALUE);
        lower.replace_range(start..end, REDACTED_VALUE);
        offset = start + REDACTED_VALUE.len();
    }
}

fn redact_all_urls(value: &mut String) {
    let mut offset = 0;
    while offset < value.len() {
        let Some(marker_relative) = value[offset..].find("://") else {
            break;
        };
        let marker = offset + marker_relative;
        let bytes = value.as_bytes();
        let mut start = marker;
        while start > 0 && is_scheme_byte(bytes[start - 1]) {
            start -= 1;
        }
        let scheme = &bytes[start..marker];
        if !(2..=24).contains(&scheme.len())
            || !scheme[0].is_ascii_alphabetic()
            || !scheme.iter().all(|byte| is_scheme_byte(*byte))
        {
            offset = marker + 3;
            continue;
        }

        let mut end = marker + 3;
        while end < bytes.len()
            && !bytes[end].is_ascii_whitespace()
            && !b"\"'<>)]},;".contains(&bytes[end])
        {
            end += 1;
        }
        value.replace_range(start..end, REDACTED_VALUE);
        offset = start + REDACTED_VALUE.len();
    }
}

fn is_scheme_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.')
}

fn redact_all_uuids(value: &mut String) {
    let mut index = 0;
    while index + 36 <= value.len() {
        let bytes = value.as_bytes();
        if is_uuid_at(bytes, index) {
            value.replace_range(index..index + 36, REDACTED_VALUE);
            index += REDACTED_VALUE.len();
        } else {
            index += value[index..]
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(1);
        }
    }
}

fn is_uuid_at(bytes: &[u8], start: usize) -> bool {
    const HYPHENS: [usize; 4] = [8, 13, 18, 23];
    if start + 36 > bytes.len()
        || (start > 0 && bytes[start - 1].is_ascii_hexdigit())
        || (start + 36 < bytes.len() && bytes[start + 36].is_ascii_hexdigit())
    {
        return false;
    }
    (0..36).all(|offset| {
        if HYPHENS.contains(&offset) {
            bytes[start + offset] == b'-'
        } else {
            bytes[start + offset].is_ascii_hexdigit()
        }
    })
}

fn truncate_controller_response(value: String) -> String {
    if value.chars().count() <= MAX_CONTROLLER_RESPONSE_CHARS {
        return value;
    }
    let mut truncated = value
        .chars()
        .take(MAX_CONTROLLER_RESPONSE_CHARS)
        .collect::<String>();
    truncated.push_str("… [truncated]");
    truncated
}

fn redact_key_value(value: &mut String, key: &str) {
    let mut lower = value.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(relative) = lower.get(offset..).and_then(|rest| rest.find(key)) {
        let key_end = offset + relative + key.len();
        let bytes = value.as_bytes();
        let mut cursor = key_end;
        // `"token": ...` puts a closing quote between the name and delimiter.
        if cursor < bytes.len() && matches!(bytes[cursor], b'\'' | b'"') {
            cursor += 1;
        }
        while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
            cursor += 1;
        }
        if cursor >= bytes.len() || !matches!(bytes[cursor], b'=' | b':') {
            // e.g. the `token` in `tokens: 5` is not a secret assignment.
            offset = key_end;
            continue;
        }
        let delimiter = bytes[cursor];
        let mut start = cursor + 1;
        // `password: hunter2` separates key and value with spaces; the `=`
        // form does not, so only skip them after a colon.
        if delimiter == b':' {
            while start < value.len() && matches!(value.as_bytes()[start], b' ' | b'\t') {
                start += 1;
            }
        }
        // `"token": "abc"` / `password: 'abc'`: redact inside the quotes.
        let quote = match value.as_bytes().get(start) {
            Some(byte @ (b'"' | b'\'')) => Some(*byte as char),
            _ => None,
        };
        if quote.is_some() {
            start += 1;
        }
        let end = value[start..]
            .find(|character: char| match quote {
                Some(quote) => character == quote,
                None => {
                    character.is_whitespace()
                        || matches!(character, '&' | ';' | ',' | '"' | '\'' | ')' | ']' | '}')
                }
            })
            .map(|relative| start + relative)
            .unwrap_or(value.len());
        if end == start {
            // Nothing to hide; leave the text (and the search) moving on.
            offset = start;
        } else {
            value.replace_range(start..end, REDACTED_VALUE);
            lower.replace_range(start..end, REDACTED_VALUE);
            offset = start + REDACTED_VALUE.len();
        }
        if offset >= value.len() {
            break;
        }
    }
}

fn redact_authorization(value: &mut String) {
    let key = "authorization=";
    let mut lower = value.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(relative) = lower.get(offset..).and_then(|rest| rest.find(key)) {
        let start = offset + relative + key.len();
        let end = value[start..]
            .find(['&', ';', ',', '"', '\''])
            .map(|relative| start + relative)
            .unwrap_or(value.len());
        if end == start {
            offset = start;
        } else {
            value.replace_range(start..end, REDACTED_VALUE);
            lower.replace_range(start..end, REDACTED_VALUE);
            offset = start + REDACTED_VALUE.len();
        }
        if offset >= value.len() {
            break;
        }
    }
}

#[derive(Debug, Deserialize)]
struct IncomingLog {
    #[serde(rename = "type", default)]
    level: String,
    #[serde(default)]
    payload: String,
}

fn normalize_level(level: &str) -> String {
    match level.trim().to_ascii_lowercase().as_str() {
        "warning" | "warn" => "WARN",
        "error" | "fatal" | "panic" => "ERROR",
        "debug" => "DEBUG",
        _ => "INFO",
    }
    .to_string()
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn start(app: &AppHandle) {
    let state = app.state::<LogStreamState>();
    if let Ok(mut task) = state.task.lock() {
        if task.is_none() {
            *task = Some(tauri::async_runtime::spawn(run(app.clone())));
        }
    };
}

pub fn stop(app: &AppHandle) {
    let state = app.state::<LogStreamState>();
    if let Ok(mut task) = state.task.lock() {
        if let Some(handle) = task.take() {
            handle.abort();
        }
    };
}

async fn run(app: AppHandle) {
    loop {
        if !is_running().await {
            tokio::time::sleep(RETRY_DELAY).await;
            continue;
        }
        let request = match format!("ws://{CONTROLLER}/logs?level=debug").into_client_request() {
            Ok(mut request) => {
                request.headers_mut().insert(
                    "Authorization",
                    format!("Bearer {}", secret()).parse().unwrap(),
                );
                request
            }
            Err(_) => {
                tokio::time::sleep(RETRY_DELAY).await;
                continue;
            }
        };
        match connect_async(request).await {
            Ok((mut socket, _)) => {
                while let Some(message) = socket.next().await {
                    let message = match message {
                        Ok(message) => message,
                        Err(_) => break,
                    };
                    let text = match message {
                        Message::Text(text) => text,
                        Message::Close(_) => break,
                        _ => continue,
                    };
                    let incoming = match serde_json::from_str::<IncomingLog>(text.as_ref()) {
                        Ok(value) => value,
                        Err(_) => continue,
                    };
                    let message = redact_text(incoming.payload.trim());
                    if message.is_empty() {
                        continue;
                    }
                    let level = normalize_level(&incoming.level);
                    let entry = record_entry(
                        &app,
                        LogEntry {
                            seq: 0,
                            timestamp: now_millis(),
                            level,
                            message,
                        },
                    );
                    let _ = app.emit(EVENT, entry);
                }
            }
            Err(_) => tokio::time::sleep(RETRY_DELAY).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        app_entry, normalize_level, redact_controller_response, redact_text, LogBuffer, LogEntry,
        MAX_ENTRIES,
    };

    fn draft(message: &str) -> LogEntry {
        LogEntry {
            seq: 0,
            timestamp: 0,
            level: "INFO".to_string(),
            message: message.to_string(),
        }
    }

    #[test]
    fn buffer_assigns_monotonic_sequences_starting_at_one() {
        let mut buffer = LogBuffer::default();
        let first = buffer.push(draft("early startup"));
        let second = buffer.push(draft("gui startup"));
        let third = buffer.push(draft("core started"));
        assert_eq!((first.seq, second.seq, third.seq), (1, 2, 3));
        // The emitted copy and the history snapshot agree on seq and order,
        // which is what lets the frontend merge history with live events.
        let snapshot = buffer.snapshot();
        assert_eq!(
            snapshot.iter().map(|entry| entry.seq).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(snapshot[0].message, "early startup");
    }

    #[test]
    fn buffer_evicts_oldest_beyond_the_cap_without_reusing_sequences() {
        let mut buffer = LogBuffer::default();
        for index in 0..(MAX_ENTRIES + 5) {
            buffer.push(draft(&format!("entry {index}")));
        }
        let snapshot = buffer.snapshot();
        assert_eq!(snapshot.len(), MAX_ENTRIES);
        assert_eq!(snapshot.first().unwrap().seq, 6);
        assert_eq!(snapshot.first().unwrap().message, "entry 5");
        assert_eq!(snapshot.last().unwrap().seq, (MAX_ENTRIES + 5) as u64);
        // Sequences keep climbing after eviction, so a history pull can
        // never resurrect an evicted seq the frontend already saw.
        assert_eq!(buffer.push(draft("next")).seq, (MAX_ENTRIES + 6) as u64);
    }

    #[test]
    fn app_entries_carry_the_category_prefix_and_normalized_level() {
        let entry = app_entry("warn", "traffic", "保存每日流量统计失败：disk full", 42);
        assert_eq!(entry.timestamp, 42);
        assert_eq!(entry.level, "WARN");
        assert_eq!(entry.message, "[traffic] 保存每日流量统计失败：disk full");
        assert_eq!(app_entry("error", "update", "x", 0).level, "ERROR");
        assert_eq!(app_entry("info", "gui", "x", 0).level, "INFO");
    }

    #[test]
    fn normalizes_mihomo_log_levels_for_filters() {
        assert_eq!(normalize_level("warning"), "WARN");
        assert_eq!(normalize_level("error"), "ERROR");
        assert_eq!(normalize_level("debug"), "DEBUG");
        assert_eq!(normalize_level("info"), "INFO");
    }

    #[test]
    fn normalizes_level_aliases_case_and_whitespace() {
        assert_eq!(normalize_level("warn"), "WARN");
        assert_eq!(normalize_level(" Warning "), "WARN");
        assert_eq!(normalize_level("FATAL"), "ERROR");
        assert_eq!(normalize_level("panic"), "ERROR");
        assert_eq!(normalize_level(""), "INFO");
        assert_eq!(normalize_level("silent"), "INFO");
    }

    #[test]
    fn redacts_every_bearer_value_in_a_log_line() {
        assert_eq!(
            redact_text("first Bearer aaa-token then Bearer bbb-token done"),
            "first Bearer *** then Bearer *** done"
        );
    }

    #[test]
    fn redacts_colon_and_quoted_secret_forms() {
        assert_eq!(
            redact_text("password: hunter2 retrying"),
            "password: *** retrying"
        );
        assert_eq!(
            redact_text(r#"{"token": "abc123", "level": "info"}"#),
            r#"{"token": "***", "level": "info"}"#
        );
        assert_eq!(
            redact_text("client-secret='shh' next"),
            "client-secret='***' next"
        );
    }

    #[test]
    fn empty_secret_values_are_left_untouched() {
        assert_eq!(redact_text("token= next"), "token= next");
        assert_eq!(redact_text("token="), "token=");
        assert_eq!(redact_text("no secrets here"), "no secrets here");
        assert_eq!(redact_text("tokens: 5 refreshed"), "tokens: 5 refreshed");
    }

    #[test]
    fn redacts_sensitive_log_values() {
        assert_eq!(
            redact_text("token=abc123 password=hunter2 Authorization=Bearer secret-value"),
            "token=*** password=*** Authorization=***"
        );
        assert_eq!(
            redact_text("https://example.test/?sid=1&token=abc&x=2"),
            "https://example.test/?sid=1&token=***&x=2"
        );
    }

    #[test]
    fn controller_response_redacts_structured_credentials_but_keeps_parser_context() {
        let response = r#"{"secret":"top-secret","password":"hunter2","token":"abc123","uuid":"550e8400-e29b-41d4-a716-446655440000","url":"https://user:pass@example.test/sub?token=abc","message":"yaml: line 47: field tun.device not found"}
subscription-url: https://example.test/private/sub
authorization = Bearer another-secret"#;
        let redacted = redact_controller_response(response);

        for sensitive in [
            "top-secret",
            "hunter2",
            "abc123",
            "550e8400-e29b-41d4-a716-446655440000",
            "user:pass",
            "example.test",
            "another-secret",
        ] {
            assert!(!redacted.contains(sensitive), "leaked {sensitive}");
        }
        assert!(redacted.contains("yaml: line 47: field tun.device not found"));
        assert!(redacted.contains("\"secret\":\"***\""));
    }

    #[test]
    fn controller_response_redacts_bare_urls_uuids_and_bearer_values() {
        let response = "line 8: fetch vless://user@example.test:443 and 550e8400-e29b-41d4-a716-446655440000; Bearer raw-token";
        let redacted = redact_controller_response(response);

        assert_eq!(redacted, "line 8: fetch *** and ***; Bearer ***");
    }

    #[test]
    fn controller_response_redacts_prefixed_sensitive_assignment_keys() {
        let response = "proxy.password=dot-value\nclient-secret: hyphen-value\nrefresh_token=underscore-value\napiToken=api-value\naccessToken: access-value\nclientSecret=client-value\nproxyPassword: 代理密码\nauthToken=auth-value\n错误：第 12 行字段 tun.device 无效";
        let redacted = redact_controller_response(response);

        for sensitive in [
            "dot-value",
            "hyphen-value",
            "underscore-value",
            "api-value",
            "access-value",
            "client-value",
            "代理密码",
            "auth-value",
        ] {
            assert!(!redacted.contains(sensitive), "leaked {sensitive}");
        }
        assert!(redacted.contains("错误：第 12 行字段 tun.device 无效"));
    }

    #[test]
    fn controller_response_is_truncated_after_redaction() {
        let response = format!(
            "line 12: invalid field {} token=must-not-leak",
            "x".repeat(3000)
        );
        let redacted = redact_controller_response(&response);

        assert!(redacted.starts_with("line 12: invalid field"));
        assert!(redacted.ends_with("… [truncated]"));
        assert!(!redacted.contains("must-not-leak"));
    }
}
