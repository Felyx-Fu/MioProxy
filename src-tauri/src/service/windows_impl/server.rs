use super::*;

pub(crate) fn response_ok(request_id: u64, data: Value) -> ServiceResponse {
    ServiceResponse {
        request_id,
        protocol_version: SERVICE_PROTOCOL_VERSION,
        service_version: SERVICE_VERSION.to_string(),
        ok: true,
        error: None,
        data: Some(data),
    }
}
pub(crate) fn response_error(request_id: u64, error: String) -> ServiceResponse {
    ServiceResponse {
        request_id,
        protocol_version: SERVICE_PROTOCOL_VERSION,
        service_version: SERVICE_VERSION.to_string(),
        ok: false,
        error: Some(error),
        data: None,
    }
}
pub(crate) fn server_attributes(data_dir: &Path) -> crate::error::AppResult<SECURITY_ATTRIBUTES> {
    #[cfg(test)]
    let _ = data_dir;
    #[cfg(test)]
    let sid = "AU".to_string();
    #[cfg(not(test))]
    let sid = {
        let sid_path = data_dir.join(USER_SID_FILE);
        let sid = config::read_text_file_at(&sid_path, "读取 Service 安装用户身份")?
            .ok_or_else(|| {
                crate::error::AppError::from(
                    "读取 Service 安装用户身份失败：文件不存在".to_string(),
                )
            })?
            .trim()
            .to_string();
        validate_sid(&sid)?
    };
    let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})\0");
    let wide = sddl.encode_utf16().collect::<Vec<u16>>();
    let mut descriptor = std::ptr::null_mut();
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if converted == 0 {
        return Err(("创建 Service IPC 安全描述符失败".to_string()).into());
    }
    Ok(SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    })
}
pub(crate) fn create_server(
    first: bool,
    data_dir: &Path,
) -> crate::error::AppResult<NamedPipeServer> {
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(first)
        .max_instances(1)
        .in_buffer_size(16 * 1024)
        .out_buffer_size(16 * 1024);
    let mut attributes = server_attributes(data_dir)?;
    let server = unsafe {
        options.create_with_security_attributes_raw(
            pipe_name(),
            &mut attributes as *mut SECURITY_ATTRIBUTES as *mut std::ffi::c_void,
        )
    }
    .map_err(|e| crate::error::AppError::from(format!("创建 Service IPC 管道失败：{e}")));
    if !attributes.lpSecurityDescriptor.is_null() {
        unsafe {
            let _ = windows_sys::Win32::Foundation::LocalFree(attributes.lpSecurityDescriptor);
        }
    }
    server
}
pub(crate) const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub(crate) async fn read_request_line(
    server: &mut NamedPipeServer,
) -> crate::error::AppResult<String> {
    let mut request = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let read = tokio::time::timeout(Duration::from_secs(5), server.read(&mut chunk))
            .await
            .map_err(|_| "读取 Service 请求超时".to_string())?
            .map_err(|e| format!("读取 Service 请求失败：{e}"))?;
        if read == 0 {
            break;
        }
        let newline = chunk[..read].iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(read, |index| index + 1);
        if request.len() + take > MAX_REQUEST_BYTES {
            return Err(("Service 请求超过大小限制".to_string()).into());
        }
        request.extend_from_slice(&chunk[..take]);
        if newline.is_some() {
            break;
        }
    }
    String::from_utf8(request)
        .map_err(|e| crate::error::AppError::from(format!("Service 请求不是 UTF-8：{e}")))
}
pub(crate) async fn handle_client(
    mut server: NamedPipeServer,
    runtime: &ServiceRuntime,
    expected_token: &str,
) -> crate::error::AppResult<()> {
    let line = read_request_line(&mut server).await?;
    let request = match serde_json::from_str::<ServiceRequest>(&line) {
        Ok(request) => request,
        Err(error) => {
            let line =
                serde_json::to_string(&response_error(0, format!("Service 请求无效：{error}")))
                    .map_err(|error| error.to_string())?
                    + "\n";
            server
                .write_all(line.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
    };
    let response = if request.protocol_version != SERVICE_PROTOCOL_VERSION {
        response_error(
            request.request_id,
            format!(
                "Service 协议版本不匹配：{SERVICE_PROTOCOL_VERSION} != {}",
                request.protocol_version
            ),
        )
    } else if request.client_version != SERVICE_VERSION {
        response_error(
            request.request_id,
            format!(
                "GUI 与 Service 版本不匹配：{SERVICE_VERSION} != {}",
                request.client_version
            ),
        )
    } else if request.token != expected_token {
        response_error(request.request_id, "Service 令牌无效".to_string())
    } else {
        match runtime.handle(request.command).await {
            Ok(data) => response_ok(request.request_id, data),
            Err(error) => response_error(request.request_id, error.message().to_string()),
        }
    };
    let line = serde_json::to_string(&response).map_err(|e| e.to_string())? + "\n";
    server
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("发送 Service 响应失败：{e}"))?;
    server
        .flush()
        .await
        .map_err(|e| crate::error::AppError::from(e.to_string()))
}
pub(crate) async fn create_server_until_ready(
    first: bool,
    data_dir: &Path,
    shutdown: &mut watch::Receiver<bool>,
) -> crate::error::AppResult<Option<NamedPipeServer>> {
    loop {
        match create_server(first, data_dir) {
            Ok(server) => return Ok(Some(server)),
            Err(error) if !first && error.contains("os error 231") => {
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            return Ok(None);
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                }
            }
            Err(error) => return Err(error),
        }
    }
}
pub async fn run_service_daemon(
    data_dir: PathBuf,
    mihomo_path: PathBuf,
    mut shutdown: watch::Receiver<bool>,
) -> crate::error::AppResult<()> {
    mihomo::initialize_secret(&data_dir)?;
    let expected_token = ensure_token(&data_dir)?;
    let runtime = Arc::new(ServiceRuntime::new(data_dir, mihomo_path)?);
    if let Err(error) = runtime.recover().await {
        runtime.set_recovery_error(error.message().to_string())?;
    }
    runtime.ensure_desired_core_ready().await;
    let monitor = tokio::spawn(runtime.clone().monitor(shutdown.clone()));
    let mut first = true;
    let shutdown_result = loop {
        let Some(server) =
            create_server_until_ready(first, &runtime.data_dir, &mut shutdown).await?
        else {
            break runtime.shutdown().await;
        };
        first = false;
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break runtime.shutdown().await;
                }
            }
            connected = server.connect() => {
                if connected.is_ok() {
                    let _ = handle_client(server, &runtime, &expected_token).await;
                }
            }
        }
    };
    monitor.abort();
    shutdown_result
}
pub async fn run_service_console(
    data_dir: PathBuf,
    mihomo_path: PathBuf,
) -> crate::error::AppResult<()> {
    let (sender, receiver) = watch::channel(false);
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = sender.send(true);
    });
    run_service_daemon(data_dir, mihomo_path, receiver).await
}
/// Developer/validation helper. The normal product UI never calls this.
pub fn port_diagnostics(port: u16) -> crate::error::AppResult<Value> {
    serde_json::to_value(config::windows_tcp_listener_diagnostics(port, None)?)
        .map_err(|error| crate::error::AppError::from(error.to_string()))
}
