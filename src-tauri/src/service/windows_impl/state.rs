use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ServiceTunData {
    pub(crate) status: String,
    pub(crate) message: Option<String>,
    pub(crate) admin: bool,
    pub(crate) profile_id: Option<String>,
    pub(crate) snapshot: Option<crate::tun::NetworkSnapshot>,
}
impl ServiceTunData {
    pub(crate) fn into_snapshot(self) -> crate::tun::TunStatusSnapshot {
        let status = match self.status.as_str() {
            "disabled" => crate::tun::TunStatus::Disabled,
            "starting" => crate::tun::TunStatus::Starting,
            "running" => crate::tun::TunStatus::Running,
            "stopping" => crate::tun::TunStatus::Stopping,
            _ => crate::tun::TunStatus::Error,
        };
        crate::tun::TunStatusSnapshot {
            status,
            message: self.message,
            admin: self.admin,
            profile_id: self.profile_id,
            snapshot: self.snapshot,
            desired_enabled: status != crate::tun::TunStatus::Disabled,
            actual_state: crate::tun::tun_state_for_status(status).0,
            owner: crate::tun::tun_state_for_status(status).1,
            external_detected: false,
            projection: match status {
                crate::tun::TunStatus::Starting => {
                    crate::reconciliation::TunProjectionState::Enabling
                }
                crate::tun::TunStatus::Running => crate::reconciliation::TunProjectionState::On,
                crate::tun::TunStatus::Stopping => {
                    crate::reconciliation::TunProjectionState::Disabling
                }
                crate::tun::TunStatus::Error => crate::reconciliation::TunProjectionState::Error,
                crate::tun::TunStatus::Disabled => crate::reconciliation::TunProjectionState::Off,
            },
        }
    }
}
pub(crate) struct ServiceTunState {
    pub(crate) status: crate::tun::TunStatus,
    pub(crate) message: Option<String>,
    pub(crate) profile_id: Option<String>,
    pub(crate) previous_override: Option<String>,
    pub(crate) snapshot: Option<crate::tun::NetworkSnapshot>,
}
impl Default for ServiceTunState {
    fn default() -> Self {
        Self {
            status: crate::tun::TunStatus::Disabled,
            message: None,
            profile_id: None,
            previous_override: None,
            snapshot: None,
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedServiceTunState {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_previous_override"
    )]
    pub(crate) previous_override: Option<String>,
    pub(crate) profile_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snapshot: Option<crate::tun::NetworkSnapshot>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TunRuntimeRestorePath<'a> {
    ActiveRuntime,
    LegacyOverride(&'a str),
}
pub(crate) fn normalize_previous_override(previous_override: Option<String>) -> Option<String> {
    previous_override.filter(|content| !content.trim().is_empty())
}
pub(crate) fn deserialize_previous_override<'de, D>(
    deserializer: D,
) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(normalize_previous_override)
}
pub(crate) fn tun_runtime_restore_path(
    previous_override: Option<&str>,
) -> TunRuntimeRestorePath<'_> {
    match previous_override {
        Some(content) if !content.trim().is_empty() => {
            TunRuntimeRestorePath::LegacyOverride(content)
        }
        _ => TunRuntimeRestorePath::ActiveRuntime,
    }
}
pub(crate) fn controller_reload_diagnostic_stage(error: &str) -> &'static str {
    if error.starts_with("Mihomo Controller 拒绝请求") {
        "controller-reload"
    } else {
        "controller-communication"
    }
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedCoreState {
    #[serde(default)]
    pub(crate) format_version: u8,
    pub(crate) desired_running: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoreRecoveryMode {
    Active,
    BackingOff,
    Suspended,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CoreRecoveryState {
    pub(crate) failure_count: u32,
    pub(crate) last_failure_at: Option<u64>,
    pub(crate) next_retry_at: Option<u64>,
    pub(crate) healthy_since: Option<u64>,
    pub(crate) suspended: bool,
    pub(crate) last_error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedCoreRecoveryState {
    #[serde(default)]
    pub(crate) format_version: u8,
    #[serde(default)]
    pub(crate) failure_count: u32,
    #[serde(default)]
    pub(crate) last_failure_at: Option<u64>,
    #[serde(default)]
    pub(crate) next_retry_at: Option<u64>,
    #[serde(default)]
    pub(crate) healthy_since: Option<u64>,
    #[serde(default)]
    pub(crate) suspended: bool,
    #[serde(default)]
    pub(crate) last_error: Option<String>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ControllerGraceState {
    pub(crate) managed_pid: Option<u32>,
    pub(crate) started_at: Option<u64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ControllerGraceDecision {
    Started,
    Waiting { remaining_secs: u64 },
    Expired,
}
impl ControllerGraceState {
    pub(crate) fn observe_unavailable(
        &mut self,
        now: u64,
        managed_pid: u32,
    ) -> ControllerGraceDecision {
        if self.managed_pid != Some(managed_pid) {
            *self = Self {
                managed_pid: Some(managed_pid),
                started_at: Some(now),
            };
            return ControllerGraceDecision::Started;
        }
        let Some(started_at) = self.started_at.as_ref() else {
            self.started_at = Some(now);
            return ControllerGraceDecision::Started;
        };
        let elapsed = now.saturating_sub(*started_at);
        if elapsed >= CORE_CONTROLLER_GRACE_SECS {
            ControllerGraceDecision::Expired
        } else {
            ControllerGraceDecision::Waiting {
                remaining_secs: CORE_CONTROLLER_GRACE_SECS - elapsed,
            }
        }
    }
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}
pub(crate) fn controller_grace_eligible(
    process_alive: bool,
    ownership_valid: bool,
    readiness: mihomo::CoreReadiness,
) -> bool {
    process_alive
        && ownership_valid
        && matches!(readiness, mihomo::CoreReadiness::ControllerUnavailable)
}
pub(crate) fn core_readiness_failure_message(readiness: mihomo::CoreReadiness) -> String {
    match readiness {
        mihomo::CoreReadiness::Ready => "受管 Mihomo 已达到 Ready".to_string(),
        mihomo::CoreReadiness::ControllerUnavailable => {
            "受管 Mihomo Controller 暂时不可用".to_string()
        }
        mihomo::CoreReadiness::ControllerRejected => {
            "受管 Mihomo Controller 拒绝请求或认证失败".to_string()
        }
        mihomo::CoreReadiness::ControllerInvalid => {
            "受管 Mihomo Controller 返回无效响应".to_string()
        }
        mihomo::CoreReadiness::ListenerMissing => "受管 Mihomo mixed-port 监听器缺失".to_string(),
        mihomo::CoreReadiness::ListenerExternal => {
            "Mihomo mixed-port 由外部进程占用，拒绝进入 Controller grace".to_string()
        }
        mihomo::CoreReadiness::ListenerUnknown => {
            "无法确认 Mihomo mixed-port 所有权，拒绝进入 Controller grace".to_string()
        }
        mihomo::CoreReadiness::ControllerExternal => {
            "Mihomo Controller 由外部进程占用，拒绝进入 Controller grace".to_string()
        }
        mihomo::CoreReadiness::ControllerUnknown => {
            "无法确认 Mihomo Controller 所有权，拒绝进入 Controller grace".to_string()
        }
    }
}
impl CoreRecoveryState {
    pub(crate) fn from_persisted(persisted: PersistedCoreRecoveryState, now: u64) -> (Self, bool) {
        if persisted.format_version != CORE_RECOVERY_STATE_FORMAT_VERSION
            || (persisted.failure_count == 0 && persisted.suspended)
            || persisted.failure_count > CORE_RECOVERY_MAX_FAILURES
            || (persisted.failure_count > 0 && persisted.last_failure_at.is_none())
            || persisted
                .last_failure_at
                .is_some_and(|last_failure_at| last_failure_at > now)
            || persisted
                .healthy_since
                .is_some_and(|healthy_since| healthy_since > now)
        {
            return (Self::default(), true);
        }
        let mut state = Self {
            failure_count: persisted.failure_count,
            last_failure_at: persisted.last_failure_at,
            next_retry_at: persisted.next_retry_at,
            healthy_since: persisted.healthy_since,
            suspended: persisted.suspended,
            last_error: persisted
                .last_error
                .as_deref()
                .map(bounded_core_recovery_error),
        };
        let original = state.clone();
        if state.failure_count == 0
            || state
                .last_failure_at
                .is_some_and(|last| now.saturating_sub(last) >= CORE_RECOVERY_FAILURE_WINDOW_SECS)
            || state.healthy_since.is_some_and(|healthy_since| {
                now.saturating_sub(healthy_since) >= CORE_RECOVERY_HEALTHY_RESET_SECS
            })
        {
            state = Self::default();
        } else if state.failure_count == CORE_RECOVERY_MAX_FAILURES {
            state.suspended = true;
            state.next_retry_at = None;
        }
        (state.clone(), state != original)
    }
    pub(crate) fn expired(&self, now: u64) -> bool {
        self.last_failure_at
            .is_some_and(|last| now.saturating_sub(last) >= CORE_RECOVERY_FAILURE_WINDOW_SECS)
    }
    pub(crate) fn reset_if_expired(&mut self, now: u64) -> bool {
        if !self.expired(now) {
            return false;
        }
        *self = Self::default();
        true
    }
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
    pub(crate) fn to_persisted(&self) -> PersistedCoreRecoveryState {
        PersistedCoreRecoveryState {
            format_version: CORE_RECOVERY_STATE_FORMAT_VERSION,
            failure_count: self.failure_count,
            last_failure_at: self.last_failure_at,
            next_retry_at: self.next_retry_at,
            healthy_since: self.healthy_since,
            suspended: self.suspended,
            last_error: self.last_error.clone(),
        }
    }
    pub(crate) fn mode(&self, now: u64) -> CoreRecoveryMode {
        if self.suspended {
            CoreRecoveryMode::Suspended
        } else if self.next_retry_at.is_some_and(|retry_at| retry_at > now) {
            CoreRecoveryMode::BackingOff
        } else {
            CoreRecoveryMode::Active
        }
    }
    pub(crate) fn can_attempt(&self, now: u64) -> bool {
        matches!(self.mode(now), CoreRecoveryMode::Active)
    }
    pub(crate) fn record_failure(&mut self, now: u64, error: &str) {
        self.reset_if_expired(now);
        self.failure_count = self
            .failure_count
            .saturating_add(1)
            .min(CORE_RECOVERY_MAX_FAILURES);
        self.last_failure_at = Some(now);
        self.healthy_since = None;
        self.last_error = Some(bounded_core_recovery_error(error));
        if self.failure_count >= CORE_RECOVERY_MAX_FAILURES {
            self.suspended = true;
            self.next_retry_at = None;
        } else {
            let delay_index = (self.failure_count - 1) as usize;
            self.suspended = false;
            let delay = CORE_RECOVERY_RETRY_DELAYS_SECS
                .get(delay_index)
                .copied()
                .unwrap_or_else(|| {
                    *CORE_RECOVERY_RETRY_DELAYS_SECS
                        .last()
                        .expect("core recovery retry policy is non-empty")
                });
            self.next_retry_at = Some(now.saturating_add(delay));
        }
    }
    pub(crate) fn mark_ready(&mut self, now: u64) -> bool {
        if self.reset_if_expired(now) {
            return true;
        }
        if self.failure_count == 0 {
            return false;
        }
        self.next_retry_at = None;
        if self.healthy_since.is_none() {
            self.healthy_since = Some(now);
            return true;
        }
        if now.saturating_sub(self.healthy_since.unwrap_or(now)) >= CORE_RECOVERY_HEALTHY_RESET_SECS
        {
            *self = Self::default();
            return true;
        }
        false
    }
    pub(crate) fn retry_remaining_secs(&self, now: u64) -> Option<u64> {
        self.next_retry_at
            .filter(|retry_at| *retry_at > now)
            .map(|retry_at| retry_at - now)
    }
}
pub(crate) fn bounded_core_recovery_error(error: &str) -> String {
    error.chars().take(CORE_RECOVERY_ERROR_MAX_CHARS).collect()
}
pub(crate) fn recovery_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}
pub(crate) fn core_recovery_message(state: &CoreRecoveryState, now: u64) -> Option<String> {
    if state.failure_count == 0 || state.expired(now) || state.healthy_since.is_some() {
        return None;
    }
    let detail = state
        .last_error
        .as_deref()
        .map(|error| format!("：{error}"))
        .unwrap_or_default();
    match state.mode(now) {
        CoreRecoveryMode::Suspended => Some(format!(
            "Mihomo 反复启动失败，自动恢复已暂停，请手动重试{detail}"
        )),
        CoreRecoveryMode::BackingOff => Some(format!(
            "Mihomo 自动恢复退避中，约 {} 秒后重试{detail}",
            state.retry_remaining_secs(now).unwrap_or_default()
        )),
        CoreRecoveryMode::Active if state.failure_count > 0 => Some(format!(
            "Mihomo 正在自动恢复（第 {} / {} 次失败）{detail}",
            state.failure_count, CORE_RECOVERY_MAX_FAILURES
        )),
        CoreRecoveryMode::Active => None,
    }
}
pub(crate) fn read_core_recovery_state(
    data_dir: &Path,
    now: u64,
) -> Result<(CoreRecoveryState, bool), String> {
    let path = data_dir.join(CORE_RECOVERY_STATE_FILE);
    let Some(content) = config::read_text_file_at(&path, "读取 Service Core 恢复状态")?
    else {
        return Ok((CoreRecoveryState::default(), false));
    };
    let persisted = serde_json::from_str::<PersistedCoreRecoveryState>(&content)
        .map_err(|error| format!("Service Core 恢复状态损坏：{error}"))?;
    Ok(CoreRecoveryState::from_persisted(persisted, now))
}
pub(crate) fn persist_core_recovery_state(
    data_dir: &Path,
    state: &CoreRecoveryState,
) -> Result<(), String> {
    let path = data_dir.join(CORE_RECOVERY_STATE_FILE);
    if state.failure_count == 0 {
        return config::remove_file(&path, "清理 Service Core 恢复状态").map_err(String::from);
    }
    let bytes =
        serde_json::to_vec_pretty(&state.to_persisted()).map_err(|error| error.to_string())?;
    write_atomic(&path, &bytes).map_err(String::from)
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedServiceCoreOwner {
    pub(crate) owner: String,
    pub(crate) pid: u32,
}
pub(crate) fn read_persisted_service_core_pid_at(data_dir: &Path) -> Option<u32> {
    let path = data_dir.join(SERVICE_CORE_OWNER_FILE);
    let content = config::read_text_file_at(&path, "读取 Service Core owner").ok()??;
    let state = serde_json::from_str::<PersistedServiceCoreOwner>(&content).ok()?;
    (state.owner == "service" && state.pid != 0).then_some(state.pid)
}
pub(crate) fn persisted_managed_core_pid(app: &AppHandle) -> Option<u32> {
    let data_dir = app.path().app_data_dir().ok()?;
    read_persisted_service_core_pid_at(&data_dir)
}
pub(crate) fn persist_service_core_owner(data_dir: &Path, pid: u32) -> Result<(), String> {
    let bytes = serde_json::to_vec(&PersistedServiceCoreOwner {
        owner: "service".to_string(),
        pid,
    })
    .map_err(|error| error.to_string())?;
    write_atomic(&data_dir.join(SERVICE_CORE_OWNER_FILE), &bytes).map_err(String::from)
}
pub(crate) fn clear_service_core_owner_if_matches(data_dir: &Path, pid: u32) -> Result<(), String> {
    if read_persisted_service_core_pid_at(data_dir) == Some(pid) {
        config::remove_file(
            &data_dir.join(SERVICE_CORE_OWNER_FILE),
            "清理 Service Core owner",
        )?;
    }
    Ok(())
}
pub(crate) fn read_desired_core_state(data_dir: &Path) -> Result<bool, String> {
    let path = data_dir.join(CORE_STATE_FILE);
    let Some(content) = config::read_text_file_at(&path, "读取 Service Mihomo 期望状态")?
    else {
        // Core is a Service-owned prerequisite. A missing legacy state file
        // therefore means the default desired state is Ready, not stopped.
        return Ok(true);
    };
    let state = serde_json::from_str::<PersistedCoreState>(&content)
        .map_err(|e| format!("Service Mihomo 期望状态损坏：{e}"))?;
    // V0.9 makes Core Ready the normal product default. State files written
    // before this format version came from the old primary Start/Stop UI, so
    // they must not keep a newly upgraded Service permanently stopped.
    if state.format_version < CORE_STATE_FORMAT_VERSION {
        return Ok(true);
    }
    Ok(state.desired_running)
}
