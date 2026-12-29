use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tauri_plugin_shell::{
    process::{CommandChild, CommandEvent},
    ShellExt,
};
use tokio::sync::Mutex as AsyncMutex;

use super::{logs, traffic};

// Keep the controller in MioProxy's own localhost namespace. 7890/9090 are
// common defaults used by other Mihomo clients and are not identity markers.
pub(crate) const CONTROLLER: &str = "127.0.0.1:19090";
pub(crate) const CONTROLLER_PORT: u16 = 19090;
pub(crate) const CONTROLLER_SECRET_FILE: &str = "controller-secret";
pub(crate) const DEFAULT_DELAY_URL: &str = "https://www.gstatic.com/generate_204";
pub(crate) const DELAY_TIMEOUT_MS: u64 = 5_000;
pub(crate) const DELAY_TIMEOUT_MIN_MS: u64 = 1_000;
pub(crate) const DELAY_TIMEOUT_MAX_MS: u64 = 10_000;
// The Controller request must outlive Mihomo's own delay timeout.
pub(crate) const DELAY_OUTER_TIMEOUT_BUFFER_MS: u64 = 2_000;
pub(crate) static CONTROLLER_SECRET: OnceLock<String> = OnceLock::new();
// Keep fallback-core startup and termination recovery in one lifecycle critical
// section. In particular, `child` must not be cleared until TUN rollback is done.
pub(crate) static CORE_LIFECYCLE_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoreReadiness {
    Ready,
    ControllerUnavailable,
    ControllerRejected,
    ControllerInvalid,
    ListenerMissing,
    ListenerExternal,
    ListenerUnknown,
    ControllerExternal,
    ControllerUnknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControllerFailureKind {
    Unavailable,
    Rejected,
    Invalid,
}

#[derive(Debug)]
pub(crate) struct ControllerRequestFailure {
    pub(crate) kind: ControllerFailureKind,
    pub(crate) message: String,
}

pub(crate) fn controller_failure_kind_for_status(status: StatusCode) -> ControllerFailureKind {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ControllerFailureKind::Rejected,
        status
            if status == StatusCode::REQUEST_TIMEOUT
                || status == StatusCode::TOO_MANY_REQUESTS
                || status.is_server_error() =>
        {
            ControllerFailureKind::Unavailable
        }
        _ => ControllerFailureKind::Invalid,
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyEntryKind {
    Ordinary,
    Provider,
    Group,
    Builtin,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyDelayRequest {
    pub group: String,
    pub proxy: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub test_url: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub expected_status: Option<String>,
    #[serde(default)]
    pub kind: Option<ProxyEntryKind>,
}

#[cfg(windows)]
pub(crate) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

#[cfg(windows)]
pub(crate) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

pub(crate) fn read_existing_secret(path: &Path) -> crate::error::AppResult<Option<String>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err((format!("读取 Mihomo Controller 令牌失败：{error}")).into()),
    };
    #[cfg(windows)]
    {
        let metadata = file
            .metadata()
            .map_err(|e| format!("检查 Mihomo Controller 令牌失败：{e}"))?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(
                ("拒绝读取 Reparse Point 形式的 Mihomo Controller 令牌".to_string()).into(),
            );
        }
    }
    let mut value = String::new();
    file.read_to_string(&mut value)
        .map_err(|e| format!("读取 Mihomo Controller 令牌失败：{e}"))?;
    let value = value.trim().to_string();
    if value.is_empty() {
        Ok(None)
    } else {
        Ok(Some(value))
    }
}

pub(crate) fn initialize_secret(data_dir: &Path) -> crate::error::AppResult<()> {
    fs::create_dir_all(data_dir).map_err(|e| format!("创建 Mihomo 数据目录失败：{e}"))?;
    let path = data_dir.join(CONTROLLER_SECRET_FILE);
    let secret = match read_existing_secret(&path)? {
        Some(secret) => secret,
        None => {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes)
                .map_err(|e| format!("生成 Mihomo Controller 令牌失败：{e}"))?;
            let candidate = crate::config::hex_encode(&bytes);
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    if let Err(error) = file
                        .write_all(candidate.as_bytes())
                        .and_then(|_| file.flush())
                        .and_then(|_| file.sync_all())
                    {
                        drop(file);
                        let cleanup =
                            crate::config::remove_file(&path, "清理不完整 Mihomo Controller 令牌");
                        return Err((match cleanup {
                            Ok(()) => format!("保存 Mihomo Controller 令牌失败：{error}"),
                            Err(cleanup_error) => format!(
                                "保存 Mihomo Controller 令牌失败：{error}；清理不完整令牌文件失败：{cleanup_error}"
                            ),
                        }).into());
                    }
                    candidate
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    let mut winner = None;
                    for _ in 0..100 {
                        winner = read_existing_secret(&path)?;
                        if winner.is_some() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    winner.ok_or_else(|| {
                        crate::error::AppError::from(
                            "读取并发初始化的 Mihomo Controller 令牌失败".to_string(),
                        )
                    })?
                }
                Err(error) => {
                    return Err((format!("创建 Mihomo Controller 令牌文件失败：{error}")).into());
                }
            }
        }
    };
    if let Some(current) = CONTROLLER_SECRET.get() {
        if current != &secret {
            return Err(("MioProxy 已使用另一份 Mihomo Controller 令牌初始化".to_string()).into());
        }
        return Ok(());
    }
    let config_path = data_dir.join("config.yaml");
    if let Some(content) = crate::config::read_text_file_at(&config_path, "读取 Mihomo 配置")? {
        if let Ok(mut value) = serde_yaml::from_str::<serde_yaml::Value>(&content) {
            if let Some(map) = value.as_mapping_mut() {
                map.insert(
                    serde_yaml::Value::String("secret".to_string()),
                    serde_yaml::Value::String(secret.clone()),
                );
                if let Ok(yaml) = serde_yaml::to_string(&value) {
                    crate::config::write_atomic(&config_path, yaml.as_bytes())
                        .map_err(|e| format!("更新 Mihomo Controller 令牌失败：{e}"))?;
                }
            }
        }
    }
    CONTROLLER_SECRET
        .set(secret)
        .map_err(|_| crate::error::AppError::from("初始化 Mihomo Controller 令牌失败".to_string()))
}

pub(crate) fn secret() -> &'static str {
    CONTROLLER_SECRET.get().map(String::as_str).unwrap_or("")
}

pub struct CoreState {
    pub child: Mutex<Option<CommandChild>>,
    pub stop_requested: AtomicBool,
    pub(crate) ready_observed: AtomicBool,
    pub(crate) last_error: Mutex<Option<String>>,
}

impl Default for CoreState {
    fn default() -> Self {
        Self {
            child: Mutex::new(None),
            stop_requested: AtomicBool::new(false),
            ready_observed: AtomicBool::new(false),
            last_error: Mutex::new(None),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CoreUserState {
    #[default]
    Stopped,
    Starting,
    Ready,
    Error,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreStatus {
    #[serde(default)]
    pub state: CoreUserState,
    pub running: bool,
    pub controller: String,
    pub config_path: String,
    pub mixed_port: u16,
    pub mode: String,
    #[serde(default)]
    pub recovery_message: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct RuntimeConfig {
    #[serde(rename = "mixed-port")]
    pub(crate) mixed_port: Option<u16>,
    pub(crate) mode: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct RuntimeProxyGroup {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) url: Option<String>,
    #[serde(rename = "expected-status", default)]
    pub(crate) expected_status: Option<serde_yaml::Value>,
    #[serde(default)]
    pub(crate) proxies: Vec<String>,
    #[serde(rename = "use", default)]
    pub(crate) use_providers: Vec<String>,
    #[serde(rename = "include-all", default)]
    pub(crate) include_all: bool,
    #[serde(rename = "include-all-proxies", default)]
    pub(crate) include_all_proxies: bool,
    #[serde(rename = "include-all-providers", default)]
    pub(crate) include_all_providers: bool,
}

#[derive(Deserialize, Default)]
pub(crate) struct RuntimeProxyGroupConfig {
    #[serde(rename = "proxy-groups", default)]
    pub(crate) proxy_groups: Vec<RuntimeProxyGroup>,
    #[serde(rename = "proxy-providers", default)]
    pub(crate) proxy_providers: BTreeMap<String, serde_yaml::Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuntimeProxyMemberContext {
    pub(crate) kind: ProxyEntryKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) provider_candidates: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) provider_resolution: Option<&'static str>,
}

pub(crate) fn runtime_paths(
    app: &AppHandle,
) -> crate::error::AppResult<(std::path::PathBuf, std::path::PathBuf)> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let config = dir.join("config.yaml");
    Ok((dir, config))
}

mod api;
mod lifecycle;
mod proxies;
mod readiness;
#[cfg(test)]
mod tests;

pub use self::lifecycle::{mihomo_start, mihomo_status, mihomo_stop, mihomo_version};
pub use self::proxies::{
    current_node, mihomo_proxies, mihomo_proxy_delay, mihomo_reload, mihomo_rule_provider_update,
    mihomo_rule_providers, mihomo_rules, mihomo_select_proxy, mihomo_set_mode,
};
#[allow(unused_imports)]
pub(crate) use self::{api::*, lifecycle::*, proxies::*, readiness::*};
