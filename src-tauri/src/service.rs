use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::reconciliation::ServiceConnectivity;

pub const SERVICE_NAME: &str = "MioProxyService";
pub const PIPE_NAME: &str = r"\\.\pipe\MioProxyService";
pub const SERVICE_PROTOCOL_VERSION: u32 = 1;
pub const SERVICE_VERSION: &str = env!("CARGO_PKG_VERSION");
const TOKEN_FILE: &str = "service-token";
const USER_SID_FILE: &str = "service-user-sid";
const CORE_STATE_FILE: &str = "service-core-state.json";
const SERVICE_CORE_OWNER_FILE: &str = "service-core-owner.json";
const CORE_STATE_FORMAT_VERSION: u8 = 2;
const CORE_RECOVERY_STATE_FILE: &str = "service-core-recovery.json";
const CORE_RECOVERY_STATE_FORMAT_VERSION: u8 = 1;
const CORE_RECOVERY_FAILURE_WINDOW_SECS: u64 = 10 * 60;
const CORE_RECOVERY_HEALTHY_RESET_SECS: u64 = 60;
const CORE_RECOVERY_RETRY_DELAYS_SECS: [u64; 3] = [15, 30, 60];
const CORE_RECOVERY_MAX_FAILURES: u32 = 4;
const CORE_START_MAX_CANDIDATES: u32 = 4;
const CORE_RECOVERY_ERROR_MAX_CHARS: usize = 512;
const CORE_CONTROLLER_GRACE_SECS: u64 = 36;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "camelCase")]
pub enum ServiceCommand {
    Status,
    /// Development and validation only. This is authenticated Service IPC, not a GUI command.
    PortDiagnostics {
        port: u16,
    },
    Start,
    Stop,
    Reload,
    CoreCheck,
    CoreInstall,
    ApplyProfile {
        #[serde(rename = "profileId")]
        profile_id: String,
    },
    TunSetEnabled {
        enabled: bool,
        #[serde(rename = "profileId")]
        profile_id: Option<String>,
        #[serde(rename = "systemProxyEnabled")]
        system_proxy_enabled: bool,
    },
    #[cfg(feature = "validation-fault-injection")]
    ValidationCrashManagedCore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceRequest {
    #[serde(default)]
    pub request_id: u64,
    pub protocol_version: u32,
    pub client_version: String,
    pub token: String,
    pub command: ServiceCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceResponse {
    #[serde(default)]
    pub request_id: u64,
    pub protocol_version: u32,
    pub service_version: String,
    pub ok: bool,
    pub error: Option<String>,
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatusData {
    pub core: crate::mihomo::CoreStatus,
    pub core_update: crate::core_update::CoreUpdateStatus,
    pub running: bool,
    pub owns_core: bool,
    pub ownership_conflict: bool,
    pub admin: bool,
    pub tun_status: String,
    pub tun_message: Option<String>,
    pub tun_profile_id: Option<String>,
    pub tun_snapshot: Option<crate::tun::NetworkSnapshot>,
    #[serde(default)]
    pub desired_core_running: bool,
    #[serde(default)]
    pub core_recovery_message: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum UpdateServiceStatus {
    NotInstalled,
    Stopped,
    Running(Box<ServiceStatusData>),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceConnectionStatus {
    pub state: ServiceProjectionState,
    pub reachable: bool,
    pub protocol_version: u32,
    pub service_version: Option<String>,
    pub version_mismatch: bool,
    pub error: Option<String>,
    pub admin: bool,
    pub owns_core: bool,
    pub core_running: bool,
    pub ownership_conflict: bool,
    pub tun_status: Option<String>,
    pub tun_message: Option<String>,
    pub desired_core_running: bool,
    pub core_recovery_message: Option<String>,
    pub connectivity: ServiceConnectivity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceProjectionState {
    Running,
    Stopped,
    Starting,
    Reconnecting,
    Error,
}

impl ServiceConnectionStatus {
    fn disconnected_with(
        state: ServiceProjectionState,
        error: Option<String>,
        version_mismatch: bool,
        connectivity: ServiceConnectivity,
    ) -> Self {
        let core_recovery_message = if version_mismatch {
            error.clone()
        } else {
            None
        };
        Self {
            state,
            reachable: false,
            protocol_version: SERVICE_PROTOCOL_VERSION,
            service_version: None,
            version_mismatch,
            error,
            admin: false,
            owns_core: false,
            core_running: false,
            ownership_conflict: false,
            tun_status: None,
            tun_message: None,
            desired_core_running: false,
            core_recovery_message,
            connectivity,
        }
    }

    fn disconnected(
        state: ServiceProjectionState,
        error: Option<String>,
        version_mismatch: bool,
    ) -> Self {
        let connectivity = match state {
            ServiceProjectionState::Starting => ServiceConnectivity::ScmStarting,
            ServiceProjectionState::Reconnecting => ServiceConnectivity::Transient,
            ServiceProjectionState::Stopped => ServiceConnectivity::ServiceStopped,
            ServiceProjectionState::Error => {
                if version_mismatch {
                    ServiceConnectivity::ProtocolFailure
                } else {
                    ServiceConnectivity::CommandFailure
                }
            }
            ServiceProjectionState::Running => ServiceConnectivity::Ready,
        };
        Self::disconnected_with(state, error, version_mismatch, connectivity)
    }
}

pub(crate) fn token_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join(TOKEN_FILE)
}

#[cfg(windows)]
mod windows_impl;

#[cfg(windows)]
pub use windows_impl::{
    ensure_install_token, ensure_install_user_sid, port_diagnostics, run_service_console,
    run_service_daemon,
};

#[cfg(windows)]
pub(crate) use windows_impl::{
    persisted_managed_core_pid, prepare_for_update, request_apply_profile, request_core,
    request_core_update, request_reload, request_service_status, request_service_status_for_update,
    request_tun, restore_for_lifecycle, resume_after_update_failure, service_tun_status,
    verify_stopped_for_update,
};

#[cfg(not(windows))]
pub(crate) fn persisted_managed_core_pid(_app: &AppHandle) -> Option<u32> {
    None
}

#[cfg(not(windows))]
pub(crate) async fn try_request(
    _app: &AppHandle,
    _command: ServiceCommand,
) -> crate::error::AppResult<Option<ServiceResponse>> {
    Ok(None)
}

#[cfg(not(windows))]
pub(crate) async fn service_tun_status(
    _app: &AppHandle,
) -> crate::error::AppResult<Option<crate::tun::TunStatusSnapshot>> {
    Ok(None)
}

#[cfg(not(windows))]
pub(crate) async fn request_core(
    _app: &AppHandle,
    _command: ServiceCommand,
) -> crate::error::AppResult<Option<crate::mihomo::CoreStatus>> {
    Ok(None)
}

#[cfg(not(windows))]
pub(crate) async fn request_core_update(
    _app: &AppHandle,
    _command: ServiceCommand,
) -> crate::error::AppResult<Option<crate::core_update::CoreUpdateStatus>> {
    Ok(None)
}

#[cfg(not(windows))]
pub(crate) async fn request_service_status(
    _app: &AppHandle,
) -> crate::error::AppResult<Option<ServiceStatusData>> {
    Ok(None)
}

#[cfg(not(windows))]
pub(crate) async fn request_service_status_for_update(
    _app: &AppHandle,
) -> crate::error::AppResult<UpdateServiceStatus> {
    Ok(UpdateServiceStatus::NotInstalled)
}

#[cfg(not(windows))]
pub(crate) async fn request_reload(_app: &AppHandle) -> crate::error::AppResult<Option<Value>> {
    Ok(None)
}

#[cfg(not(windows))]
pub(crate) async fn request_apply_profile(
    _app: &AppHandle,
    _profile_id: &str,
) -> crate::error::AppResult<Option<crate::config::ConfigApplyResult>> {
    Ok(None)
}

#[cfg(not(windows))]
pub(crate) async fn restore_for_lifecycle(_app: &AppHandle) -> crate::error::AppResult<()> {
    Ok(())
}

#[cfg(not(windows))]
pub(crate) async fn prepare_for_update(_app: &AppHandle) -> crate::error::AppResult<()> {
    Ok(())
}

#[cfg(not(windows))]
pub(crate) async fn resume_after_update_failure(
    _app: &AppHandle,
    _should_restart: bool,
) -> crate::error::AppResult<()> {
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn verify_stopped_for_update() -> crate::error::AppResult<()> {
    Ok(())
}

#[cfg(not(windows))]
#[tauri::command]
pub async fn service_status_command(
    _app: AppHandle,
) -> Result<ServiceConnectionStatus, crate::error::AppError> {
    Ok(ServiceConnectionStatus::disconnected(
        ServiceProjectionState::Stopped,
        None,
        false,
    ))
}

#[cfg(windows)]
#[tauri::command]
pub async fn service_status_command(
    app: AppHandle,
) -> Result<ServiceConnectionStatus, crate::error::AppError> {
    windows_impl::service_status(app)
        .await
        .map_err(crate::error::AppError::service)
}

#[cfg(all(windows, feature = "validation-fault-injection"))]
#[tauri::command]
pub async fn validation_crash_managed_core(
    app: AppHandle,
) -> Result<Value, crate::error::AppError> {
    windows_impl::validation_crash_managed_core(app)
        .await
        .map_err(crate::error::AppError::service)
}

#[cfg(all(not(windows), feature = "validation-fault-injection"))]
#[tauri::command]
pub async fn validation_crash_managed_core(
    _app: AppHandle,
) -> Result<Value, crate::error::AppError> {
    Err(crate::error::AppError::service(
        "受管 Mihomo 故障注入仅支持 Windows Service 验收构建",
    ))
}
