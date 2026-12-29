use super::*;

#[tauri::command]
pub async fn mihomo_start(
    app: AppHandle,
    state: State<'_, CoreState>,
) -> Result<CoreStatus, crate::error::AppError> {
    crate::ensure_mutations_allowed(&app)?;
    let _lifecycle = CORE_LIFECYCLE_LOCK.lock().await;
    if let Some(status) =
        crate::service::request_core(&app, crate::service::ServiceCommand::Start).await?
    {
        crate::diagnostics::record_event(&app, "info", "mihomo", "Service Mihomo start requested");
        traffic::start(&app);
        logs::start(&app);
        crate::tray::update_current_node(&app).await;
        return Ok(status);
    }
    start_gui_owned(&app, state.inner())
        .await
        .map_err(crate::error::AppError::core)
}

pub(crate) async fn start_owned_for_lifecycle(
    app: &AppHandle,
) -> crate::error::AppResult<CoreStatus> {
    let _lifecycle = CORE_LIFECYCLE_LOCK.lock().await;
    let state = app.state::<CoreState>();
    start_gui_owned(app, state.inner()).await
}

pub(crate) async fn start_gui_owned(
    app: &AppHandle,
    state: &CoreState,
) -> crate::error::AppResult<CoreStatus> {
    let existing_status = gui_owned_status(app, state).await?;
    if existing_status.state == CoreUserState::Ready {
        set_last_error(state, None)?;
        traffic::start(app);
        logs::start(app);
        crate::tray::update_current_node(app).await;
        if let Ok(proxy_status) = crate::system_proxy::status(app).await {
            crate::tray::update_proxy_label(app, proxy_status.enabled, proxy_status.core_running);
        }
        return Ok(existing_status);
    }

    // A terminated sidecar can stop answering before its event handler has
    // restored the stable (non-TUN) configuration. Do not start a replacement
    // from that transient state; once recovery finishes the handler clears the
    // child and a retry can safely load config.yaml.
    if state
        .child
        .lock()
        .map_err(|_| "CoreState 锁异常")?
        .is_some()
    {
        return Err(("Mihomo 正在执行退出恢复，请稍后重试".to_string()).into());
    }

    if persisted_service_core_pid_if_ready(app).await?.is_some() {
        traffic::start(app);
        logs::start(app);
        crate::tray::update_current_node(app).await;
        if let Ok(proxy_status) = crate::system_proxy::status(app).await {
            crate::tray::update_proxy_label(app, proxy_status.enabled, proxy_status.core_running);
        }
        return status_for(app, CoreUserState::Ready, None).await;
    }

    if is_running().await {
        return Err(("检测到非 MioProxy 管理的 Mihomo，拒绝接管或复用".to_string()).into());
    }

    set_last_error(state, None)?;
    let prepared = (|| {
        let (dir, _) = runtime_paths(app)?;
        let _ = crate::config::restore_active_runtime_config_at(&dir)?;
        let config = ensure_default_config(app)?;
        crate::config::clear_actual_runtime_mixed_port_at(&dir)?;
        let mixed_port =
            crate::config::prepare_runtime_resources_at(&config, CONTROLLER, secret())?;
        Ok::<_, crate::error::AppError>((dir, config, mixed_port))
    })();
    let (dir, config, mixed_port) = record_start_result(state, prepared)?;
    let bundled_geodata_dirs = crate::config::bundled_geodata_dirs(app);
    crate::geodata::ensure_for_candidate(&dir, &config, &bundled_geodata_dirs)
        .await
        .map_err(|error| {
            format!(
                "Mihomo 启动前 geodata 准备失败（{}）：{error}",
                crate::geodata::validation_category(&error)
            )
        })?;
    if let Err(error) = validate_gui_config(app, &dir, &config).await {
        if crate::geodata::is_geodata_error(&error) {
            let replacement = crate::geodata::replace_after_validation_failure(
                &dir,
                &config,
                &bundled_geodata_dirs,
            )
            .await
            .map_err(|repair| {
                format!(
                    "Mihomo 启动前配置校验失败（{}），geodata 修复失败：{repair}",
                    crate::geodata::validation_category(&error)
                )
            })?;
            if let Err(retry_error) = validate_gui_config(app, &dir, &config).await {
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
    let command = record_start_result(
        state,
        app.shell().sidecar("mihomo").map_err(|e| {
            crate::error::AppError::from(format!(
                "找不到 Mihomo sidecar：{e}。请先运行 npm run mihomo:setup"
            ))
        }),
    )?
    .args(vec![
        "-d".to_string(),
        crate::config::mihomo_path_string(&dir),
        "-f".to_string(),
        crate::config::mihomo_path_string(&config),
    ]);

    let (mut rx, child) = record_start_result(
        state,
        command
            .spawn()
            .map_err(|e| crate::error::AppError::from(format!("Mihomo 启动失败：{e}"))),
    )?;
    let spawned_pid = child.pid();
    state.stop_requested.store(false, Ordering::SeqCst);
    state.ready_observed.store(false, Ordering::SeqCst);
    *state.child.lock().map_err(|_| "CoreState 锁异常")? = Some(child);
    crate::diagnostics::record_event(app, "info", "mihomo", "GUI Mihomo started");

    let exited_before_ready = Arc::new(AtomicBool::new(false));
    let exit_signal = Arc::clone(&exited_before_ready);
    let emitter = app.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                CommandEvent::Stdout(bytes) => {
                    let _ = emitter.emit("mihomo-log", String::from_utf8_lossy(&bytes).to_string());
                }
                CommandEvent::Stderr(bytes) => {
                    let _ = emitter.emit("mihomo-log", String::from_utf8_lossy(&bytes).to_string());
                }
                CommandEvent::Terminated(payload) => {
                    exit_signal.store(true, Ordering::SeqCst);
                    let _lifecycle = CORE_LIFECYCLE_LOCK.lock().await;
                    traffic::stop(&emitter);
                    logs::stop(&emitter);
                    crate::system_proxy::restore_after_core_exit(&emitter).await;
                    // Keep the child marker set until rollback is complete so a
                    // concurrent start cannot load the still-TUN-enabled config.
                    crate::tun::on_mihomo_exit(&emitter).await;
                    if let Ok((data_dir, _)) = runtime_paths(&emitter) {
                        let _ = crate::config::clear_actual_runtime_mixed_port_at(&data_dir);
                    }
                    if let Ok(mut child) = emitter.state::<CoreState>().child.lock() {
                        *child = None;
                    }
                    emitter
                        .state::<CoreState>()
                        .ready_observed
                        .store(false, Ordering::SeqCst);
                    crate::tray::update_current_node(&emitter).await;
                    let stop_requested = emitter
                        .state::<CoreState>()
                        .stop_requested
                        .swap(false, Ordering::SeqCst);
                    let abnormal =
                        payload.code.is_some_and(|code| code != 0) || payload.signal.is_some();
                    if !stop_requested && abnormal {
                        let _ = set_last_error(
                            emitter.state::<CoreState>().inner(),
                            Some("Mihomo 异常退出".to_string()),
                        );
                        crate::diagnostics::record_event(
                            &emitter,
                            "error",
                            "mihomo",
                            "Mihomo exited abnormally",
                        );
                        let _ = emitter.emit("mihomo-crashed", ());
                    } else {
                        if !abnormal {
                            let _ = set_last_error(emitter.state::<CoreState>().inner(), None);
                        }
                        crate::diagnostics::record_event(
                            &emitter,
                            "info",
                            "mihomo",
                            "Mihomo stopped",
                        );
                    }
                    let _ = emitter.emit("mihomo-stopped", ());
                }
                _ => {}
            }
        }
    });

    let mut readiness_error = None;
    let mut terminated_early = false;
    for _ in 0..50 {
        match core_ready_for_pid(mixed_port, spawned_pid).await {
            Ok(true) => {
                if exited_before_ready.load(Ordering::SeqCst) {
                    terminated_early = true;
                    break;
                }
                if let Err(error) =
                    crate::config::commit_actual_runtime_mixed_port_at(&dir, mixed_port)
                {
                    stop_child_after_failed_start(state, spawned_pid)?;
                    let error = format!("保存 Mihomo Ready 监听状态失败：{error}");
                    set_last_error(state, Some(error.clone()))?;
                    let _ = app.emit("mihomo-crashed", ());
                    return Err((error).into());
                }
                state.ready_observed.store(true, Ordering::SeqCst);
                traffic::start(app);
                logs::start(app);
                crate::tray::update_current_node(app).await;
                if let Ok(proxy_status) = crate::system_proxy::status(app).await {
                    crate::tray::update_proxy_label(
                        app,
                        proxy_status.enabled,
                        proxy_status.core_running,
                    );
                }
                return status_for(app, CoreUserState::Ready, None).await;
            }
            Ok(false) => {}
            Err(error) => readiness_error = Some(error),
        }
        if exited_before_ready.load(Ordering::SeqCst) {
            terminated_early = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    stop_child_after_failed_start(state, spawned_pid)?;
    let error = if terminated_early {
        format!("Mihomo 在达到 Ready 前退出（PID {spawned_pid}）")
    } else {
        readiness_error.map_or_else(
            || format!("Mihomo 未能在 10 秒内达到 Ready（PID {spawned_pid}）"),
            |reason| format!("Mihomo 未能在 10 秒内达到 Ready：{reason}"),
        )
    };
    set_last_error(state, Some(error.clone()))?;
    crate::diagnostics::record_event(app, "error", "mihomo", &error);
    let _ = app.emit("mihomo-crashed", ());
    Err((error).into())
}

#[tauri::command]
pub async fn mihomo_stop(
    app: AppHandle,
    state: State<'_, CoreState>,
) -> Result<CoreStatus, crate::error::AppError> {
    crate::ensure_mutations_allowed(&app)?;
    if !owns_core(&app) {
        if let Some(status) =
            crate::service::request_core(&app, crate::service::ServiceCommand::Stop).await?
        {
            crate::diagnostics::record_event(
                &app,
                "info",
                "mihomo",
                "Service Mihomo stop requested",
            );
            traffic::stop(&app);
            logs::stop(&app);
            crate::system_proxy::restore_for_lifecycle(&app).await?;
            crate::tray::update_current_node(&app).await;
            return Ok(status);
        }
        if is_running().await {
            crate::diagnostics::record_event(
                &app,
                "warn",
                "mihomo",
                "Refused to stop an external Mihomo process",
            );
            return Err(crate::error::AppError::core(
                "当前 Mihomo 不是 MioProxy 管理，拒绝停止外部进程".to_string(),
            ));
        }
    }
    traffic::stop(&app);
    logs::stop(&app);
    crate::tun::restore_for_lifecycle(&app, &app.state::<crate::tun::TunState>()).await?;
    state.stop_requested.store(true, Ordering::SeqCst);
    if let Some(child) = state.child.lock().map_err(|_| "CoreState 锁异常")?.take() {
        child.kill().map_err(|e| format!("停止 Mihomo 失败：{e}"))?;
    }
    set_last_error(state.inner(), None)?;
    state.ready_observed.store(false, Ordering::SeqCst);
    if let Ok((data_dir, _)) = runtime_paths(&app) {
        let _ = crate::config::clear_actual_runtime_mixed_port_at(&data_dir);
    }
    crate::diagnostics::record_event(&app, "info", "mihomo", "GUI Mihomo stop requested");
    crate::system_proxy::restore_for_lifecycle(&app).await?;
    crate::tray::update_current_node(&app).await;
    status_for(&app, CoreUserState::Stopped, None)
        .await
        .map_err(crate::error::AppError::core)
}

pub(crate) async fn stop_owned_for_update(app: &AppHandle) -> crate::error::AppResult<()> {
    let _lifecycle = CORE_LIFECYCLE_LOCK.lock().await;
    if !owns_core(app) {
        return Ok(());
    }
    traffic::stop(app);
    logs::stop(app);
    crate::tun::restore_for_lifecycle(app, &app.state::<crate::tun::TunState>()).await?;
    let state = app.state::<CoreState>();
    state.stop_requested.store(true, Ordering::SeqCst);
    if let Some(child) = state.child.lock().map_err(|_| "CoreState 锁异常")?.take() {
        child
            .kill()
            .map_err(|error| format!("停止 GUI 管理的 Mihomo 失败：{error}"))?;
    }
    set_last_error(state.inner(), None)?;
    state.ready_observed.store(false, Ordering::SeqCst);
    for _ in 0..50 {
        if !is_running().await && !owns_core(app) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(("GUI 管理的 Mihomo 未能在 5 秒内停止，拒绝更新".to_string()).into())
}

#[tauri::command]
pub async fn mihomo_status(app: AppHandle) -> Result<CoreStatus, crate::error::AppError> {
    let state = app.state::<CoreState>();
    let has_gui_child = managed_pid(state.inner())?.is_some();
    let gui_status = gui_owned_status(&app, state.inner()).await?;
    if gui_status_is_authoritative(gui_status.state, has_gui_child) {
        return Ok(gui_status);
    }
    if let Some(status) = crate::service::request_service_status(&app).await? {
        if !status.core.running && !status.owns_core {
            crate::system_proxy::restore_after_core_exit(&app).await;
        }
        let mut core = status.core;
        core.mode = if core.running {
            authoritative_mode(&app).await?
        } else {
            configured_mode(&app)?
        };
        return Ok(core);
    }
    if gui_status.state != CoreUserState::Ready
        && persisted_service_core_pid_if_ready(&app).await?.is_some()
    {
        return status_for(&app, CoreUserState::Ready, None)
            .await
            .map_err(crate::error::AppError::core);
    }
    Ok(gui_status)
}

#[tauri::command]
pub async fn mihomo_version() -> Result<Value, crate::error::AppError> {
    api_get("/version")
        .await
        .map_err(crate::error::AppError::core)
}
