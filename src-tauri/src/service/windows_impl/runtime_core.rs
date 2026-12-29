use super::*;

impl ServiceRuntime {
    pub(crate) async fn start(&self) -> crate::error::AppResult<crate::mihomo::CoreStatus> {
        let _transition = self.core_transition.lock().await;
        self.clear_controller_grace()?;
        self.reset_core_recovery()?;
        self.clear_core_exit_pending()?;
        match self.start_inner().await {
            Ok(status) => {
                self.observe_core_ready()?;
                self.restore_pending_tun_locked().await?;
                Ok(status)
            }
            Err(error) => {
                self.record_core_recovery_failure(&error)?;
                Err(error)
            }
        }
    }
    pub(crate) async fn automatic_start_locked(
        &self,
    ) -> crate::error::AppResult<Option<crate::mihomo::CoreStatus>> {
        if !self.recovery_can_attempt(recovery_now())? {
            return Ok(None);
        }
        self.clear_controller_grace()?;
        match self.start_inner().await {
            Ok(status) => {
                self.observe_core_ready()?;
                if let Err(error) = self.restore_pending_tun_locked().await {
                    let _ = self.set_core_recovery_message(Some(format!(
                        "Mihomo 已恢复，但 TUN 自动恢复失败：{error}"
                    )));
                    return Err(error);
                }
                Ok(Some(status))
            }
            Err(error) => {
                self.record_core_recovery_failure(&error)?;
                Err(error)
            }
        }
    }
    pub(crate) async fn start_inner(&self) -> crate::error::AppResult<crate::mihomo::CoreStatus> {
        self.set_desired_core_running(true)?;
        if let Some(managed_pid) = self.managed_core_pid()? {
            let (mixed_port, _) = self.runtime_config()?;
            let mixed_port =
                config::actual_runtime_mixed_port_at(&self.data_dir).unwrap_or(mixed_port);
            if mihomo::core_ready_for_pid(mixed_port, managed_pid).await? {
                self.set_core_recovery_message(None)?;
                return self.core_status().await;
            }
            self.stop_owned_child_for_retry()?;
        }
        if mihomo::is_running().await {
            // A GUI-owned MioProxy Core can outlive a temporary Service IPC
            // outage. Treat it as an ownership boundary, not a Service
            // failure, and never race it with another child.
            self.set_desired_core_running(false)?;
            self.set_core_recovery_message(None)?;
            return self.core_status().await;
        }
        if self.has_tun_recovery() {
            self.disable_tun().await?;
        }
        if !self.has_tun_recovery() {
            let _ = config::restore_active_profile_config_at(&self.data_dir)?;
        }
        let _ = self.refresh_outbound_compatibility();
        self.default_config()?;
        if !self.mihomo_path.exists() {
            return Err((format!(
                "找不到 Service 使用的 Mihomo：{}",
                self.mihomo_path.display()
            ))
            .into());
        }
        let config_path = self.config_path();
        let bundled_geodata_dirs = crate::geodata::bundled_search_dirs(&self.mihomo_path);
        crate::geodata::ensure_for_candidate(&self.data_dir, &config_path, &bundled_geodata_dirs)
            .await
            .map_err(|error| {
                format!(
                    "Mihomo 启动前 geodata 准备失败（{}）：{error}",
                    crate::geodata::validation_category(&error)
                )
            })?;
        if let Err(error) =
            crate::core_update::validate_config(&self.mihomo_path, &self.data_dir, &config_path)
        {
            if crate::geodata::is_geodata_error(&error) {
                let replacement = crate::geodata::replace_after_validation_failure(
                    &self.data_dir,
                    &config_path,
                    &bundled_geodata_dirs,
                )
                .await
                .map_err(|repair| {
                    format!(
                        "Mihomo 启动前配置校验失败（{}），geodata 修复失败：{repair}",
                        crate::geodata::validation_category(&error)
                    )
                })?;
                if let Err(retry_error) = crate::core_update::validate_config(
                    &self.mihomo_path,
                    &self.data_dir,
                    &config_path,
                ) {
                    let restore_error = replacement.restore().err();
                    return Err((match restore_error {
                        Some(restore_error) => format!(
                            "Mihomo 启动前配置校验失败（{}），已保留当前 Runtime；geodata 回滚失败：{restore_error}；重试错误：{retry_error}",
                            crate::geodata::validation_category(&retry_error)
                        ),
                        None => format!(
                            "Mihomo 启动前配置校验失败（{}），已保留当前 Runtime：{retry_error}",
                            crate::geodata::validation_category(&retry_error)
                        ),
                    }).into());
                }
            } else {
                return Err((format!(
                    "Mihomo 启动前配置校验失败（{}）：{error}",
                    crate::geodata::validation_category(&error)
                ))
                .into());
            }
        }
        let mut minimum_mixed_port = None;
        let mut last_error = "Mihomo 未通过启动健康检查".to_string();
        for _ in 0..CORE_START_MAX_CANDIDATES {
            config::clear_actual_runtime_mixed_port_at(&self.data_dir)?;
            let mixed_port = config::prepare_runtime_resources_from_at(
                &self.config_path(),
                mihomo::CONTROLLER,
                mihomo::secret(),
                minimum_mixed_port,
            )?;
            let mut command = Command::new(&self.mihomo_path);
            command
                .args(["-d", config::mihomo_path_string(&self.data_dir).as_str()])
                .args([
                    "-f",
                    config::mihomo_path_string(&self.config_path()).as_str(),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut child = command
                .spawn()
                .map_err(|e| format!("Service 启动 Mihomo 失败：{e}"))?;
            let managed_pid = child.id();
            if let Err(error) = self.job.assign(managed_pid) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
            if let Err(error) = persist_service_core_owner(&self.data_dir, managed_pid) {
                let _ = child.kill();
                let _ = child.wait();
                return Err((format!("保存 Service Core owner 失败：{error}")).into());
            }
            let _ = self.set_core_recovery_message(None);
            match self.child.lock() {
                Ok(mut current) => *current = Some(child),
                Err(_) => {
                    let _ = clear_service_core_owner_if_matches(&self.data_dir, managed_pid);
                    let mut child = child;
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(("Service Mihomo 状态锁异常".to_string()).into());
                }
            }
            let mut runtime_state_error = None;
            for _ in 0..50 {
                if mihomo::core_ready_for_pid(mixed_port, managed_pid).await? {
                    match config::commit_actual_runtime_mixed_port_at(&self.data_dir, mixed_port) {
                        Ok(()) => return self.core_status().await,
                        Err(error) => {
                            runtime_state_error = Some(format!(
                                "保存 MioProxy mixed-port {mixed_port} 失败：{error}"
                            ));
                            break;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            self.stop_owned_child_for_retry()?;
            last_error = runtime_state_error
                .unwrap_or_else(|| format!("MioProxy mixed-port {mixed_port} 未通过健康检查"));
            minimum_mixed_port = mixed_port.checked_add(1);
        }
        let _ = self.set_core_recovery_message(Some(last_error.clone()));
        Err(last_error.into())
    }
    pub(crate) async fn ensure_desired_core_ready(&self) {
        let _transition = self.core_transition.lock().await;
        if !self.desired_core_running().unwrap_or(false) {
            return;
        }
        if self.managed_core_pid().ok().flatten().is_none() && mihomo::is_running().await {
            let _ = self.set_desired_core_running(false);
            let _ = self.reset_core_recovery();
            let _ = self.clear_controller_grace();
            return;
        }
        self.monitor_core_once_locked().await;
    }
    pub(crate) async fn stop(&self) -> crate::error::AppResult<crate::mihomo::CoreStatus> {
        let _transition = self.core_transition.lock().await;
        self.clear_controller_grace()?;
        self.reset_core_recovery()?;
        self.clear_core_exit_pending()?;
        self.clear_pending_tun_restore()?;
        self.stop_inner().await
    }
    pub(crate) async fn stop_inner(&self) -> crate::error::AppResult<crate::mihomo::CoreStatus> {
        self.set_desired_core_running(false)?;
        self.set_core_recovery_message(None)?;
        let owns_core = self.owns_core()?;
        if self.has_tun_recovery() {
            self.disable_tun().await?;
        }
        if owns_core {
            if let Some(mut child) = self
                .child
                .lock()
                .map_err(|_| "Service Mihomo 状态锁异常")?
                .take()
            {
                let managed_pid = child.id();
                child
                    .kill()
                    .map_err(|e| format!("Service 停止 Mihomo 失败：{e}"))?;
                let _ = child.wait();
                clear_service_core_owner_if_matches(&self.data_dir, managed_pid)?;
            }
        } else if mihomo::is_running().await {
            return Err(
                ("当前 Mihomo 不是 MioProxy Service 管理，拒绝停止外部进程".to_string()).into(),
            );
        }
        self.core_status().await
    }
    pub(crate) async fn reload(&self) -> crate::error::AppResult<Value> {
        if !self.owns_core()? {
            return Err(("Service 当前没有拥有 Mihomo，拒绝重载".to_string()).into());
        }
        mihomo::api_put(
            "/configs?force=true",
            json!({ "path": config::mihomo_path_string(&self.config_path()) }),
        )
        .await
    }
    pub(crate) async fn apply_profile(
        &self,
        profile_id: &str,
    ) -> crate::error::AppResult<crate::config::ConfigApplyResult> {
        let _registry = crate::profiles::lock_registry().await;
        if !self.owned_core_ready().await? {
            return Err(("Service Core 尚未 Ready，拒绝应用配置".to_string()).into());
        }
        let built = config::build_value_at(&self.data_dir, profile_id)?;
        let profile_name = built.profile.name.clone();
        let override_active = built.override_active;
        let expected_tun = config::tun_enabled_in_value(&built.value);
        let yaml = serde_yaml::to_string(&built.value).map_err(|e| e.to_string())?;
        let candidate = config::candidate_path_at(&self.data_dir);
        let stable = self.config_path();
        let previous_stable = config::read_text_file_at(&stable, "读取当前 Runtime 配置")?
            .ok_or_else(|| {
                crate::error::AppError::from(
                    "当前 Runtime 配置不存在，拒绝无回滚点应用 Profile".to_string(),
                )
            })?;
        write_atomic(&candidate, yaml.as_bytes())?;
        let result = config::load_candidate_with_geodata(
            &self.data_dir,
            &candidate,
            &crate::geodata::bundled_search_dirs(&self.mihomo_path),
        )
        .await;
        if let Err(error) = result {
            let _ = config::remove_file(&candidate, "清理候选配置");
            return Err((format!(
                "Mihomo 配置校验失败（{}）：{error}；已保留当前配置",
                crate::geodata::validation_category(&error)
            ))
            .into());
        }
        let finish = async {
            config::verify_controller_runtime(Some(expected_tun)).await?;
            config::commit_runtime_state_at(&self.data_dir, profile_id, &built.base_value, &yaml)
        }
        .await;
        if let Err(error) = finish {
            let stable_restore = write_atomic(&stable, previous_stable.as_bytes());
            let controller_restore = if stable_restore.is_ok() {
                mihomo::api_put(
                    "/configs?force=true",
                    json!({ "path": config::mihomo_path_string(&stable) }),
                )
                .await
                .map(|_| ())
            } else {
                Err(("旧 Runtime 配置文件恢复失败".to_string()).into())
            };
            let _ = config::remove_file(&candidate, "清理候选配置");
            return Err((match (stable_restore, controller_restore) {
                (Ok(()), Ok(())) => format!("应用 Profile 事务失败，已回滚：{error}"),
                (stable_result, controller_result) => format!(
                    "应用 Profile 事务失败：{error}；Runtime 回滚：{}；Controller 回滚：{}",
                    stable_result
                        .err()
                        .map(|e| e.message().to_string())
                        .unwrap_or_else(|| "成功".to_string()),
                    controller_result
                        .err()
                        .map(|e| e.message().to_string())
                        .unwrap_or_else(|| "成功".to_string())
                ),
            })
            .into());
        }
        let _ = config::remove_file(&candidate, "清理候选配置");
        Ok(crate::config::ConfigApplyResult {
            profile_id: profile_id.to_string(),
            profile_name,
            path: config::mihomo_path_string(&stable),
            controller_validated: true,
            override_active,
        })
    }
    pub(crate) async fn apply_active_runtime(
        &self,
        expected_tun: bool,
    ) -> crate::error::AppResult<()> {
        if !self.owned_core_ready().await? {
            return Err(("Service Core 尚未 Ready，拒绝重载 Runtime 配置".to_string()).into());
        }
        let value = config::active_runtime_value_at(&self.data_dir)
            .map_err(|error| format!("本地 Runtime 生成/校验阶段失败：{error}"))?
            .ok_or_else(|| {
                crate::error::AppError::from(
                    "本地 Runtime 生成/校验阶段失败：没有活动 Runtime 基线".to_string(),
                )
            })?;
        if config::tun_enabled_in_value(&value) != expected_tun {
            return Err((format!(
                "本地 Runtime 生成/校验阶段失败：TUN 状态不一致，期望 {expected_tun}"
            ))
            .into());
        }
        let yaml = serde_yaml::to_string(&value)
            .map_err(|error| format!("本地 Runtime YAML 生成阶段失败：{error}"))?;
        let candidate = config::candidate_path_at(&self.data_dir);
        let stable = self.config_path();
        let previous_stable = config::read_text_file_at(&stable, "读取当前 Runtime 配置")?
            .ok_or_else(|| {
                crate::error::AppError::from(
                    "当前 Runtime 配置不存在，拒绝无回滚点重载".to_string(),
                )
            })?;
        write_atomic(&candidate, yaml.as_bytes())
            .map_err(|error| format!("保存 Runtime 候选配置失败：{error}"))?;
        let diagnostics_note =
            |stage: &str, error: &str| match config::preserve_failed_runtime_diagnostics_at(
                &self.data_dir,
                &yaml,
                stage,
                error,
            ) {
                Ok(()) => "；Runtime 诊断已保存".to_string(),
                Err(_) => "；Runtime 诊断保存失败".to_string(),
            };
        let load = match config::load_candidate_with_geodata(
            &self.data_dir,
            &candidate,
            &crate::geodata::bundled_search_dirs(&self.mihomo_path),
        )
        .await
        {
            Ok(_) => match config::verify_controller_runtime(Some(expected_tun)).await {
                Ok(()) => write_atomic(&stable, yaml.as_bytes())
                    .map_err(|error| format!("提交稳定 Runtime 阶段失败：{error}")),
                Err(error) => {
                    let note = diagnostics_note("read-back-verification", &error);
                    Err(format!("Controller 回读验证阶段失败：{error}{note}"))
                }
            },
            Err(error) => {
                let note = diagnostics_note(controller_reload_diagnostic_stage(&error), &error);
                Err(format!("Mihomo /configs 重载阶段失败：{error}{note}"))
            }
        };
        if let Err(error) = load {
            let stable_restore = write_atomic(&stable, previous_stable.as_bytes());
            let controller_restore = if stable_restore.is_ok() {
                mihomo::api_put(
                    "/configs?force=true",
                    json!({ "path": config::mihomo_path_string(&stable) }),
                )
                .await
                .map(|_| ())
            } else {
                Err(("旧 Runtime 配置文件恢复失败".to_string()).into())
            };
            let _ = config::remove_file(&candidate, "清理候选配置");
            return Err((match (stable_restore, controller_restore) {
                (Ok(()), Ok(())) => format!("Runtime 重载失败，已回滚：{error}"),
                (stable_result, controller_result) => format!(
                    "Runtime 重载失败：{error}；文件回滚：{}；Controller 回滚：{}",
                    stable_result
                        .err()
                        .map(|e| e.message().to_string())
                        .unwrap_or_else(|| "成功".to_string()),
                    controller_result
                        .err()
                        .map(|e| e.message().to_string())
                        .unwrap_or_else(|| "成功".to_string())
                ),
            })
            .into());
        }
        let _ = config::remove_file(&candidate, "清理候选配置");
        if !self.owned_core_ready().await? {
            return Err(("Runtime 重载后 Service Core 未保持 Ready".to_string()).into());
        }
        Ok(())
    }
}
