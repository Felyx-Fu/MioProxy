use std::{
    collections::VecDeque,
    fs::{self, File},
    io::Write,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

use crate::{mihomo, outbound, profiles, service, system_proxy, tun};

const MAX_EVENTS: usize = 3000;
/// Cap for entries logged before [`init`] registers the GUI `AppHandle`
/// (early startup, or the Service process, which never registers one).
const MAX_PENDING: usize = 500;

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static PENDING: Mutex<VecDeque<DiagnosticEvent>> = Mutex::new(VecDeque::new());

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DiagnosticEvent {
    pub timestamp: u64,
    pub level: String,
    pub category: String,
    pub message: String,
}

#[derive(Default)]
pub(crate) struct DiagnosticLogState {
    entries: Mutex<VecDeque<DiagnosticEvent>>,
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Builds one entry, redacting secrets up front so every sink (diagnostic
/// bundle, logs page, pending buffer, stderr fallback) only ever sees the
/// redacted text.
fn make_event(level: &str, category: &str, message: &str, timestamp: u64) -> DiagnosticEvent {
    DiagnosticEvent {
        timestamp,
        level: level.to_ascii_uppercase(),
        category: category.to_string(),
        message: crate::mihomo::logs::redact_text(message),
    }
}

/// Writes an entry to the diagnostic state and mirrors it onto the logs
/// page. The single delivery path behind [`log`] and [`record_event`], so
/// an entry is never written twice.
fn deliver(app: &AppHandle, entry: &DiagnosticEvent) {
    if let Some(state) = app.try_state::<DiagnosticLogState>() {
        if let Ok(mut entries) = state.entries.lock() {
            push_event(&mut entries, entry.clone());
        }
    }
    crate::mihomo::logs::record_app_entry(
        app,
        &entry.level,
        &entry.category,
        &entry.message,
        entry.timestamp,
    );
}

/// Registers the GUI `AppHandle` for [`log`] and flushes anything logged
/// before registration into the diagnostic state and onto the logs page.
/// Call once at the start of GUI setup. The Service process never calls
/// this, so its entries stay on the stderr fallback below.
pub(crate) fn init(app: &AppHandle) {
    let _ = APP_HANDLE.set(app.clone());
    let pending = PENDING
        .lock()
        .map(|mut buffer| drain_pending(&mut buffer))
        .unwrap_or_default();
    if let Some(handle) = APP_HANDLE.get() {
        for entry in &pending {
            deliver(handle, entry);
        }
    }
}

/// The unified log entry point for GUI-process code: redacts the message,
/// then records it for the diagnostic bundle and shows it on the logs page
/// with a `[category]` prefix. Before [`init`] (early startup) or in the
/// Service process, the entry goes to a bounded pending buffer and is
/// echoed to stderr so it is never silently dropped.
pub(crate) fn log(level: &str, category: &str, message: impl AsRef<str>) {
    let entry = make_event(level, category, message.as_ref(), now_millis());
    match APP_HANDLE.get() {
        Some(app) => deliver(app, &entry),
        None => {
            eprintln!("[{}] {}", entry.category, entry.message);
            if let Ok(mut pending) = PENDING.lock() {
                push_pending(&mut pending, entry);
            }
        }
    }
}

pub(crate) fn error(category: &str, message: impl AsRef<str>) {
    log("error", category, message);
}

pub(crate) fn warn(category: &str, message: impl AsRef<str>) {
    log("warn", category, message);
}

pub(crate) fn info(category: &str, message: impl AsRef<str>) {
    log("info", category, message);
}

pub(crate) fn record_event(app: &AppHandle, level: &str, category: &str, message: impl AsRef<str>) {
    deliver(
        app,
        &make_event(level, category, message.as_ref(), now_millis()),
    );
}

fn push_pending(buffer: &mut VecDeque<DiagnosticEvent>, entry: DiagnosticEvent) {
    buffer.push_back(entry);
    while buffer.len() > MAX_PENDING {
        buffer.pop_front();
    }
}

fn drain_pending(buffer: &mut VecDeque<DiagnosticEvent>) -> Vec<DiagnosticEvent> {
    buffer.drain(..).collect()
}

fn push_event(entries: &mut VecDeque<DiagnosticEvent>, entry: DiagnosticEvent) {
    entries.push_back(entry);
    while entries.len() > MAX_EVENTS {
        entries.pop_front();
    }
}

fn recent_events(app: &AppHandle) -> Vec<DiagnosticEvent> {
    app.try_state::<DiagnosticLogState>()
        .and_then(|state| {
            state
                .entries
                .lock()
                .ok()
                .map(|entries| entries.iter().cloned().collect())
        })
        .unwrap_or_default()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticManifest {
    app_version: &'static str,
    service_version: Option<String>,
    core_version: Option<String>,
    current_mode: Option<String>,
    service_reachable: Option<bool>,
    architecture: &'static str,
    platform: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProfileSummary {
    id: String,
    name: String,
    has_subscription_url: bool,
    downloaded: bool,
    updated_at: Option<u64>,
    node_count: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct NetworkSummary {
    default_route: Value,
    dns_servers: Value,
    adapters: Value,
    mihomo_running: bool,
    captured_at: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OutboundCompatibilitySummary {
    foreign_tun_detected: bool,
    selected_if_index: Option<u32>,
    selected_kind: Option<outbound::InterfaceKind>,
    confidence: Option<outbound::Confidence>,
    auto_interface_binding: bool,
    reason: Option<String>,
}

fn outbound_compatibility_summary() -> OutboundCompatibilitySummary {
    let compatibility = outbound::resolve().unwrap_or_default();
    OutboundCompatibilitySummary {
        foreign_tun_detected: compatibility.foreign_tun_detected,
        selected_if_index: compatibility.selected.as_ref().map(|item| item.if_index),
        selected_kind: compatibility.selected.as_ref().map(|item| item.kind),
        confidence: compatibility.selected.as_ref().map(|item| item.confidence),
        auto_interface_binding: compatibility.selected.is_some()
            && compatibility.foreign_tun_detected,
        reason: compatibility.reason,
    }
}

/// Matches MAC-address field spellings (`MacAddress`, `mac_address`, `MAC`)
/// without dropping unrelated keys that merely contain "mac", such as
/// `MachineName`.
fn is_hardware_identifier_key(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .map(|character| character.to_ascii_lowercase())
        .collect();
    normalized == "mac"
        || normalized.starts_with("macaddress")
        || normalized.contains("physicaladdress")
}

fn sanitize_network_value(value: Value) -> Value {
    match value {
        Value::Array(values) => {
            Value::Array(values.into_iter().map(sanitize_network_value).collect())
        }
        Value::Object(mut object) => {
            object.retain(|key, _| !is_hardware_identifier_key(key));
            Value::Object(
                object
                    .into_iter()
                    .map(|(key, value)| (key, sanitize_network_value(value)))
                    .collect(),
            )
        }
        value => value,
    }
}

fn network_summary(snapshot: tun::NetworkSnapshot) -> NetworkSummary {
    NetworkSummary {
        default_route: sanitize_network_value(snapshot.default_route),
        dns_servers: sanitize_network_value(snapshot.dns_servers),
        adapters: sanitize_network_value(snapshot.adapters),
        mihomo_running: snapshot.mihomo_running,
        captured_at: snapshot.captured_at,
    }
}

fn bundle_path(app: &AppHandle) -> crate::error::AppResult<PathBuf> {
    let directory = app.path().app_data_dir().map_err(|e| e.to_string())?;
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    Ok(directory.join(format!("diagnostic-bundle-{timestamp}.zip")))
}

fn add_json<T: Serialize>(
    archive: &mut ZipWriter<File>,
    name: &str,
    value: &T,
) -> crate::error::AppResult<()> {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    archive
        .start_file(name, options)
        .map_err(|e| e.to_string())?;
    let content = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    archive
        .write_all(&content)
        .map_err(crate::error::AppError::from)
}

fn version_string(value: serde_json::Value) -> Option<String> {
    value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
}

#[tauri::command]
pub(crate) async fn diagnostic_bundle_generate(
    app: AppHandle,
) -> Result<String, crate::error::AppError> {
    let path = bundle_path(&app)?;
    let file = File::options()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| format!("创建诊断包失败：{e}"))?;
    let mut archive = ZipWriter::new(file);

    let service_status = service::service_status_command(app.clone()).await.ok();
    let core_status = mihomo::mihomo_status(app.clone()).await.ok();
    let core_version = mihomo::mihomo_version().await.ok().and_then(version_string);
    let proxy_status = system_proxy::status(&app).await.ok();
    let tun_status = tun::diagnostic_status(&app).await.ok();
    let network_status = tun::diagnostic_network_snapshot()
        .await
        .ok()
        .map(network_summary);
    let outbound_compatibility = outbound_compatibility_summary();
    let (profiles, profiles_error) = match profiles::read_profiles(&app) {
        Ok(profiles) => (
            profiles
                .into_iter()
                .map(|profile| ProfileSummary {
                    id: profile.id,
                    name: profile.name,
                    has_subscription_url: !profile.url.trim().is_empty(),
                    downloaded: profile.file_path.is_some(),
                    updated_at: profile.updated_at,
                    node_count: profile.node_count,
                })
                .collect::<Vec<_>>(),
            None,
        ),
        Err(error) => (Vec::new(), Some(error)),
    };
    let manifest = DiagnosticManifest {
        app_version: env!("CARGO_PKG_VERSION"),
        service_version: service_status
            .as_ref()
            .and_then(|status| status.service_version.clone()),
        core_version,
        current_mode: core_status.as_ref().map(|status| status.mode.clone()),
        service_reachable: service_status.as_ref().map(|status| status.reachable),
        architecture: std::env::consts::ARCH,
        platform: std::env::consts::OS,
    };

    add_json(&mut archive, "manifest.json", &manifest)?;
    add_json(&mut archive, "service.json", &service_status)?;
    add_json(&mut archive, "core.json", &core_status)?;
    add_json(&mut archive, "system-proxy.json", &proxy_status)?;
    add_json(&mut archive, "tun.json", &tun_status)?;
    add_json(&mut archive, "network.json", &network_status)?;
    add_json(
        &mut archive,
        "outbound-compatibility.json",
        &outbound_compatibility,
    )?;
    add_json(&mut archive, "profiles-summary.json", &profiles)?;
    add_json(&mut archive, "profiles-error.json", &profiles_error)?;
    add_json(&mut archive, "diagnostic-events.json", &recent_events(&app))?;
    add_json(
        &mut archive,
        "logs.json",
        &mihomo::logs::recent_entries(&app),
    )?;
    archive.finish().map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::{
        drain_pending, make_event, network_summary, push_event, push_pending,
        sanitize_network_value, version_string, DiagnosticEvent, MAX_EVENTS, MAX_PENDING,
    };
    use crate::tun::NetworkSnapshot;
    use serde_json::json;
    use std::collections::VecDeque;

    #[test]
    fn diagnostic_network_summary_removes_hardware_identifiers() {
        let summary = network_summary(NetworkSnapshot {
            default_route: json!({"InterfaceAlias": "Wi-Fi"}),
            dns_servers: json!([{"ServerAddresses": ["1.1.1.1"]}]),
            adapters: json!([{
                "Name": "Wi-Fi",
                "MacAddress": "00-11-22-33-44-55",
                "PhysicalAddress": "00-11-22-33-44-55"
            }]),
            mihomo_running: true,
            captured_at: 1,
        });

        assert_eq!(summary.adapters[0]["Name"], "Wi-Fi");
        assert!(summary.adapters[0].get("MacAddress").is_none());
        assert!(summary.adapters[0].get("PhysicalAddress").is_none());
        assert_eq!(summary.dns_servers[0]["ServerAddresses"][0], "1.1.1.1");
    }

    #[test]
    fn network_sanitizer_recurses_through_arrays_and_objects() {
        let value = sanitize_network_value(json!({
            "outer": [{"macAddress": "secret", "value": "kept"}]
        }));
        assert!(value["outer"][0].get("macAddress").is_none());
        assert_eq!(value["outer"][0]["value"], "kept");
    }

    #[test]
    fn network_sanitizer_keeps_keys_that_only_contain_mac() {
        let value = sanitize_network_value(json!({
            "MachineName": "DESKTOP-1",
            "mac_address": "00-11-22-33-44-55",
            "MAC": "00-11-22-33-44-55",
            "nested": {"physical-address": "00-11-22-33-44-55", "Name": "Wi-Fi"}
        }));
        assert_eq!(value["MachineName"], "DESKTOP-1");
        assert!(value.get("mac_address").is_none());
        assert!(value.get("MAC").is_none());
        assert!(value["nested"].get("physical-address").is_none());
        assert_eq!(value["nested"]["Name"], "Wi-Fi");
    }

    #[test]
    fn version_string_extracts_only_string_versions() {
        assert_eq!(
            version_string(json!({"version": "v1.19.0"})),
            Some("v1.19.0".to_string())
        );
        assert_eq!(version_string(json!({"version": 3})), None);
        assert_eq!(version_string(json!({})), None);
        assert_eq!(version_string(json!("v1.19.0")), None);
    }

    #[test]
    fn diagnostic_event_buffer_evicts_oldest_beyond_the_cap() {
        let mut entries = VecDeque::new();
        for timestamp in 0..(MAX_EVENTS as u64 + 5) {
            push_event(
                &mut entries,
                DiagnosticEvent {
                    timestamp,
                    level: "INFO".to_string(),
                    category: "test".to_string(),
                    message: String::new(),
                },
            );
        }
        assert_eq!(entries.len(), MAX_EVENTS);
        assert_eq!(entries.front().unwrap().timestamp, 5);
        assert_eq!(entries.back().unwrap().timestamp, MAX_EVENTS as u64 + 4);
    }

    #[test]
    fn pending_buffer_evicts_oldest_beyond_the_cap() {
        let mut buffer = VecDeque::new();
        for timestamp in 0..(MAX_PENDING as u64 + 5) {
            push_pending(&mut buffer, make_event("info", "test", "early", timestamp));
        }
        assert_eq!(buffer.len(), MAX_PENDING);
        assert_eq!(buffer.front().unwrap().timestamp, 5);
        assert_eq!(buffer.back().unwrap().timestamp, MAX_PENDING as u64 + 4);
    }

    #[test]
    fn draining_pending_preserves_order_and_empties_the_buffer() {
        let mut buffer = VecDeque::new();
        for timestamp in 0..3 {
            push_pending(
                &mut buffer,
                make_event("warn", "test", &format!("entry {timestamp}"), timestamp),
            );
        }
        let drained = drain_pending(&mut buffer);
        assert!(buffer.is_empty());
        assert_eq!(
            drained
                .iter()
                .map(|entry| entry.message.as_str())
                .collect::<Vec<_>>(),
            ["entry 0", "entry 1", "entry 2"]
        );
        // A second flush (e.g. a repeated init) has nothing left to deliver.
        assert!(drain_pending(&mut buffer).is_empty());
    }

    #[test]
    fn log_entries_are_redacted_before_reaching_any_sink() {
        // make_event is the construction path log() uses for the pending
        // buffer, the stderr fallback, and delivery alike.
        let mut buffer = VecDeque::new();
        push_pending(
            &mut buffer,
            make_event(
                "error",
                "service",
                "connect failed token=abc123 password=hunter2",
                1,
            ),
        );
        let entry = buffer.front().unwrap();
        assert_eq!(entry.level, "ERROR");
        assert_eq!(entry.category, "service");
        assert!(!entry.message.contains("abc123"));
        assert!(!entry.message.contains("hunter2"));
        assert!(entry.message.contains("token=***"));
        assert!(entry.message.contains("password=***"));
    }
}
