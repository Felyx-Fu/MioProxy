use super::*;

pub(crate) fn listener_readiness(
    listeners: &[crate::config::TcpListenerDiagnostic],
    mixed_port: u16,
    managed_pid: u32,
) -> CoreReadiness {
    if listeners.iter().any(|listener| {
        listener.local_port == mixed_port
            && listener.state == "listen"
            && listener.owner == crate::config::ListenerOwner::External
    }) {
        return CoreReadiness::ListenerExternal;
    }
    if listeners.iter().any(|listener| {
        listener.local_port == mixed_port
            && listener.state == "listen"
            && listener.owner == crate::config::ListenerOwner::Unknown
    }) {
        return CoreReadiness::ListenerUnknown;
    }
    if listeners.iter().any(|listener| {
        listener.local_port == mixed_port
            && listener.state == "listen"
            && listener.owner == crate::config::ListenerOwner::MioProxyManaged
            && listener.owning_pid == Some(managed_pid)
            && listener.address_family == "ipv4"
            && matches!(listener.local_address.as_str(), "127.0.0.1" | "0.0.0.0")
    }) {
        return CoreReadiness::Ready;
    }
    CoreReadiness::ListenerMissing
}

pub(crate) fn required_listener_ready(
    listeners: &[crate::config::TcpListenerDiagnostic],
    mixed_port: u16,
    managed_pid: u32,
) -> bool {
    matches!(
        listener_readiness(listeners, mixed_port, managed_pid),
        CoreReadiness::Ready
    )
}

pub(crate) fn controller_listener_conflict(
    listeners: &[crate::config::TcpListenerDiagnostic],
) -> Option<CoreReadiness> {
    if listeners
        .iter()
        .any(|listener| listener.owner == crate::config::ListenerOwner::External)
    {
        return Some(CoreReadiness::ControllerExternal);
    }
    if listeners
        .iter()
        .any(|listener| listener.owner == crate::config::ListenerOwner::Unknown)
    {
        return Some(CoreReadiness::ControllerUnknown);
    }
    None
}

pub(crate) fn controller_failure_readiness(failures: &[ControllerFailureKind]) -> CoreReadiness {
    if failures.contains(&ControllerFailureKind::Rejected) {
        CoreReadiness::ControllerRejected
    } else if failures.contains(&ControllerFailureKind::Invalid) {
        CoreReadiness::ControllerInvalid
    } else {
        CoreReadiness::ControllerUnavailable
    }
}

pub(crate) fn listener_ownership_readiness(
    mixed_port: u16,
    managed_pid: u32,
) -> crate::error::AppResult<CoreReadiness> {
    let listeners = crate::config::windows_tcp_listener_diagnostics(mixed_port, Some(managed_pid))?;
    let readiness = listener_readiness(&listeners, mixed_port, managed_pid);
    if !matches!(readiness, CoreReadiness::Ready) {
        return Ok(readiness);
    }

    let controller_listeners =
        crate::config::windows_tcp_listener_diagnostics(CONTROLLER_PORT, Some(managed_pid))?;
    if let Some(conflict) = controller_listener_conflict(&controller_listeners) {
        return Ok(conflict);
    }
    Ok(CoreReadiness::Ready)
}

pub(crate) fn all_ready_signals(
    has_managed_pid: bool,
    version_authenticated: bool,
    proxies_authenticated: bool,
    required_listener: bool,
) -> bool {
    has_managed_pid && version_authenticated && proxies_authenticated && required_listener
}

pub(crate) async fn authenticated_controller_ready() -> bool {
    let (version, proxies) = tokio::join!(api_get("/version"), api_get("/proxies"));
    version.is_ok() && proxies.is_ok()
}

pub(crate) async fn core_ready_for_pid(
    mixed_port: u16,
    managed_pid: u32,
) -> crate::error::AppResult<bool> {
    let (version, proxies) = tokio::join!(api_get("/version"), api_get("/proxies"));
    let version_authenticated = version.is_ok();
    let proxies_authenticated = proxies.is_ok();
    if !version_authenticated || !proxies_authenticated {
        return Ok(false);
    }
    let listeners = crate::config::windows_tcp_listener_diagnostics(mixed_port, Some(managed_pid))?;
    Ok(all_ready_signals(
        true,
        version_authenticated,
        proxies_authenticated,
        required_listener_ready(&listeners, mixed_port, managed_pid),
    ))
}

pub(crate) async fn core_readiness_for_pid(
    mixed_port: u16,
    managed_pid: u32,
) -> crate::error::AppResult<CoreReadiness> {
    let initial_ownership = listener_ownership_readiness(mixed_port, managed_pid)?;
    if !matches!(initial_ownership, CoreReadiness::Ready) {
        return Ok(initial_ownership);
    }

    let base_url = format!("http://{CONTROLLER}");
    let (version, proxies) = tokio::join!(
        api_get_with_timeout_classified_at(&base_url, "/version", Duration::from_secs(2), secret(),),
        api_get_with_timeout_classified_at(&base_url, "/proxies", Duration::from_secs(2), secret(),)
    );
    let failures = [version.as_ref().err(), proxies.as_ref().err()]
        .into_iter()
        .flatten()
        .map(|failure| failure.kind)
        .collect::<Vec<_>>();
    let final_ownership = listener_ownership_readiness(mixed_port, managed_pid)?;
    if !matches!(final_ownership, CoreReadiness::Ready) {
        return Ok(final_ownership);
    }
    if !failures.is_empty() {
        return Ok(controller_failure_readiness(&failures));
    }
    Ok(CoreReadiness::Ready)
}

pub(crate) async fn is_running() -> bool {
    authenticated_controller_ready().await
}

pub(crate) fn owns_core<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.try_state::<CoreState>()
        .and_then(|state| state.child.lock().ok().map(|child| child.is_some()))
        .unwrap_or(false)
}

pub(crate) fn managed_pid(state: &CoreState) -> crate::error::AppResult<Option<u32>> {
    state
        .child
        .lock()
        .map(|child| child.as_ref().map(CommandChild::pid))
        .map_err(|_| crate::error::AppError::from("CoreState 锁异常".to_string()))
}

pub(crate) fn take_managed_child_if_pid(
    state: &CoreState,
    expected_pid: u32,
) -> crate::error::AppResult<Option<CommandChild>> {
    let mut child = state.child.lock().map_err(|_| "CoreState 锁异常")?;
    if child
        .as_ref()
        .is_some_and(|managed| managed.pid() == expected_pid)
    {
        Ok(child.take())
    } else {
        Ok(None)
    }
}

pub(crate) fn stop_child_after_failed_start(
    state: &CoreState,
    expected_pid: u32,
) -> crate::error::AppResult<()> {
    state.stop_requested.store(true, Ordering::SeqCst);
    if let Some(child) = take_managed_child_if_pid(state, expected_pid)? {
        let _ = child.kill();
    }
    Ok(())
}

pub(crate) fn classify_user_state(
    managed_pid: Option<u32>,
    ready: bool,
    recovery_message: Option<&str>,
) -> CoreUserState {
    if managed_pid.is_some() && ready {
        CoreUserState::Ready
    } else if recovery_message.is_some() {
        CoreUserState::Error
    } else if managed_pid.is_some() {
        CoreUserState::Starting
    } else {
        CoreUserState::Stopped
    }
}

pub(crate) fn gui_status_is_authoritative(state: CoreUserState, has_managed_child: bool) -> bool {
    has_managed_child || matches!(state, CoreUserState::Ready | CoreUserState::Starting)
}

pub(crate) fn set_last_error(
    state: &CoreState,
    error: Option<String>,
) -> crate::error::AppResult<()> {
    *state
        .last_error
        .lock()
        .map_err(|_| "CoreState 锁异常".to_string())? = error;
    Ok(())
}

pub(crate) fn record_start_result<T>(
    state: &CoreState,
    result: crate::error::AppResult<T>,
) -> crate::error::AppResult<T> {
    result.map_err(
        |error| match set_last_error(state, Some(error.message().to_string())) {
            Ok(()) => error,
            Err(state_error) => crate::error::AppError::from(format!(
                "{error}；记录 Core Error 失败：{state_error}"
            )),
        },
    )
}

pub(crate) fn last_error(state: &CoreState) -> crate::error::AppResult<Option<String>> {
    state
        .last_error
        .lock()
        .map(|error| error.clone())
        .map_err(|_| crate::error::AppError::from("CoreState 锁异常".to_string()))
}

pub(crate) async fn persisted_service_core_pid_if_ready(
    app: &AppHandle,
) -> crate::error::AppResult<Option<u32>> {
    let Some(pid) = crate::service::persisted_managed_core_pid(app) else {
        return Ok(None);
    };
    if core_ready_for_pid(mixed_port(app)?, pid).await? {
        Ok(Some(pid))
    } else {
        Ok(None)
    }
}

pub(crate) async fn ensure_managed_core(app: &AppHandle) -> crate::error::AppResult<()> {
    let state = app.state::<CoreState>();
    if let Some(pid) = managed_pid(state.inner())? {
        if core_ready_for_pid(mixed_port(app)?, pid).await? {
            return Ok(());
        }
    }
    if let Some(status) = crate::service::request_service_status(app).await? {
        if status.owns_core && status.core.running {
            return Ok(());
        }
        return Err(("当前 Mihomo 未由 MioProxy 管理，拒绝执行控制操作".to_string()).into());
    }
    if persisted_service_core_pid_if_ready(app).await?.is_some() {
        return Ok(());
    }
    if is_running().await {
        return Err(("检测到非 MioProxy 管理的 Mihomo，拒绝执行控制操作".to_string()).into());
    }
    Err(("Mihomo 尚未启动".to_string()).into())
}

pub(crate) fn mixed_port(app: &AppHandle) -> crate::error::AppResult<u16> {
    let (_, config) = runtime_paths(app)?;
    let Some(content) = crate::config::read_text_file_at(&config, "读取 Mihomo 配置")? else {
        return Ok(7890);
    };
    let runtime = serde_yaml::from_str::<RuntimeConfig>(&content)
        .map_err(|e| format!("读取 Mihomo mixed-port 失败：{e}"))?;
    Ok(runtime.mixed_port.unwrap_or(7890))
}

pub(crate) fn configured_mode(app: &AppHandle) -> crate::error::AppResult<String> {
    let (_, config) = runtime_paths(app)?;
    let Some(content) = crate::config::read_text_file_at(&config, "读取 Mihomo 配置")? else {
        return Ok("rule".to_string());
    };
    let runtime = serde_yaml::from_str::<RuntimeConfig>(&content)
        .map_err(|e| format!("读取 Mihomo mode 失败：{e}"))?;
    Ok(runtime.mode.unwrap_or_else(|| "rule".to_string()))
}

pub(crate) async fn authoritative_mode(app: &AppHandle) -> crate::error::AppResult<String> {
    let configured = configured_mode(app)?;
    let Ok(value) = api_get("/configs").await else {
        return Ok(configured);
    };
    Ok(value
        .get("mode")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .unwrap_or(configured))
}

pub(crate) async fn status_for(
    app: &AppHandle,
    state: CoreUserState,
    recovery_message: Option<String>,
) -> crate::error::AppResult<CoreStatus> {
    let (_, config) = runtime_paths(app)?;
    let current_mode = if state == CoreUserState::Ready {
        authoritative_mode(app).await?
    } else {
        configured_mode(app)?
    };
    Ok(CoreStatus {
        state,
        running: state == CoreUserState::Ready,
        controller: CONTROLLER.to_string(),
        config_path: crate::config::mihomo_path_string(&config),
        mixed_port: mixed_port(app)?,
        mode: current_mode,
        recovery_message,
    })
}

pub(crate) async fn gui_owned_status(
    app: &AppHandle,
    state: &CoreState,
) -> crate::error::AppResult<CoreStatus> {
    let pid = managed_pid(state)?;
    let mut probe_error = None;
    let ready = if let Some(pid) = pid {
        match core_ready_for_pid(mixed_port(app)?, pid).await {
            Ok(ready) => ready,
            Err(error) => {
                probe_error = Some(format!("检查 Mihomo Ready 状态失败：{error}"));
                false
            }
        }
    } else {
        false
    };
    let recovery_message = if ready {
        state.ready_observed.store(true, Ordering::SeqCst);
        None
    } else {
        probe_error.or(last_error(state)?).or_else(|| {
            (pid.is_some() && state.ready_observed.load(Ordering::SeqCst))
                .then(|| "Mihomo 已失去 Ready 状态".to_string())
        })
    };
    let user_state = classify_user_state(pid, ready, recovery_message.as_deref());
    status_for(app, user_state, recovery_message).await
}
