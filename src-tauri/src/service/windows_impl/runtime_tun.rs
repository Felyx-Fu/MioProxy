use super::*;

impl ServiceRuntime {
    pub(crate) async fn enable_tun(
        &self,
        profile_id: String,
        _system_proxy_enabled: bool,
    ) -> crate::error::AppResult<ServiceTunData> {
        let _transition = self.tun_transition.lock().await;
        if !is_admin() {
            return Err(("MioProxy Service 没有管理员权限".to_string()).into());
        }
        if let Some(message) = crate::tun::foreign_tun_conflict()? {
            return Err(message.into());
        }
        if profile_id.trim().is_empty() {
            return Err(("启用 TUN 需要已下载的 Profile".to_string()).into());
        }
        let current_status = self
            .tun
            .lock()
            .map_err(|_| "Service TUN 状态锁异常")?
            .status;
        if current_status == crate::tun::TunStatus::Running {
            if self.owned_core_ready().await?
                && config::verify_controller_runtime(Some(true)).await.is_ok()
            {
                return self.tun_data();
            }
            self.disable_tun_inner().await?;
            return Err(
                ("Service Mihomo 已退出，TUN 原始配置已恢复；请等待 Core 自动恢复后重试"
                    .to_string())
                .into(),
            );
        }
        if !self.owned_core_ready().await? {
            return Err(("Service Core 尚未 Ready".to_string()).into());
        }
        if matches!(
            current_status,
            crate::tun::TunStatus::Starting | crate::tun::TunStatus::Stopping
        ) {
            return Err(("Service TUN 正在切换，请稍候".to_string()).into());
        }
        if current_status == crate::tun::TunStatus::Error && self.has_tun_recovery() {
            return Err(("Service TUN 仍有待恢复状态，请先执行停止/恢复".to_string()).into());
        }
        if config::active_runtime_value_at(&self.data_dir)?.is_none() {
            return Err(("启用 TUN 前需要先应用一个 Profile".to_string()).into());
        }
        if mihomo::api_get("/configs")
            .await
            .ok()
            .and_then(|value| value.get("tun").cloned())
            .and_then(|value| value.get("enable").and_then(Value::as_bool))
            == Some(true)
        {
            return Err(("Mihomo 已经启用了 TUN，请先恢复后再开始托管会话".to_string()).into());
        }
        let snapshot = crate::tun::capture_snapshot().await.ok();
        {
            let mut tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
            tun.status = crate::tun::TunStatus::Starting;
            tun.message = None;
            tun.profile_id = Some(profile_id.clone());
            tun.previous_override = None;
            tun.snapshot = snapshot;
        }
        if let Err(error) = self.write_tun_persisted() {
            if let Ok(mut tun) = self.tun.lock() {
                *tun = ServiceTunState::default();
            }
            return Err((format!("保存 Service TUN 恢复状态失败：{error}")).into());
        }
        if let Err(error) = config::set_tun_enabled_at(&self.data_dir, true) {
            return self
                .rollback_tun(&profile_id, format!("写入 TUN 配置失败：{error}"))
                .await;
        }
        if let Err(error) = self.apply_active_runtime(true).await {
            return self
                .rollback_tun(&profile_id, format!("加载 TUN 配置失败：{error}"))
                .await;
        }
        if let Err(error) = crate::tun::wait_for_tun_ready().await {
            return self
                .rollback_tun(&profile_id, format!("TUN 网卡启动失败：{error}"))
                .await;
        }
        let baseline = crate::tun::capture_snapshot().await.ok();
        {
            let mut tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
            tun.status = crate::tun::TunStatus::Running;
            tun.message = None;
            tun.snapshot = baseline;
        }
        if let Err(error) = self.write_tun_persisted() {
            return self
                .rollback_tun(
                    &profile_id,
                    format!("保存 Service TUN 运行状态失败：{error}"),
                )
                .await;
        }
        let tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
        Ok(ServiceTunData {
            status: "running".to_string(),
            message: None,
            admin: true,
            profile_id: tun.profile_id.clone(),
            snapshot: tun.snapshot.clone(),
        })
    }
    pub(crate) async fn rollback_tun(
        &self,
        profile_id: &str,
        reason: String,
    ) -> crate::error::AppResult<ServiceTunData> {
        let runtime_restore = config::set_tun_enabled_at(&self.data_dir, false);
        let recovery = if runtime_restore.is_ok() && self.owned_core_ready().await.unwrap_or(false)
        {
            self.apply_active_runtime(false).await
        } else if runtime_restore.is_ok() {
            config::restore_active_runtime_config_at(&self.data_dir).map(|_| ())
        } else {
            runtime_restore
        };
        let recovery = recovery.and_then(|_| self.clear_tun_persisted());
        match recovery {
            Ok(()) => {
                let mut tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
                *tun = ServiceTunState {
                    status: crate::tun::TunStatus::Disabled,
                    message: Some(format!("{reason}；已恢复原始配置")),
                    ..ServiceTunState::default()
                };
                Err(reason.into())
            }
            Err(error) => {
                let message = format!("{reason}；TUN 回滚也失败：{error}");
                let mut tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
                tun.status = crate::tun::TunStatus::Error;
                tun.message = Some(message.clone());
                tun.profile_id = Some(profile_id.to_string());
                Err(message.into())
            }
        }
    }
    pub(crate) async fn disable_tun(&self) -> crate::error::AppResult<ServiceTunData> {
        let _transition = self.tun_transition.lock().await;
        self.disable_tun_inner().await
    }
    pub(crate) async fn disable_tun_inner(&self) -> crate::error::AppResult<ServiceTunData> {
        let persisted = self.read_tun_persisted()?;
        let (previous, profile_id, has_session) = {
            let in_memory = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
            let previous = normalize_previous_override(
                persisted
                    .as_ref()
                    .map(|state| state.previous_override.clone())
                    .unwrap_or_else(|| in_memory.previous_override.clone()),
            );
            let profile_id = persisted
                .as_ref()
                .map(|state| state.profile_id.clone())
                .or_else(|| in_memory.profile_id.clone());
            (
                previous,
                profile_id,
                persisted.is_some() || in_memory.profile_id.is_some(),
            )
        };
        let restore_path = tun_runtime_restore_path(previous.as_deref());
        if !has_session {
            config::set_tun_enabled_at(&self.data_dir, false)?;
            if self.owned_core_ready().await? {
                if config::active_runtime_value_at(&self.data_dir)?.is_some() {
                    self.apply_active_runtime(false).await?;
                }
            } else {
                let _ = config::restore_active_runtime_config_at(&self.data_dir)?;
            }
            if let Ok(mut tun) = self.tun.lock() {
                *tun = ServiceTunState::default();
            }
            return self.tun_data();
        }
        if self.managed_core_pid()?.is_none() && mihomo::is_running().await {
            return Err(
                ("检测到非 Service 所有的 Mihomo，拒绝由 Service 修改其 TUN 状态".to_string())
                    .into(),
            );
        }
        {
            let mut tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
            tun.status = crate::tun::TunStatus::Stopping;
            tun.message = None;
        }
        if let TunRuntimeRestorePath::LegacyOverride(previous) = restore_path {
            if let Err(error) = config::restore_override_content_at(&self.data_dir, previous) {
                let message = format!("迁移旧 TUN 会话的 Override 快照失败：{error}");
                if let Ok(mut tun) = self.tun.lock() {
                    tun.status = crate::tun::TunStatus::Error;
                    tun.message = Some(message.clone());
                }
                return Err(message.into());
            }
        }
        if let Err(error) = config::set_tun_enabled_at(&self.data_dir, false) {
            let message = format!("写入 TUN 停止状态失败：{error}");
            if let Ok(mut tun) = self.tun.lock() {
                tun.status = crate::tun::TunStatus::Error;
                tun.message = Some(message.clone());
            }
            return Err(message.into());
        }
        let core_ready = self.owned_core_ready().await?;
        if self.managed_core_pid()?.is_some() && !core_ready {
            let message = "TUN 关闭失败：Service Core 未处于 Ready".to_string();
            if let Ok(mut tun) = self.tun.lock() {
                tun.status = crate::tun::TunStatus::Error;
                tun.message = Some(message.clone());
            }
            return Err(message.into());
        }
        let restore = match (restore_path, core_ready) {
            (TunRuntimeRestorePath::LegacyOverride(_), true) => {
                match profile_id.as_deref() {
                    Some(profile_id) => {
                        // Legacy sessions wrote TUN into local-override.yaml. Rebuild
                        // their active base exactly once after restoring that snapshot.
                        self.apply_profile(profile_id).await.map(|_| ())
                    }
                    None => Err(("旧 TUN 会话缺少 Profile".to_string()).into()),
                }
            }
            (TunRuntimeRestorePath::LegacyOverride(_), false) => match profile_id.as_deref() {
                Some(profile_id) => (|| {
                    let built = config::build_value_at(&self.data_dir, profile_id)?;
                    let yaml = serde_yaml::to_string(&built.value)
                        .map_err(|error| format!("生成旧 TUN 恢复配置失败：{error}"))?;
                    config::commit_runtime_state_at(
                        &self.data_dir,
                        profile_id,
                        &built.base_value,
                        &yaml,
                    )
                })(),
                None => Err(("旧 TUN 会话缺少 Profile".to_string()).into()),
            },
            (TunRuntimeRestorePath::ActiveRuntime, true) => self.apply_active_runtime(false).await,
            (TunRuntimeRestorePath::ActiveRuntime, false) => {
                config::restore_active_runtime_config_at(&self.data_dir).map(|_| ())
            }
        };
        if let Err(error) = restore {
            let message = format!("TUN 关闭失败：{error}");
            if let Ok(mut tun) = self.tun.lock() {
                tun.status = crate::tun::TunStatus::Error;
                tun.message = Some(message.clone());
            }
            return Err(message.into());
        }
        if core_ready {
            if let Err(error) = config::verify_controller_runtime(Some(false)).await {
                let message = format!("TUN 关闭失败：Controller 回读验证失败：{error}");
                if let Ok(mut tun) = self.tun.lock() {
                    tun.status = crate::tun::TunStatus::Error;
                    tun.message = Some(message.clone());
                }
                return Err(message.into());
            }
            if !self.owned_core_ready().await? {
                let message = "TUN 关闭失败：Service Core 未保持 Ready".to_string();
                if let Ok(mut tun) = self.tun.lock() {
                    tun.status = crate::tun::TunStatus::Error;
                    tun.message = Some(message.clone());
                }
                return Err(message.into());
            }
        }
        if let Err(error) = self.clear_tun_persisted() {
            let message = format!("清理 Service TUN 恢复状态失败：{error}");
            if let Ok(mut tun) = self.tun.lock() {
                tun.status = crate::tun::TunStatus::Error;
                tun.message = Some(message.clone());
            }
            return Err(message.into());
        }
        {
            let mut tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
            *tun = ServiceTunState::default();
        }
        self.tun_data()
    }
    pub(crate) async fn tun_set(
        &self,
        enabled: bool,
        profile_id: Option<String>,
        system_proxy_enabled: bool,
    ) -> crate::error::AppResult<ServiceTunData> {
        if enabled {
            self.enable_tun(profile_id.unwrap_or_default(), system_proxy_enabled)
                .await
        } else {
            self.disable_tun().await
        }
    }
    pub(crate) async fn recover(&self) -> crate::error::AppResult<Option<String>> {
        let Some(persisted) = self.read_tun_persisted()? else {
            return Ok(None);
        };
        let restore_path = tun_runtime_restore_path(persisted.previous_override.as_deref());
        let legacy_restore = match restore_path {
            TunRuntimeRestorePath::LegacyOverride(previous) => {
                config::restore_override_content_at(&self.data_dir, previous).and_then(|_| {
                    config::set_tun_enabled_at(&self.data_dir, false)?;
                    let built = config::build_value_at(&self.data_dir, &persisted.profile_id)?;
                    let yaml = serde_yaml::to_string(&built.value)
                        .map_err(|error| format!("生成旧 TUN 恢复配置失败：{error}"))?;
                    config::commit_runtime_state_at(
                        &self.data_dir,
                        &persisted.profile_id,
                        &built.base_value,
                        &yaml,
                    )
                })
            }
            TunRuntimeRestorePath::ActiveRuntime => {
                config::set_tun_enabled_at(&self.data_dir, false).and_then(|_| {
                    config::restore_active_runtime_config_at(&self.data_dir).map(|_| ())
                })
            }
        };
        let result = legacy_restore;
        match result {
            Ok(()) => {
                self.clear_tun_persisted()?;
                let mut tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
                *tun = ServiceTunState {
                    status: crate::tun::TunStatus::Disabled,
                    message: Some("Service 上次异常退出，已恢复 TUN 原始配置".to_string()),
                    ..ServiceTunState::default()
                };
                Ok(tun.message.clone())
            }
            Err(error) => {
                let mut tun = self.tun.lock().map_err(|_| "Service TUN 状态锁异常")?;
                tun.status = crate::tun::TunStatus::Error;
                tun.message = Some(format!("Service TUN 启动恢复失败：{error}"));
                tun.previous_override = normalize_previous_override(persisted.previous_override);
                tun.profile_id = Some(persisted.profile_id);
                tun.snapshot = persisted.snapshot;
                Ok(tun.message.clone())
            }
        }
    }
    pub(crate) async fn status(&self) -> crate::error::AppResult<ServiceStatusData> {
        let core = self.core_status().await?;
        let running = core.running;
        let controller_ready = mihomo::is_running().await;
        self.refresh_child()?;
        let owns_core = self
            .child
            .lock()
            .map_err(|_| "Service Mihomo 状态锁异常")?
            .is_some();
        let tun = self.tun_data()?;
        Ok(ServiceStatusData {
            core,
            core_update: self.core_update_status()?,
            running,
            owns_core,
            ownership_conflict: controller_ready && !owns_core,
            admin: is_admin(),
            tun_status: tun.status,
            tun_message: tun.message,
            tun_profile_id: tun.profile_id,
            tun_snapshot: tun.snapshot,
            desired_core_running: self.desired_core_running()?,
            core_recovery_message: self.recovery_projection_message()?,
        })
    }
    pub(crate) async fn handle(&self, command: ServiceCommand) -> crate::error::AppResult<Value> {
        match command {
            ServiceCommand::Status => {
                Ok(serde_json::to_value(self.status().await?).map_err(|e| e.to_string())?)
            }
            ServiceCommand::PortDiagnostics { port } => Ok(serde_json::to_value(
                config::windows_tcp_listener_diagnostics(port, self.managed_core_pid()?)?,
            )
            .map_err(|e| e.to_string())?),
            ServiceCommand::Start => Ok(serde_json::to_value::<crate::mihomo::CoreStatus>(
                self.start().await?,
            )
            .map_err(|e| e.to_string())?),
            ServiceCommand::Stop => Ok(serde_json::to_value::<crate::mihomo::CoreStatus>(
                self.stop().await?,
            )
            .map_err(|e| e.to_string())?),
            ServiceCommand::Reload => self.reload().await,
            ServiceCommand::CoreCheck => {
                Ok(serde_json::to_value(self.core_check().await?).map_err(|e| e.to_string())?)
            }
            ServiceCommand::CoreInstall => {
                Ok(serde_json::to_value(self.core_install().await?).map_err(|e| e.to_string())?)
            }
            ServiceCommand::ApplyProfile { profile_id } => {
                let _transition = self.tun_transition.lock().await;
                self.ensure_profile_apply_allowed()?;
                let result = self.apply_profile(&profile_id).await?;
                if let Err(error) = self.rebind_tun_profile(&profile_id) {
                    crate::diagnostics::error("service", error);
                }
                Ok(serde_json::to_value(result).map_err(|e| e.to_string())?)
            }
            ServiceCommand::TunSetEnabled {
                enabled,
                profile_id,
                system_proxy_enabled,
            } => Ok(serde_json::to_value(
                self.tun_set(enabled, profile_id, system_proxy_enabled)
                    .await?,
            )
            .map_err(|e| e.to_string())?),
            #[cfg(feature = "validation-fault-injection")]
            ServiceCommand::ValidationCrashManagedCore => {
                self.validation_crash_managed_core().await
            }
        }
    }
    pub(crate) async fn shutdown(&self) -> crate::error::AppResult<()> {
        let _core_transition = self.core_transition.lock().await;
        let mut errors = Vec::new();
        // SCM shutdown/restart (including an application upgrade) must not
        // turn a Ready Core into a persisted user stop request.
        let _ = self.clear_controller_grace();
        let _ = self.set_core_recovery_message(None);
        if self.has_tun_recovery() {
            if let Err(error) = self.disable_tun().await {
                errors.push(format!("Service TUN 清理失败：{error}"));
            }
        }
        if let Some(mut child) = self
            .child
            .lock()
            .map_err(|_| "Service Mihomo 状态锁异常")?
            .take()
        {
            let managed_pid = child.id();
            if let Err(error) = child.kill() {
                errors.push(format!("Service 停止 Mihomo 失败：{error}"));
            }
            if let Err(error) = child.wait() {
                errors.push(format!("等待 Service Mihomo 退出失败：{error}"));
            }
            if let Err(error) = clear_service_core_owner_if_matches(&self.data_dir, managed_pid) {
                errors.push(format!("清理 Service Core owner 失败：{error}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err((errors.join("；")).into())
        }
    }
    pub(crate) fn remember_tun_restore(
        &self,
        profile_id: Option<String>,
    ) -> crate::error::AppResult<()> {
        if let Some(profile_id) = profile_id {
            *self
                .pending_tun_profile
                .lock()
                .map_err(|_| "Service TUN 恢复 Profile 锁异常")? = Some(profile_id);
        }
        Ok(())
    }
    pub(crate) fn pending_tun_restore(&self) -> crate::error::AppResult<Option<String>> {
        self.pending_tun_profile
            .lock()
            .map(|profile_id| profile_id.clone())
            .map_err(|_| {
                crate::error::AppError::from("Service TUN 恢复 Profile 锁异常".to_string())
            })
    }
    pub(crate) fn clear_pending_tun_restore(&self) -> crate::error::AppResult<()> {
        *self
            .pending_tun_profile
            .lock()
            .map_err(|_| "Service TUN 恢复 Profile 锁异常")? = None;
        Ok(())
    }
    pub(crate) async fn restore_pending_tun_locked(&self) -> crate::error::AppResult<()> {
        let Some(profile_id) = self.pending_tun_restore()? else {
            return Ok(());
        };
        let tun = self.tun_set(true, Some(profile_id), false).await?;
        if tun.status != "running" {
            return Err((format!(
                "受管 Mihomo 已恢复，但 TUN 未恢复 Running（当前 {}）",
                tun.status
            ))
            .into());
        }
        self.clear_pending_tun_restore()
    }
    pub(crate) async fn disable_tun_for_core_recovery_locked(
        &self,
        profile_id: Option<String>,
    ) -> crate::error::AppResult<()> {
        self.remember_tun_restore(profile_id)?;
        if self.has_tun_recovery() {
            let _transition = self.tun_transition.lock().await;
            self.disable_tun_inner().await?;
        }
        Ok(())
    }
    pub(crate) async fn monitor_core_once_locked(&self) {
        if !self.desired_core_running().unwrap_or(false) {
            return;
        }
        let had_child = self
            .child
            .lock()
            .map(|child| child.is_some())
            .unwrap_or(false);
        if let Err(error) = self.refresh_child() {
            let _ = self.set_core_recovery_message(Some(error.message().to_string()));
            return;
        }
        let mut child_exited = match self.take_core_exit_pending() {
            Ok(exited) => exited,
            Err(error) => {
                let _ = self.set_core_recovery_message(Some(error.message().to_string()));
                return;
            }
        };
        let managed_pid = match self.managed_core_pid() {
            Ok(pid) => pid,
            Err(error) => {
                let _ = self.set_core_recovery_message(Some(error.message().to_string()));
                return;
            }
        };
        child_exited |= self.take_core_exit_pending().unwrap_or(false);
        let mut failure_reason = if child_exited || (had_child && managed_pid.is_none()) {
            Some("受管 Mihomo 进程异常退出，未能保持 Ready".to_string())
        } else {
            None
        };
        if failure_reason.is_none() {
            if let Some(managed_pid) = managed_pid {
                let ownership_valid = self
                    .managed_core_identity_valid(managed_pid)
                    .unwrap_or(false);
                if !ownership_valid {
                    failure_reason = Some(
                        "受管 Mihomo owner 或 PID 身份不匹配，拒绝进入 Controller grace"
                            .to_string(),
                    );
                } else {
                    let readiness = match self.runtime_config() {
                        Ok((configured_mixed_port, _)) => {
                            let mixed_port = config::actual_runtime_mixed_port_at(&self.data_dir)
                                .unwrap_or(configured_mixed_port);
                            mihomo::core_readiness_for_pid(mixed_port, managed_pid).await
                        }
                        Err(error) => Err(error),
                    };
                    let liveness_error = self.refresh_child().err();
                    child_exited |= self.take_core_exit_pending().unwrap_or(false);
                    let ownership_still_valid = self
                        .managed_core_identity_valid(managed_pid)
                        .unwrap_or(false);
                    let still_owned_pid = self
                        .child
                        .lock()
                        .ok()
                        .and_then(|child| child.as_ref().map(Child::id));
                    if let Some(error) = liveness_error {
                        failure_reason = Some(error.message().to_string());
                    } else if child_exited || still_owned_pid != Some(managed_pid) {
                        failure_reason = Some(
                            "受管 Mihomo 进程在 Controller 检查期间退出，未能保持 Ready"
                                .to_string(),
                        );
                    } else if !ownership_still_valid {
                        failure_reason = Some(
                            "受管 Mihomo owner 或 PID 身份在 Controller 检查期间变化，拒绝进入 Controller grace"
                                .to_string(),
                        );
                    } else {
                        let process_alive = !child_exited && still_owned_pid == Some(managed_pid);
                        match readiness {
                            Ok(mihomo::CoreReadiness::Ready) => {
                                let _ = self.clear_controller_grace();
                                if let Err(error) = self.observe_core_ready() {
                                    let _ = self.set_core_recovery_message(Some(
                                        error.message().to_string(),
                                    ));
                                    return;
                                }
                                if self.pending_tun_restore().ok().flatten().is_some() {
                                    if let Err(error) = self.restore_pending_tun_locked().await {
                                        let _ = self.set_core_recovery_message(Some(format!(
                                            "Mihomo 已恢复，但 TUN 自动恢复失败：{error}"
                                        )));
                                    }
                                }
                                return;
                            }
                            Ok(readiness)
                                if controller_grace_eligible(
                                    process_alive,
                                    ownership_still_valid,
                                    readiness,
                                ) =>
                            {
                                match self
                                    .observe_controller_unavailable(recovery_now(), managed_pid)
                                {
                                    Ok(ControllerGraceDecision::Started)
                                    | Ok(ControllerGraceDecision::Waiting { remaining_secs: _ }) => {
                                        return
                                    }
                                    Ok(ControllerGraceDecision::Expired) => {
                                        failure_reason = Some(format!(
                                            "受管 Mihomo Controller 在 {} 秒 grace 内未恢复，自动恢复将替换 Core",
                                            CORE_CONTROLLER_GRACE_SECS
                                        ));
                                    }
                                    Err(error) => {
                                        failure_reason = Some(error.message().to_string())
                                    }
                                }
                            }
                            Ok(readiness) => {
                                failure_reason = Some(core_readiness_failure_message(readiness));
                            }
                            Err(error) => failure_reason = Some(error.message().to_string()),
                        }
                    }
                }
            }
        }
        if let Some(error) = failure_reason {
            let _ = self.clear_controller_grace();
            let tun = self.tun_data().ok();
            let tun_profile_id = tun.as_ref().and_then(|tun| tun.profile_id.clone());
            if self.owns_core().unwrap_or(false) {
                if let Err(cleanup_error) = self.stop_owned_child_for_retry() {
                    let _ =
                        self.set_core_recovery_message(Some(cleanup_error.message().to_string()));
                    return;
                }
            }
            if let Err(cleanup_error) = self
                .disable_tun_for_core_recovery_locked(tun_profile_id)
                .await
            {
                let _ = self.set_core_recovery_message(Some(cleanup_error.message().to_string()));
                return;
            }
            let _ = self.record_core_recovery_failure(&error);
            return;
        }
        let _ = self.clear_controller_grace();
        let tun = self.tun_data().ok();
        let tun_profile_id = tun.as_ref().and_then(|tun| tun.profile_id.clone());
        let tun_needs_cleanup = tun
            .as_ref()
            .is_some_and(|tun| tun.status != "disabled" && self.has_tun_recovery());
        if tun_needs_cleanup {
            if let Err(error) = self
                .disable_tun_for_core_recovery_locked(tun_profile_id)
                .await
            {
                let _ = self.set_core_recovery_message(Some(error.message().to_string()));
                return;
            }
        }
        match self.automatic_start_locked().await {
            Ok(Some(_)) | Ok(None) => {}
            Err(error) => crate::diagnostics::error(
                "service",
                format!("Service Mihomo 自动恢复失败：{error}"),
            ),
        }
    }
    pub(crate) async fn monitor(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { return; }
                }
                _ = tokio::time::sleep(Duration::from_secs(12)) => {}
            }
            if *shutdown.borrow() {
                return;
            }
            let _transition = self.core_transition.lock().await;
            self.monitor_core_once_locked().await;
        }
    }
}
