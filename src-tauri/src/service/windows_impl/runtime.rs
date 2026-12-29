use super::*;

pub(crate) struct ServiceRuntime {
    pub(crate) data_dir: PathBuf,
    pub(crate) mihomo_path: PathBuf,
    pub(crate) child: Mutex<Option<Child>>,
    pub(crate) job: JobGuard,
    pub(crate) tun: Mutex<ServiceTunState>,
    pub(crate) desired_core_running: Mutex<bool>,
    pub(crate) core_recovery: Mutex<CoreRecoveryState>,
    pub(crate) core_recovery_message: Mutex<Option<String>>,
    pub(crate) controller_grace: Mutex<ControllerGraceState>,
    pub(crate) controller_grace_message: Mutex<Option<String>>,
    pub(crate) core_exit_pending: Mutex<bool>,
    pub(crate) pending_tun_profile: Mutex<Option<String>>,
    pub(crate) outbound_compatibility: Mutex<outbound::OutboundCompatibility>,
    pub(crate) core_transition: AsyncMutex<()>,
    pub(crate) tun_transition: AsyncMutex<()>,
    pub(crate) core_update: Mutex<crate::core_update::CoreUpdateStatus>,
    pub(crate) core_update_transition: AsyncMutex<()>,
}
impl ServiceRuntime {
    pub(crate) fn new(data_dir: PathBuf, mihomo_path: PathBuf) -> crate::error::AppResult<Self> {
        fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
        crate::core_update::recover_orphaned_backup(&mihomo_path)?;
        let _ = ensure_token(&data_dir)?;
        let desired_core_running = read_desired_core_state(&data_dir).unwrap_or_else(|error| {
            crate::diagnostics::warn(
                "service",
                format!("读取 Service Mihomo 期望状态失败：{error}"),
            );
            false
        });
        let now = recovery_now();
        let core_recovery = match read_core_recovery_state(&data_dir, now) {
            Ok((state, should_clear)) => {
                if should_clear {
                    if let Err(error) =
                        persist_core_recovery_state(&data_dir, &CoreRecoveryState::default())
                    {
                        crate::diagnostics::warn(
                            "service",
                            format!("清理过期 Service Core 恢复状态失败：{error}"),
                        );
                    }
                }
                state
            }
            Err(error) => {
                crate::diagnostics::warn(
                    "service",
                    format!("读取 Service Core 恢复状态失败，已重置：{error}"),
                );
                if let Err(reset_error) =
                    persist_core_recovery_state(&data_dir, &CoreRecoveryState::default())
                {
                    crate::diagnostics::error(
                        "service",
                        format!("重置 Service Core 恢复状态失败：{reset_error}"),
                    );
                }
                CoreRecoveryState::default()
            }
        };
        let initial_recovery_message = core_recovery_message(&core_recovery, now);
        Ok(Self {
            data_dir,
            mihomo_path,
            child: Mutex::new(None),
            job: JobGuard::new()?,
            tun: Mutex::new(ServiceTunState::default()),
            desired_core_running: Mutex::new(desired_core_running),
            core_recovery: Mutex::new(core_recovery),
            core_recovery_message: Mutex::new(initial_recovery_message),
            controller_grace: Mutex::new(ControllerGraceState::default()),
            controller_grace_message: Mutex::new(None),
            core_exit_pending: Mutex::new(false),
            pending_tun_profile: Mutex::new(None),
            outbound_compatibility: Mutex::new(outbound::resolve().unwrap_or_default()),
            core_transition: AsyncMutex::const_new(()),
            tun_transition: AsyncMutex::const_new(()),
            core_update: Mutex::new(crate::core_update::CoreUpdateStatus::default()),
            core_update_transition: AsyncMutex::const_new(()),
        })
    }
    pub(crate) fn config_path(&self) -> PathBuf {
        config::config_path_at(&self.data_dir)
    }
    pub(crate) fn service_tun_path(&self) -> PathBuf {
        self.data_dir.join("service-tun-state.json")
    }
    pub(crate) fn core_state_path(&self) -> PathBuf {
        self.data_dir.join(CORE_STATE_FILE)
    }
    pub(crate) fn desired_core_running(&self) -> crate::error::AppResult<bool> {
        self.desired_core_running
            .lock()
            .map(|desired| *desired)
            .map_err(|_| crate::error::AppError::from("Service Mihomo 期望状态锁异常".to_string()))
    }
    pub(crate) fn set_desired_core_running(&self, desired: bool) -> crate::error::AppResult<()> {
        let mut current = self
            .desired_core_running
            .lock()
            .map_err(|_| "Service Mihomo 期望状态锁异常")?;
        *current = desired;
        let state = PersistedCoreState {
            format_version: CORE_STATE_FORMAT_VERSION,
            desired_running: desired,
        };
        let bytes = serde_json::to_vec_pretty(&state).map_err(|e| e.to_string())?;
        write_atomic(&self.core_state_path(), &bytes)
    }
    pub(crate) fn core_recovery_message(&self) -> crate::error::AppResult<Option<String>> {
        self.core_recovery_message
            .lock()
            .map(|message| message.clone())
            .map_err(|_| crate::error::AppError::from("Service Mihomo 恢复状态锁异常".to_string()))
    }
    pub(crate) fn set_core_recovery_message(
        &self,
        message: Option<String>,
    ) -> crate::error::AppResult<()> {
        *self
            .core_recovery_message
            .lock()
            .map_err(|_| "Service Mihomo 恢复状态锁异常")? = message;
        Ok(())
    }
    pub(crate) fn set_controller_grace_message(
        &self,
        message: Option<String>,
    ) -> crate::error::AppResult<()> {
        *self
            .controller_grace_message
            .lock()
            .map_err(|_| "Service Mihomo Controller grace 状态锁异常")? = message;
        Ok(())
    }
    pub(crate) fn clear_controller_grace(&self) -> crate::error::AppResult<()> {
        self.controller_grace
            .lock()
            .map_err(|_| "Service Mihomo Controller grace 锁异常")?
            .reset();
        self.set_controller_grace_message(None)
    }
    pub(crate) fn observe_controller_unavailable(
        &self,
        now: u64,
        managed_pid: u32,
    ) -> crate::error::AppResult<ControllerGraceDecision> {
        let decision = self
            .controller_grace
            .lock()
            .map_err(|_| "Service Mihomo Controller grace 锁异常")?
            .observe_unavailable(now, managed_pid);
        let message = match decision {
            ControllerGraceDecision::Started
            | ControllerGraceDecision::Waiting { remaining_secs: _ } => {
                let remaining_secs = match decision {
                    ControllerGraceDecision::Started => CORE_CONTROLLER_GRACE_SECS,
                    ControllerGraceDecision::Waiting { remaining_secs } => remaining_secs,
                    ControllerGraceDecision::Expired => 0,
                };
                Some(format!(
                    "受管 Mihomo 仍在运行，但 Controller 暂时不可用，正在重试（约 {remaining_secs} 秒）"
                ))
            }
            ControllerGraceDecision::Expired => None,
        };
        self.set_controller_grace_message(message)?;
        Ok(decision)
    }
    pub(crate) fn recovery_projection_message(&self) -> crate::error::AppResult<Option<String>> {
        if let Some(message) = self
            .controller_grace_message
            .lock()
            .map_err(|_| "Service Mihomo Controller grace 状态锁异常")?
            .clone()
        {
            return Ok(Some(message));
        }
        self.core_recovery_message()
    }
    pub(crate) fn persist_core_recovery(
        &self,
        state: &CoreRecoveryState,
    ) -> crate::error::AppResult<()> {
        persist_core_recovery_state(&self.data_dir, state)
    }
    pub(crate) fn reset_core_recovery(&self) -> crate::error::AppResult<()> {
        let state = {
            let mut current = self
                .core_recovery
                .lock()
                .map_err(|_| "Service Mihomo 恢复策略锁异常")?;
            current.reset();
            current.clone()
        };
        self.persist_core_recovery(&state)?;
        self.set_core_recovery_message(None)
    }
    pub(crate) fn recovery_can_attempt(&self, now: u64) -> crate::error::AppResult<bool> {
        let (state, expired) = {
            let mut current = self
                .core_recovery
                .lock()
                .map_err(|_| "Service Mihomo 恢复策略锁异常")?;
            let expired = current.reset_if_expired(now);
            (current.clone(), expired)
        };
        if expired {
            self.persist_core_recovery(&state)?;
            self.set_core_recovery_message(None)?;
            return Ok(true);
        }
        let can_attempt = state.can_attempt(now);
        if !can_attempt {
            self.set_core_recovery_message(core_recovery_message(&state, now))?;
        }
        Ok(can_attempt)
    }
    pub(crate) fn record_core_recovery_failure(&self, error: &str) -> crate::error::AppResult<()> {
        let now = recovery_now();
        let state = {
            let mut current = self
                .core_recovery
                .lock()
                .map_err(|_| "Service Mihomo 恢复策略锁异常")?;
            current.record_failure(now, error);
            current.clone()
        };
        self.persist_core_recovery(&state)?;
        self.set_core_recovery_message(core_recovery_message(&state, now))
    }
    pub(crate) fn observe_core_ready(&self) -> crate::error::AppResult<()> {
        let now = recovery_now();
        let (state, changed) = {
            let mut current = self
                .core_recovery
                .lock()
                .map_err(|_| "Service Mihomo 恢复策略锁异常")?;
            let changed = current.mark_ready(now);
            (current.clone(), changed)
        };
        if changed {
            self.persist_core_recovery(&state)?;
        }
        self.set_core_recovery_message(None)
    }
    pub(crate) fn take_core_exit_pending(&self) -> crate::error::AppResult<bool> {
        let mut pending = self
            .core_exit_pending
            .lock()
            .map_err(|_| "Service Mihomo 退出状态锁异常")?;
        let exited = *pending;
        *pending = false;
        Ok(exited)
    }
    pub(crate) fn clear_core_exit_pending(&self) -> crate::error::AppResult<()> {
        *self
            .core_exit_pending
            .lock()
            .map_err(|_| "Service Mihomo 退出状态锁异常")? = false;
        Ok(())
    }
    pub(crate) fn read_tun_persisted(
        &self,
    ) -> crate::error::AppResult<Option<PersistedServiceTunState>> {
        let path = self.service_tun_path();
        let Some(content) = config::read_text_file_at(&path, "读取 Service TUN 恢复状态")?
        else {
            return Ok(None);
        };
        serde_json::from_str(&content)
            .map(Some)
            .map_err(|e| crate::error::AppError::from(e.to_string()))
    }
    pub(crate) fn set_recovery_error(&self, error: String) -> crate::error::AppResult<()> {
        let mut tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
        tun.status = crate::tun::TunStatus::Error;
        tun.message = Some(format!("Service TUN 启动恢复失败：{error}"));
        Ok(())
    }
    pub(crate) fn write_tun_persisted(&self) -> crate::error::AppResult<()> {
        let tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
        let state = PersistedServiceTunState {
            previous_override: normalize_previous_override(tun.previous_override.clone()),
            profile_id: tun.profile_id.clone().ok_or_else(|| {
                crate::error::AppError::from("Service TUN 缺少恢复用 Profile".to_string())
            })?,
            snapshot: tun.snapshot.clone(),
        };
        let path = self.service_tun_path();
        let bytes = serde_json::to_vec_pretty(&state).map_err(|e| e.to_string())?;
        write_atomic(&path, &bytes)
    }
    pub(crate) fn ensure_profile_apply_allowed(&self) -> crate::error::AppResult<()> {
        let status = self
            .tun
            .lock()
            .map_err(|_| "Service TUN 状态锁异常")?
            .status;
        match status {
            crate::tun::TunStatus::Disabled | crate::tun::TunStatus::Running => Ok(()),
            crate::tun::TunStatus::Starting | crate::tun::TunStatus::Stopping => {
                Err(("Service TUN 正在切换，暂时不能应用 Profile".to_string()).into())
            }
            crate::tun::TunStatus::Error if self.has_tun_recovery() => {
                Err(("Service TUN 正在等待恢复，暂时不能应用 Profile".to_string()).into())
            }
            crate::tun::TunStatus::Error => Ok(()),
        }
    }
    pub(crate) fn rebind_tun_profile(&self, profile_id: &str) -> crate::error::AppResult<()> {
        let previous_profile_id = {
            let mut tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
            if tun.status == crate::tun::TunStatus::Disabled {
                return Ok(());
            }
            if tun.status != crate::tun::TunStatus::Running {
                return Err(
                    ("Service TUN 正在切换或等待恢复，暂时不能应用 Profile".to_string()).into(),
                );
            }
            let previous_profile_id = tun.profile_id.clone();
            tun.profile_id = Some(profile_id.to_string());
            previous_profile_id
        };
        if let Err(error) = self.write_tun_persisted() {
            if let Ok(mut tun) = self.tun.lock() {
                tun.profile_id = previous_profile_id;
            }
            return Err((format!("更新 Service TUN 显示 Profile 失败：{error}")).into());
        }
        Ok(())
    }
    pub(crate) fn clear_tun_persisted(&self) -> crate::error::AppResult<()> {
        let path = self.service_tun_path();
        config::remove_file(&path, "删除 Service TUN 恢复状态")
    }
    pub(crate) fn has_tun_recovery(&self) -> bool {
        fs::symlink_metadata(self.service_tun_path()).is_ok()
            || self
                .tun
                .lock()
                .ok()
                .is_some_and(|tun| tun.profile_id.is_some())
    }
    pub(crate) fn tun_data(&self) -> crate::error::AppResult<ServiceTunData> {
        let tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
        Ok(ServiceTunData {
            status: match tun.status {
                crate::tun::TunStatus::Disabled => "disabled",
                crate::tun::TunStatus::Starting => "starting",
                crate::tun::TunStatus::Running => "running",
                crate::tun::TunStatus::Stopping => "stopping",
                crate::tun::TunStatus::Error => "error",
            }
            .to_string(),
            message: tun.message.clone(),
            admin: is_admin(),
            profile_id: tun.profile_id.clone(),
            snapshot: tun.snapshot.clone(),
        })
    }
    pub(crate) fn refresh_child(&self) -> crate::error::AppResult<()> {
        let mut child = self.child.lock().map_err(|_| "Service Mihomo 状态锁异常")?;
        let mut exited = false;
        if let Some(process) = child.as_mut() {
            if process.try_wait().map_err(|e| e.to_string())?.is_some() {
                let managed_pid = process.id();
                *child = None;
                clear_service_core_owner_if_matches(&self.data_dir, managed_pid)?;
                exited = true;
            }
        }
        drop(child);
        if exited {
            *self
                .core_exit_pending
                .lock()
                .map_err(|_| "Service Mihomo 退出状态锁异常")? = true;
        }
        Ok(())
    }
    #[cfg(feature = "validation-fault-injection")]
    pub(crate) async fn validation_crash_managed_core(&self) -> crate::error::AppResult<Value> {
        let _core_transition = self.core_transition.lock().await;
        let _transition = self.tun_transition.lock().await;
        self.refresh_child()?;
        let mut child = self.child.lock().map_err(|_| "Service Mihomo 状态锁异常")?;
        let process = child.as_mut().ok_or_else(|| {
            crate::error::AppError::from("Service 当前没有可注入故障的受管 Mihomo".to_string())
        })?;
        let managed_pid = process.id();
        process
            .kill()
            .map_err(|error| format!("注入受管 Mihomo 异常退出失败：{error}"))?;
        clear_service_core_owner_if_matches(&self.data_dir, managed_pid)?;
        Ok(json!({
            "triggered": true,
            "managedPid": managed_pid,
            "managedExecutablePath": self.mihomo_path,
        }))
    }
    pub(crate) fn owns_core(&self) -> crate::error::AppResult<bool> {
        self.refresh_child()?;
        Ok(self
            .child
            .lock()
            .map_err(|_| "Service Mihomo 状态锁异常")?
            .is_some())
    }
    pub(crate) fn managed_core_pid(&self) -> crate::error::AppResult<Option<u32>> {
        self.refresh_child()?;
        Ok(self
            .child
            .lock()
            .map_err(|_| "Service Mihomo 状态锁异常")?
            .as_ref()
            .map(Child::id))
    }
    pub(crate) fn managed_core_identity_valid(
        &self,
        managed_pid: u32,
    ) -> crate::error::AppResult<bool> {
        let child_pid = self
            .child
            .lock()
            .map_err(|_| "Service Mihomo 状态锁异常")?
            .as_ref()
            .map(Child::id);
        Ok(child_pid == Some(managed_pid)
            && read_persisted_service_core_pid_at(&self.data_dir) == Some(managed_pid))
    }
    pub(crate) async fn owned_core_ready(&self) -> crate::error::AppResult<bool> {
        let Some(managed_pid) = self.managed_core_pid()? else {
            return Ok(false);
        };
        let (configured_mixed_port, _) = self.runtime_config()?;
        let mixed_port =
            config::actual_runtime_mixed_port_at(&self.data_dir).unwrap_or(configured_mixed_port);
        mihomo::core_ready_for_pid(mixed_port, managed_pid).await
    }
    pub(crate) fn stop_owned_child_for_retry(&self) -> crate::error::AppResult<()> {
        if let Some(mut child) = self
            .child
            .lock()
            .map_err(|_| "Service Mihomo 状态锁异常")?
            .take()
        {
            let managed_pid = child.id();
            let _ = child.kill();
            let _ = child.wait();
            clear_service_core_owner_if_matches(&self.data_dir, managed_pid)?;
        }
        Ok(())
    }
    pub(crate) fn default_config(&self) -> crate::error::AppResult<()> {
        if self.config_path().exists() {
            return Ok(());
        }
        let yaml = format!(
            r#"mixed-port: 7890
allow-lan: false
bind-address: 127.0.0.1
mode: rule
log-level: info
ipv6: true
external-controller: {controller}
secret: "{secret}"

proxies: []

proxy-groups:
  - name: PROXY
    type: select
    proxies:
      - DIRECT

rules:
  - MATCH,PROXY
"#,
            controller = mihomo::CONTROLLER,
            secret = mihomo::secret(),
        );
        write_atomic(&self.config_path(), yaml.as_bytes())
    }
    pub(crate) fn refresh_outbound_compatibility(&self) -> crate::error::AppResult<bool> {
        let current = outbound::resolve()?;
        let mut previous = self
            .outbound_compatibility
            .lock()
            .map_err(|_| "Service outbound compatibility 状态锁异常")?;
        if *previous == current {
            return Ok(false);
        }
        *previous = current;
        Ok(true)
    }
    pub(crate) fn runtime_config(&self) -> crate::error::AppResult<(u16, String)> {
        #[derive(Deserialize)]
        struct RuntimeConfig {
            #[serde(rename = "mixed-port")]
            mixed_port: Option<u16>,
            mode: Option<String>,
        }
        let Some(content) = config::read_text_file_at(&self.config_path(), "读取 Service 配置")?
        else {
            return Ok((7890, "rule".to_string()));
        };
        let value = serde_yaml::from_str::<RuntimeConfig>(&content).map_err(|e| e.to_string())?;
        Ok((
            value.mixed_port.unwrap_or(7890),
            value.mode.unwrap_or_else(|| "rule".to_string()),
        ))
    }
    pub(crate) async fn core_status(&self) -> crate::error::AppResult<crate::mihomo::CoreStatus> {
        let managed_pid = self.managed_core_pid()?;
        let controller_ready = mihomo::is_running().await;
        let (configured_mixed_port, mode) = self.runtime_config()?;
        let mixed_port = if controller_ready {
            config::actual_runtime_mixed_port_at(&self.data_dir).unwrap_or(configured_mixed_port)
        } else {
            configured_mixed_port
        };
        let recovery_message = self.recovery_projection_message()?;
        let ready = match managed_pid {
            Some(managed_pid) => mihomo::core_ready_for_pid(mixed_port, managed_pid).await?,
            None => false,
        };
        let state = if ready {
            crate::mihomo::CoreUserState::Ready
        } else if managed_pid.is_some() {
            if recovery_message.is_some() {
                crate::mihomo::CoreUserState::Error
            } else {
                crate::mihomo::CoreUserState::Starting
            }
        } else if controller_ready {
            // A controller owned by another MioProxy runtime is an ownership
            // boundary, not a Service Core failure.
            crate::mihomo::CoreUserState::Stopped
        } else if self.desired_core_running()? {
            if recovery_message.is_some() {
                crate::mihomo::CoreUserState::Error
            } else {
                crate::mihomo::CoreUserState::Starting
            }
        } else {
            crate::mihomo::CoreUserState::Stopped
        };
        Ok(crate::mihomo::CoreStatus {
            state,
            running: ready,
            controller: mihomo::CONTROLLER.to_string(),
            config_path: config::mihomo_path_string(&self.config_path()),
            mixed_port,
            mode,
            recovery_message,
        })
    }
    pub(crate) fn core_update_status(
        &self,
    ) -> crate::error::AppResult<crate::core_update::CoreUpdateStatus> {
        self.core_update
            .lock()
            .map(|status| status.clone())
            .map_err(|_| crate::error::AppError::from("Service Core 更新状态锁异常".to_string()))
    }
    pub(crate) fn set_core_update_status(
        &self,
        status: crate::core_update::CoreUpdateStatus,
    ) -> crate::error::AppResult<crate::core_update::CoreUpdateStatus> {
        let mut current = self
            .core_update
            .lock()
            .map_err(|_| "Service Core 更新状态锁异常")?;
        *current = status.clone();
        Ok(status)
    }
    pub(crate) async fn running_core_version() -> Option<String> {
        mihomo::api_get("/version").await.ok().and_then(|value| {
            value
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
    }
    pub(crate) async fn core_check(
        &self,
    ) -> crate::error::AppResult<crate::core_update::CoreUpdateStatus> {
        let current = Self::running_core_version().await;
        self.set_core_update_status(crate::core_update::CoreUpdateStatus {
            current_version: current.clone(),
            available_version: None,
            asset_name: None,
            phase: crate::core_update::CoreUpdatePhase::Checking,
            error: None,
        })?;
        let result = crate::core_update::latest_release(current.as_deref()).await;
        match result {
            Ok(Some(release)) => {
                self.set_core_update_status(crate::core_update::CoreUpdateStatus {
                    current_version: current,
                    available_version: Some(release.version.to_string()),
                    asset_name: Some(release.asset_name),
                    phase: crate::core_update::CoreUpdatePhase::Available,
                    error: None,
                })
            }
            Ok(None) => self.set_core_update_status(crate::core_update::CoreUpdateStatus {
                current_version: current,
                available_version: None,
                asset_name: None,
                phase: crate::core_update::CoreUpdatePhase::Idle,
                error: None,
            }),
            Err(error) => self.set_core_update_status(crate::core_update::CoreUpdateStatus {
                current_version: current,
                available_version: None,
                asset_name: None,
                phase: crate::core_update::CoreUpdatePhase::Error,
                error: Some(error.message().to_string()),
            }),
        }
    }
    pub(crate) async fn core_install(
        &self,
    ) -> crate::error::AppResult<crate::core_update::CoreUpdateStatus> {
        let _update = self.core_update_transition.lock().await;
        let result = self.core_install_inner().await;
        if let Err(error) = &result {
            let mut status = self.core_update_status().unwrap_or_default();
            status.current_version = Self::running_core_version()
                .await
                .or(status.current_version);
            status.phase = crate::core_update::CoreUpdatePhase::Error;
            status.error = Some(error.message().to_string());
            let _ = self.set_core_update_status(status);
        }
        result
    }
    pub(crate) async fn core_install_inner(
        &self,
    ) -> crate::error::AppResult<crate::core_update::CoreUpdateStatus> {
        let current = Self::running_core_version().await;
        self.set_core_update_status(crate::core_update::CoreUpdateStatus {
            current_version: current.clone(),
            available_version: None,
            asset_name: None,
            phase: crate::core_update::CoreUpdatePhase::Checking,
            error: None,
        })?;
        let release = match crate::core_update::latest_release(current.as_deref()).await {
            Ok(Some(release)) => release,
            Ok(None) => {
                return self.set_core_update_status(crate::core_update::CoreUpdateStatus {
                    current_version: current,
                    ..crate::core_update::CoreUpdateStatus::default()
                })
            }
            Err(error) => {
                let _ = self.set_core_update_status(crate::core_update::CoreUpdateStatus {
                    current_version: current,
                    phase: crate::core_update::CoreUpdatePhase::Error,
                    error: Some(error.message().to_string()),
                    ..crate::core_update::CoreUpdateStatus::default()
                });
                return Err((error.message().to_string()).into());
            }
        };
        self.set_core_update_status(crate::core_update::CoreUpdateStatus {
            current_version: current.clone(),
            available_version: Some(release.version.to_string()),
            asset_name: Some(release.asset_name.clone()),
            phase: crate::core_update::CoreUpdatePhase::Downloading,
            error: None,
        })?;
        let staging_dir = self.data_dir.join("updates").join("core");
        let staged = match crate::core_update::download_to_staging(&release, &staging_dir).await {
            Ok(path) => path,
            Err(error) => {
                let _ = self.set_core_update_status(crate::core_update::CoreUpdateStatus {
                    current_version: current,
                    available_version: Some(release.version.to_string()),
                    asset_name: Some(release.asset_name),
                    phase: crate::core_update::CoreUpdatePhase::Error,
                    error: Some(error.message().to_string()),
                });
                return Err((error.message().to_string()).into());
            }
        };
        self.set_core_update_status(crate::core_update::CoreUpdateStatus {
            current_version: current.clone(),
            available_version: Some(release.version.to_string()),
            asset_name: Some(release.asset_name.clone()),
            phase: crate::core_update::CoreUpdatePhase::Staging,
            error: None,
        })?;
        self.set_core_update_status(crate::core_update::CoreUpdateStatus {
            current_version: current.clone(),
            available_version: Some(release.version.to_string()),
            asset_name: Some(release.asset_name.clone()),
            phase: crate::core_update::CoreUpdatePhase::Verifying,
            error: None,
        })?;
        self.default_config()?;
        if let Err(error) =
            crate::core_update::validate_config(&staged, &self.data_dir, &self.config_path())
        {
            let _ = self.set_core_update_status(crate::core_update::CoreUpdateStatus {
                current_version: current,
                available_version: Some(release.version.to_string()),
                asset_name: Some(release.asset_name),
                phase: crate::core_update::CoreUpdatePhase::Error,
                error: Some(error.message().to_string()),
            });
            return Err((error.message().to_string()).into());
        }
        let tun_before = self.tun_data()?;
        let tun_was_running = tun_before.status == "running";
        let tun_profile_id = tun_before.profile_id.clone();
        self.refresh_child()?;
        let was_running = self.owns_core()?;
        if self.has_tun_recovery() {
            self.disable_tun().await?;
        }
        if was_running {
            self.stop().await?;
        }
        self.set_core_update_status(crate::core_update::CoreUpdateStatus {
            current_version: current.clone(),
            available_version: Some(release.version.to_string()),
            asset_name: Some(release.asset_name.clone()),
            phase: crate::core_update::CoreUpdatePhase::Installing,
            error: None,
        })?;
        let backup = match crate::core_update::replace_core(&self.mihomo_path, &staged) {
            Ok(backup) => backup,
            Err(error) => {
                let _ = self.set_core_update_status(crate::core_update::CoreUpdateStatus {
                    current_version: current,
                    available_version: Some(release.version.to_string()),
                    asset_name: Some(release.asset_name),
                    phase: crate::core_update::CoreUpdatePhase::Error,
                    error: Some(error.message().to_string()),
                });
                return Err((error.message().to_string()).into());
            }
        };
        self.set_core_update_status(crate::core_update::CoreUpdateStatus {
            current_version: current.clone(),
            available_version: Some(release.version.to_string()),
            asset_name: Some(release.asset_name.clone()),
            phase: crate::core_update::CoreUpdatePhase::Restarting,
            error: None,
        })?;
        let health = async {
            self.start().await?;
            let running = Self::running_core_version().await;
            let Some(running) = running else {
                return Err("新 Mihomo Core 未返回 /version，健康检查失败"
                    .to_string()
                    .into());
            };
            let running_version = crate::update::parse_version(&running)?;
            if running_version != release.version {
                return Err(format!(
                    "新 Mihomo Core 版本不匹配：期望 {}，实际 {}",
                    release.version, running
                )
                .into());
            }
            if tun_was_running {
                let profile_id = tun_profile_id.clone().ok_or_else(|| {
                    crate::error::AppError::from(
                        "Core 更新后缺少 TUN Profile，拒绝恢复 TUN".to_string(),
                    )
                })?;
                let tun = self.tun_set(true, Some(profile_id), false).await?;
                if tun.status != "running" {
                    return Err(format!(
                        "新 Mihomo Core 健康但 TUN 未恢复 Running（当前 {}）",
                        tun.status
                    )
                    .into());
                }
            }
            Ok::<(), crate::error::AppError>(())
        }
        .await;
        if let Err(error) = health {
            let _ = self.stop().await;
            let rollback = crate::core_update::rollback_core(&backup);
            let restart = if was_running {
                match self.start().await {
                    Ok(_) if tun_was_running => {
                        let profile_id = tun_profile_id.clone().ok_or_else(|| {
                            crate::error::AppError::from(
                                "回滚后缺少 TUN Profile，未恢复旧 TUN".to_string(),
                            )
                        })?;
                        self.tun_set(true, Some(profile_id), false)
                            .await
                            .map(|_| ())
                            .map_err(|restore_error| {
                                crate::error::AppError::from(format!(
                                    "恢复旧 TUN 失败：{restore_error}"
                                ))
                            })
                    }
                    Ok(_) => Ok(()),
                    Err(restart_error) => {
                        Err((format!("恢复旧 Mihomo Core 失败：{restart_error}")).into())
                    }
                }
            } else {
                Ok(())
            };
            let combined = match (rollback, restart) {
                (Ok(()), Ok(())) => format!("Core 健康检查失败，已回滚：{error}"),
                (rollback, restart) => format!(
                    "Core 健康检查失败：{error}；回滚：{}；恢复旧 Core：{}",
                    rollback
                        .err()
                        .map(|e| e.message().to_string())
                        .unwrap_or_else(|| "成功".to_string()),
                    restart
                        .err()
                        .map(|e| e.message().to_string())
                        .unwrap_or_else(|| "成功".to_string())
                ),
            };
            let _ = self.set_core_update_status(crate::core_update::CoreUpdateStatus {
                current_version: current,
                available_version: Some(release.version.to_string()),
                asset_name: Some(release.asset_name),
                phase: crate::core_update::CoreUpdatePhase::Error,
                error: Some(combined.clone()),
            });
            return Err(combined.into());
        }
        crate::core_update::finalize_core(&backup)?;
        let _ = config::remove_file(&staged, "清理 Core staging 文件");
        let final_version = Self::running_core_version().await;
        self.set_core_update_status(crate::core_update::CoreUpdateStatus {
            current_version: final_version,
            available_version: None,
            asset_name: None,
            phase: crate::core_update::CoreUpdatePhase::Completed,
            error: None,
        })
    }
}
