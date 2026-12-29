use super::*;

pub(crate) fn stop_installed_service() -> crate::error::AppResult<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|error| format!("打开 MioProxy Service Manager 失败：{error}"))?;
    let service = manager
        .open_service(
            SERVICE_NAME,
            ServiceAccess::STOP | ServiceAccess::QUERY_STATUS,
        )
        .map_err(|error| format!("打开 MioProxy Service 失败：{error}"))?;
    let status = service
        .query_status()
        .map_err(|error| format!("查询 MioProxy Service 状态失败：{error}"))?;
    if status.current_state != ServiceState::Stopped {
        match service.stop() {
            Ok(_) => {}
            Err(windows_service::Error::Winapi(error)) if error.raw_os_error() == Some(1062) => {}
            Err(error) => return Err((format!("停止 MioProxy Service 失败：{error}")).into()),
        }
    }
    let stopped = (0..100).any(|_| {
        let is_stopped = service
            .query_status()
            .map(|next| next.current_state == ServiceState::Stopped)
            .unwrap_or(false);
        if !is_stopped {
            std::thread::sleep(Duration::from_millis(100));
        }
        is_stopped
    });
    if !stopped {
        return Err(("MioProxy Service 未能在 10 秒内停止，拒绝进入安装阶段".to_string()).into());
    }
    let final_status = service
        .query_status()
        .map_err(|error| format!("查询 MioProxy Service 停止结果失败：{error}"))?;
    if final_status.exit_code != ServiceExitCode::NO_ERROR {
        return Err(
            ("MioProxy Service 停止时未完成 TUN/网络恢复，拒绝进入安装阶段".to_string()).into(),
        );
    }
    Ok(())
}
pub(crate) fn start_installed_service_once() -> crate::error::AppResult<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|error| format!("打开 MioProxy Service Manager 失败：{error}"))?;
    let service = manager
        .open_service(
            SERVICE_NAME,
            ServiceAccess::START | ServiceAccess::QUERY_STATUS,
        )
        .map_err(|error| format!("打开 MioProxy Service 失败：{error}"))?;
    let status = service
        .query_status()
        .map_err(|error| format!("查询 MioProxy Service 状态失败：{error}"))?;
    if status.current_state == ServiceState::Stopped {
        match service.start::<&str>(&[]) {
            Ok(()) => {}
            Err(windows_service::Error::Winapi(error)) if error.raw_os_error() == Some(1056) => {}
            Err(error) => return Err((format!("重新启动 MioProxy Service 失败：{error}")).into()),
        }
    }
    Ok(())
}
pub(crate) fn start_installed_service() -> crate::error::AppResult<()> {
    start_installed_service_once()?;
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|error| format!("打开 MioProxy Service Manager 失败：{error}"))?;
    let service = manager
        .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
        .map_err(|error| format!("打开 MioProxy Service 失败：{error}"))?;
    let running = (0..100).any(|_| {
        let is_running = service
            .query_status()
            .map(|next| next.current_state == ServiceState::Running)
            .unwrap_or(false);
        if !is_running {
            std::thread::sleep(Duration::from_millis(100));
        }
        is_running
    });
    if !running {
        return Err(("MioProxy Service 未能在 10 秒内恢复 Running".to_string()).into());
    }
    Ok(())
}
pub(crate) fn verify_stopped_for_update() -> crate::error::AppResult<()> {
    if !service_is_installed()? {
        return Ok(());
    }
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|error| format!("打开 MioProxy Service Manager 失败：{error}"))?;
    let service = manager
        .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
        .map_err(|error| format!("打开 MioProxy Service 失败：{error}"))?;
    let status = service
        .query_status()
        .map_err(|error| format!("查询 MioProxy Service 状态失败：{error}"))?;
    if status.current_state != ServiceState::Stopped {
        return Err(("MioProxy Service 仍在运行，拒绝启动更新安装器".to_string()).into());
    }
    if status.exit_code != ServiceExitCode::NO_ERROR {
        return Err(
            ("MioProxy Service 上次停止未完成网络清理，拒绝启动更新安装器".to_string()).into(),
        );
    }
    Ok(())
}
pub(crate) async fn prepare_for_update(app: &AppHandle) -> crate::error::AppResult<()> {
    let installed = service_is_installed()?;
    let status = match request_service_status_for_update(app).await? {
        UpdateServiceStatus::NotInstalled if installed => {
            return Err(("MioProxy Service 已安装但 IPC 不可用，拒绝更新".to_string()).into());
        }
        UpdateServiceStatus::NotInstalled => return Ok(()),
        UpdateServiceStatus::Stopped => return verify_stopped_for_update(),
        UpdateServiceStatus::Running(status) => status,
    };
    if status.tun_status != "disabled" {
        let Some(response) = try_request(
            app,
            ServiceCommand::TunSetEnabled {
                enabled: false,
                profile_id: None,
                system_proxy_enabled: false,
            },
        )
        .await?
        else {
            return Err(("MioProxy Service TUN 清理后 IPC 丢失，拒绝更新".to_string()).into());
        };
        let tun: ServiceTunData = data(response)?;
        if tun.status != "disabled" {
            return Err((format!(
                "MioProxy Service TUN 未恢复为 disabled（当前 {}），拒绝更新",
                tun.status
            ))
            .into());
        }
    }
    if status.owns_core || status.core.running {
        let Some(response) = try_request(app, ServiceCommand::Stop).await? else {
            return Err(("停止受管 Mihomo 后 IPC 丢失，拒绝更新".to_string()).into());
        };
        let core: crate::mihomo::CoreStatus = data(response)?;
        if core.running || mihomo::is_running().await {
            return Err(("受管 Mihomo 未完全停止，拒绝更新".to_string()).into());
        }
    }
    if installed {
        stop_installed_service()?;
    }
    verify_stopped_for_update()
}
pub(crate) async fn resume_after_update_failure(
    app: &AppHandle,
    should_restart: bool,
) -> crate::error::AppResult<()> {
    if !should_restart || !service_is_installed()? {
        return Ok(());
    }
    start_installed_service()?;
    for _ in 0..100 {
        if try_request(app, ServiceCommand::Status).await?.is_some() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(("MioProxy Service 已启动但 IPC 未在 10 秒内恢复".to_string()).into())
}
