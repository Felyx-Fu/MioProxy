use super::*;

pub(crate) static REQUEST_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());
pub(crate) static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
pub(crate) const IPC_TIMEOUT: Duration = Duration::from_secs(5);
#[derive(Debug, Clone)]
pub(crate) struct ServiceIpcError {
    pub(crate) connectivity: ServiceConnectivity,
    pub(crate) request_written: bool,
    pub(crate) message: String,
}
impl ServiceIpcError {
    pub(crate) fn new(
        connectivity: ServiceConnectivity,
        request_written: bool,
        message: impl Into<String>,
    ) -> Self {
        Self {
            connectivity,
            request_written,
            message: message.into(),
        }
    }
}
impl std::fmt::Display for ServiceIpcError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}
impl std::error::Error for ServiceIpcError {}
pub(crate) fn is_admin() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}
pub(crate) struct JobGuard {
    pub(crate) handle: HANDLE,
}
unsafe impl Send for JobGuard {}
unsafe impl Sync for JobGuard {}
impl JobGuard {
    pub(crate) fn new() -> crate::error::AppResult<Self> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(("创建 Mihomo Job Object 失败".to_string()).into());
        }
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            unsafe { CloseHandle(handle) };
            return Err(("配置 Mihomo Job Object 失败".to_string()).into());
        }
        Ok(Self { handle })
    }
    pub(crate) fn assign(&self, process_id: u32) -> crate::error::AppResult<()> {
        let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, process_id) };
        if process.is_null() {
            return Err(("打开 Mihomo 进程失败，无法绑定 Job Object".to_string()).into());
        }
        let assigned = unsafe { AssignProcessToJobObject(self.handle, process) };
        unsafe { CloseHandle(process) };
        if assigned == 0 {
            return Err(("绑定 Mihomo Job Object 失败".to_string()).into());
        }
        Ok(())
    }
}
impl Drop for JobGuard {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.handle) };
    }
}
pub(crate) fn ensure_token(data_dir: &Path) -> crate::error::AppResult<String> {
    fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let path = token_path(data_dir);
    if let Some(token) = config::read_text_file_at(&path, "读取 Service 令牌")? {
        if !token.trim().is_empty() {
            return Ok(token.trim().to_string());
        }
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("生成 Service 令牌失败：{e}"))?;
    let token = config::hex_encode(&bytes);
    write_atomic(&path, token.as_bytes())?;
    Ok(token)
}
pub(crate) fn sid_to_string(
    sid: windows_sys::Win32::Security::PSID,
    label: &str,
) -> crate::error::AppResult<String> {
    if sid.is_null() {
        return Err((format!("{label}为空")).into());
    }
    let mut sid_text = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut sid_text) } == 0 {
        return Err((format!("格式化{label}失败")).into());
    }
    let mut length = 0;
    unsafe {
        while *sid_text.add(length) != 0 {
            length += 1;
        }
    }
    let sid = unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(sid_text, length)) };
    unsafe {
        let _ = windows_sys::Win32::Foundation::LocalFree(sid_text as _);
    }
    Ok(sid)
}
pub(crate) fn current_process_user_sid() -> crate::error::AppResult<String> {
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err((format!(
            "读取 Service 安装用户令牌失败：{}",
            io::Error::last_os_error()
        ))
        .into());
    }
    let mut required_length = 0;
    let queried = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut required_length,
        )
    };
    if queried != 0 || required_length == 0 {
        unsafe { CloseHandle(token) };
        return Err(("读取 Service 安装用户 SID 大小失败".to_string()).into());
    }
    let mut buffer = vec![0u8; required_length as usize];
    let result = if unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr() as *mut std::ffi::c_void,
            required_length,
            &mut required_length,
        )
    } == 0
    {
        Err((format!(
            "读取 Service 安装用户 SID 失败：{}",
            io::Error::last_os_error()
        ))
        .into())
    } else {
        let token_user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
        sid_to_string(token_user.User.Sid, "Service 安装用户 SID")
    };
    unsafe { CloseHandle(token) };
    result
}
pub(crate) fn validate_sid(raw: &str) -> crate::error::AppResult<String> {
    let sid = raw.trim();
    if !sid.starts_with("S-")
        || sid
            .chars()
            .any(|character| !character.is_ascii_alphanumeric() && character != '-')
    {
        return Err(("Service 安装用户 SID 无效".to_string()).into());
    }
    Ok(sid.to_string())
}
pub fn ensure_install_user_sid(
    data_dir: &Path,
    explicit_sid: Option<&str>,
) -> crate::error::AppResult<()> {
    let sid = match explicit_sid {
        Some(sid) => validate_sid(sid)?,
        None => current_process_user_sid()?,
    };
    write_atomic(&data_dir.join(USER_SID_FILE), sid.as_bytes())
        .map_err(|e| crate::error::AppError::from(format!("保存 Service 安装用户身份失败：{e}")))
}
pub fn ensure_install_token(data_dir: &Path) -> crate::error::AppResult<()> {
    ensure_token(data_dir).map(|_| ())
}
pub(crate) fn client_token(app: &AppHandle) -> crate::error::AppResult<String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let path = token_path(&data_dir);
    config::read_text_file_at(&path, "读取 Service 令牌")?
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            crate::error::AppError::from(
                "MioProxy Service 令牌不存在，请先启动或安装 Service".to_string(),
            )
        })
}
pub(crate) fn is_pipe_missing(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(2 | 3))
}
pub(crate) fn is_pipe_busy(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(121 | 231))
}
pub(crate) fn pipe_name() -> String {
    #[cfg(test)]
    if let Some(name) = std::env::var_os("MIOPROXY_TEST_PIPE_NAME") {
        return name.to_string_lossy().into_owned();
    }
    PIPE_NAME.to_string()
}
pub(crate) fn service_is_installed() -> crate::error::AppResult<bool> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|error| format!("查询 MioProxy Service 失败：{error}"))?;
    match manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS) {
        Ok(_) => Ok(true),
        Err(windows_service::Error::Winapi(error)) if error.raw_os_error() == Some(1060) => {
            Ok(false)
        }
        Err(error) => Err((format!("查询 MioProxy Service 失败：{error}")).into()),
    }
}
pub(crate) fn installed_service_state() -> crate::error::AppResult<Option<ServiceState>> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|error| format!("查询 MioProxy Service 状态失败：{error}"))?;
    let service = match manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS) {
        Ok(service) => service,
        Err(windows_service::Error::Winapi(error)) if error.raw_os_error() == Some(1060) => {
            return Ok(None);
        }
        Err(error) => return Err((format!("查询 MioProxy Service 状态失败：{error}")).into()),
    };
    service
        .query_status()
        .map(|status| Some(status.current_state))
        .map_err(|error| {
            crate::error::AppError::from(format!("查询 MioProxy Service 状态失败：{error}"))
        })
}
pub(crate) fn project_scm_state(state: Option<ServiceState>) -> ServiceProjectionState {
    match state {
        None | Some(ServiceState::Stopped) => ServiceProjectionState::Stopped,
        Some(ServiceState::StopPending) => ServiceProjectionState::Reconnecting,
        Some(ServiceState::StartPending | ServiceState::ContinuePending) => {
            ServiceProjectionState::Starting
        }
        Some(ServiceState::Running) => ServiceProjectionState::Running,
        Some(ServiceState::PausePending | ServiceState::Paused) => ServiceProjectionState::Error,
    }
}
#[cfg(not(test))]
pub(crate) fn service_process_id() -> crate::error::AppResult<Option<u32>> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|error| format!("查询 MioProxy Service 失败：{error}"))?;
    let service = manager
        .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
        .map_err(|error| format!("查询 MioProxy Service 失败：{error}"))?;
    service
        .query_status()
        .map(|status| status.process_id)
        .map_err(|error| {
            crate::error::AppError::from(format!("查询 MioProxy Service 进程失败：{error}"))
        })
}
#[cfg(not(test))]
pub(crate) fn verify_service_pipe(client: &NamedPipeClient) -> crate::error::AppResult<()> {
    let mut server_pid = 0;
    let ok = unsafe { GetNamedPipeServerProcessId(client.as_raw_handle(), &mut server_pid) };
    if ok == 0 {
        return Err(("无法确认 MioProxy Service IPC 服务端身份".to_string()).into());
    }
    let expected_pid = service_process_id()?.ok_or_else(|| {
        crate::error::AppError::from("MioProxy Service 当前没有运行进程".to_string())
    })?;
    if server_pid != expected_pid {
        return Err(("MioProxy Service IPC 服务端身份不匹配".to_string()).into());
    }
    Ok(())
}
#[cfg(test)]
pub(crate) fn verify_service_pipe(_client: &NamedPipeClient) -> crate::error::AppResult<()> {
    Ok(())
}
pub(crate) async fn open_client() -> Result<NamedPipeClient, io::Error> {
    for _ in 0..20 {
        match ClientOptions::new().open(pipe_name()) {
            Ok(client) => return Ok(client),
            Err(error) if is_pipe_busy(&error) => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "MioProxy Service IPC 忙，重试超时",
    ))
}
pub(crate) fn scm_connectivity(state: Option<ServiceState>) -> ServiceConnectivity {
    match state {
        None => ServiceConnectivity::NotInstalled,
        Some(ServiceState::Stopped) => ServiceConnectivity::ServiceStopped,
        Some(ServiceState::StopPending) => ServiceConnectivity::Transient,
        Some(ServiceState::StartPending | ServiceState::ContinuePending) => {
            ServiceConnectivity::ScmStarting
        }
        Some(ServiceState::Running) => ServiceConnectivity::Ready,
        Some(ServiceState::PausePending | ServiceState::Paused) => {
            ServiceConnectivity::CommandFailure
        }
    }
}
pub(crate) fn classify_pipe_open_error(error: &io::Error) -> ServiceIpcError {
    let connectivity = if is_pipe_busy(error) || error.kind() == io::ErrorKind::TimedOut {
        ServiceConnectivity::Transient
    } else {
        match installed_service_state() {
            Ok(Some(ServiceState::Running)) => ServiceConnectivity::PipeNotReady,
            Ok(state) => scm_connectivity(state),
            Err(_) => ServiceConnectivity::Transient,
        }
    };
    let message = match connectivity {
        ServiceConnectivity::NotInstalled => {
            "MioProxy Service 未安装，允许使用未特权的开发回退路径"
        }
        ServiceConnectivity::ServiceStopped => "MioProxy Service 已安装但当前处于 Stopped",
        ServiceConnectivity::ScmStarting => "MioProxy Service 正在启动，等待 Named Pipe 就绪",
        ServiceConnectivity::Transient => "MioProxy Service IPC 暂时不可用，等待重新连接",
        ServiceConnectivity::PipeNotReady => "MioProxy Service 已运行但 Named Pipe 尚未就绪",
        ServiceConnectivity::Ready => "MioProxy Service IPC 已就绪但连接失败",
        ServiceConnectivity::Ambiguous => "MioProxy Service IPC 状态不明确，等待权威状态",
        ServiceConnectivity::ProtocolFailure => "MioProxy Service IPC 协议不可用",
        ServiceConnectivity::AuthenticationFailure => "MioProxy Service IPC 身份验证不可用",
        ServiceConnectivity::CommandFailure => "MioProxy Service 无法接受 IPC 连接",
    };
    let suffix = if error.to_string().is_empty() {
        String::new()
    } else {
        format!("：{error}")
    };
    ServiceIpcError::new(connectivity, false, format!("{message}{suffix}"))
}
pub(crate) fn classified_error(
    connectivity: ServiceConnectivity,
    request_written: bool,
    message: impl Into<String>,
) -> ServiceIpcError {
    ServiceIpcError::new(connectivity, request_written, message)
}
pub(crate) fn classify_update_service_error(
    error: ServiceIpcError,
) -> Result<UpdateServiceStatus, ServiceIpcError> {
    if error.request_written {
        return Err(error);
    }
    match error.connectivity {
        ServiceConnectivity::NotInstalled => Ok(UpdateServiceStatus::NotInstalled),
        ServiceConnectivity::ServiceStopped => Ok(UpdateServiceStatus::Stopped),
        _ => Err(error),
    }
}
pub(crate) fn ensure_update_ownership(ownership_conflict: bool) -> crate::error::AppResult<()> {
    if ownership_conflict {
        Err(("MioProxy Service 检测到外部 Controller/Core 所有权冲突，拒绝更新".to_string()).into())
    } else {
        Ok(())
    }
}
pub(crate) fn update_scm_snapshot_status(
    state: Option<ServiceState>,
) -> crate::error::AppResult<Option<UpdateServiceStatus>> {
    match state {
        None => Ok(Some(UpdateServiceStatus::NotInstalled)),
        Some(ServiceState::Stopped) => Ok(Some(UpdateServiceStatus::Stopped)),
        Some(ServiceState::Running) => Ok(None),
        Some(state) => {
            Err((format!("MioProxy Service 处于 {state:?}，拒绝生成更新运行时快照")).into())
        }
    }
}
pub(crate) fn response_error_connectivity(error: &str) -> ServiceConnectivity {
    if error.contains("令牌无效") || error.contains("令牌") && error.contains("无效") {
        ServiceConnectivity::AuthenticationFailure
    } else if error.contains("版本不匹配") || error.contains("协议") {
        ServiceConnectivity::ProtocolFailure
    } else {
        ServiceConnectivity::CommandFailure
    }
}
pub(crate) async fn try_request_classified(
    app: &AppHandle,
    command: ServiceCommand,
    request_id: u64,
) -> Result<Option<ServiceResponse>, ServiceIpcError> {
    let _request = tokio::time::timeout(IPC_TIMEOUT, REQUEST_LOCK.lock())
        .await
        .map_err(|_| {
            classified_error(
                ServiceConnectivity::Transient,
                false,
                "等待 MioProxy Service IPC 请求锁超时",
            )
        })?;
    let mut client = match open_client().await {
        Ok(client) => client,
        Err(error) if is_pipe_missing(&error) => {
            let classified = classify_pipe_open_error(&error);
            if classified.connectivity == ServiceConnectivity::NotInstalled {
                return Err(classified);
            }
            return Err(classified);
        }
        Err(error) => return Err(classify_pipe_open_error(&error)),
    };
    verify_service_pipe(&client).map_err(|error| {
        classified_error(
            ServiceConnectivity::AuthenticationFailure,
            false,
            format!("MioProxy Service IPC 身份确认失败：{error}"),
        )
    })?;
    let token = client_token(app).map_err(|error| {
        classified_error(
            ServiceConnectivity::AuthenticationFailure,
            false,
            error.message().to_string(),
        )
    })?;
    let request = ServiceRequest {
        request_id,
        protocol_version: SERVICE_PROTOCOL_VERSION,
        client_version: SERVICE_VERSION.to_string(),
        token,
        command,
    };
    let line = serde_json::to_string(&request).map_err(|error| {
        classified_error(
            ServiceConnectivity::CommandFailure,
            false,
            error.to_string(),
        )
    })? + "\n";
    tokio::time::timeout(IPC_TIMEOUT, client.write_all(line.as_bytes()))
        .await
        .map_err(|_| {
            classified_error(
                ServiceConnectivity::Ambiguous,
                true,
                "写入 Service 请求超时；请求结果不明确，等待权威状态",
            )
        })?
        .map_err(|error| {
            classified_error(
                ServiceConnectivity::Ambiguous,
                true,
                format!("写入 Service 请求失败；请求结果不明确：{error}"),
            )
        })?;
    tokio::time::timeout(IPC_TIMEOUT, client.flush())
        .await
        .map_err(|_| {
            classified_error(
                ServiceConnectivity::Ambiguous,
                true,
                "发送 Service 请求超时；请求结果不明确，等待权威状态",
            )
        })?
        .map_err(|error| {
            classified_error(
                ServiceConnectivity::Ambiguous,
                true,
                format!("发送 Service 请求失败；请求结果不明确：{error}"),
            )
        })?;
    let mut reader = BufReader::new(client);
    let mut response_line = String::new();
    let bytes_read = tokio::time::timeout(IPC_TIMEOUT, reader.read_line(&mut response_line))
        .await
        .map_err(|_| {
            classified_error(
                ServiceConnectivity::Ambiguous,
                true,
                "读取 Service 响应超时；请求结果不明确，等待权威状态",
            )
        })?
        .map_err(|error| {
            classified_error(
                ServiceConnectivity::Ambiguous,
                true,
                format!("读取 Service 响应失败；请求结果不明确：{error}"),
            )
        })?;
    if bytes_read == 0 {
        return Err(classified_error(
            ServiceConnectivity::Ambiguous,
            true,
            "Service 已关闭 IPC 响应；请求结果不明确，等待权威状态",
        ));
    }
    let response = serde_json::from_str::<ServiceResponse>(&response_line).map_err(|error| {
        classified_error(
            ServiceConnectivity::Ambiguous,
            true,
            format!("Service 响应无效；请求结果不明确：{error}"),
        )
    })?;
    if response.request_id != request_id {
        return Err(classified_error(
            ServiceConnectivity::ProtocolFailure,
            true,
            format!(
                "MioProxy Service 响应请求 ID 不匹配：请求={}，响应={}",
                request_id, response.request_id
            ),
        ));
    }
    if response.protocol_version != SERVICE_PROTOCOL_VERSION {
        return Err(classified_error(
            ServiceConnectivity::ProtocolFailure,
            true,
            format!(
                "MioProxy Service 协议版本不匹配：GUI={}，Service={}",
                SERVICE_PROTOCOL_VERSION, response.protocol_version
            ),
        ));
    }
    if response.service_version != SERVICE_VERSION {
        return Err(classified_error(
            ServiceConnectivity::ProtocolFailure,
            true,
            format!(
                "MioProxy Service 版本不匹配：GUI={}，Service={}",
                SERVICE_VERSION, response.service_version
            ),
        ));
    }
    if !response.ok {
        let message = response
            .error
            .unwrap_or_else(|| "MioProxy Service 请求失败".to_string());
        return Err(classified_error(
            response_error_connectivity(&message),
            true,
            message,
        ));
    }
    Ok(Some(response))
}
pub(crate) async fn try_request(
    app: &AppHandle,
    command: ServiceCommand,
) -> crate::error::AppResult<Option<ServiceResponse>> {
    let request_id = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    match try_request_classified(app, command, request_id).await {
        Ok(result) => Ok(result),
        Err(error) if error.connectivity == ServiceConnectivity::NotInstalled => Ok(None),
        Err(error) => Err((error.to_string()).into()),
    }
}
pub(crate) fn is_optional_ipc_transport_error(error: &str) -> bool {
    error.starts_with("连接 MioProxy Service 失败：")
        || error.starts_with("写入 Service 请求失败：")
        || error.starts_with("发送 Service 请求失败：")
        || error.starts_with("读取 Service 响应失败：")
        || error == "等待 MioProxy Service IPC 请求锁超时"
        || error == "写入 Service 请求超时"
        || error == "发送 Service 请求超时"
        || error == "读取 Service 响应超时"
        || error.starts_with("MioProxy Service IPC 暂时不可用")
        || error.starts_with("MioProxy Service 正在启动")
        || error.starts_with("MioProxy Service 已运行但 Named Pipe 尚未就绪")
}
pub(crate) async fn optional_request(
    app: &AppHandle,
    command: ServiceCommand,
) -> crate::error::AppResult<Option<ServiceResponse>> {
    match try_request(app, command).await {
        Err(error) if is_optional_ipc_transport_error(&error) => Ok(None),
        result => result,
    }
}
pub(crate) fn data<T: for<'de> Deserialize<'de>>(
    response: ServiceResponse,
) -> crate::error::AppResult<T> {
    serde_json::from_value(
        response
            .data
            .ok_or_else(|| crate::error::AppError::from("Service 响应缺少数据".to_string()))?,
    )
    .map_err(|e| crate::error::AppError::from(format!("Service 响应数据无效：{e}")))
}
pub(crate) async fn service_status(
    app: AppHandle,
) -> crate::error::AppResult<ServiceConnectionStatus> {
    let scm_state = match installed_service_state() {
        Ok(state) => state,
        Err(error) => {
            return Ok(ServiceConnectionStatus::disconnected(
                ServiceProjectionState::Error,
                Some(error.message().to_string()),
                false,
            ));
        }
    };
    let scm_projection = project_scm_state(scm_state);
    if scm_projection != ServiceProjectionState::Running {
        let error = (scm_projection == ServiceProjectionState::Error)
            .then(|| format!("MioProxy Service 处于不受支持的 SCM 状态：{scm_state:?}"));
        return Ok(ServiceConnectionStatus::disconnected_with(
            scm_projection,
            error,
            false,
            scm_connectivity(scm_state),
        ));
    }
    // Health checks are deliberately short and non-disruptive. A service
    // which is still starting must be represented as unavailable so the GUI
    // can reconnect in the background, not stalled behind a full IPC timeout.
    let response = match tokio::time::timeout(
        Duration::from_millis(250),
        try_request_classified(
            &app,
            ServiceCommand::Status,
            NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed),
        ),
    )
    .await
    {
        Err(_) => {
            return Ok(ServiceConnectionStatus::disconnected_with(
                ServiceProjectionState::Reconnecting,
                Some("MioProxy Service health check timed out".to_string()),
                false,
                ServiceConnectivity::Transient,
            ));
        }
        Ok(response) => response,
    };
    let response = match response {
        Ok(response) => response,
        Err(error) if error.connectivity == ServiceConnectivity::ProtocolFailure => {
            return Ok(ServiceConnectionStatus::disconnected_with(
                ServiceProjectionState::Error,
                Some(error.to_string()),
                true,
                ServiceConnectivity::ProtocolFailure,
            ));
        }
        Err(error) => {
            let projection = match error.connectivity {
                ServiceConnectivity::ScmStarting
                | ServiceConnectivity::PipeNotReady
                | ServiceConnectivity::Transient
                | ServiceConnectivity::Ambiguous => ServiceProjectionState::Reconnecting,
                ServiceConnectivity::AuthenticationFailure
                | ServiceConnectivity::CommandFailure => ServiceProjectionState::Error,
                ServiceConnectivity::NotInstalled | ServiceConnectivity::ServiceStopped => {
                    ServiceProjectionState::Stopped
                }
                ServiceConnectivity::Ready => ServiceProjectionState::Reconnecting,
                ServiceConnectivity::ProtocolFailure => ServiceProjectionState::Error,
            };
            return Ok(ServiceConnectionStatus::disconnected_with(
                projection,
                Some(error.to_string()),
                false,
                error.connectivity,
            ));
        }
    };
    let Some(response) = response else {
        return Ok(ServiceConnectionStatus::disconnected_with(
            ServiceProjectionState::Reconnecting,
            None,
            false,
            ServiceConnectivity::Transient,
        ));
    };
    let status: ServiceStatusData = match data(response) {
        Ok(status) => status,
        Err(error) => {
            return Ok(ServiceConnectionStatus::disconnected(
                ServiceProjectionState::Error,
                Some(error.message().to_string()),
                false,
            ));
        }
    };
    Ok(ServiceConnectionStatus {
        state: ServiceProjectionState::Running,
        reachable: true,
        protocol_version: SERVICE_PROTOCOL_VERSION,
        service_version: Some(SERVICE_VERSION.to_string()),
        version_mismatch: false,
        error: None,
        admin: status.admin,
        owns_core: status.owns_core,
        core_running: status.core.running,
        ownership_conflict: status.ownership_conflict,
        tun_status: Some(status.tun_status),
        tun_message: status.tun_message,
        desired_core_running: status.desired_core_running,
        core_recovery_message: status.core_recovery_message,
        connectivity: ServiceConnectivity::Ready,
    })
}
pub(crate) async fn service_tun_status(
    app: &AppHandle,
) -> crate::error::AppResult<Option<crate::tun::TunStatusSnapshot>> {
    match try_request_classified(
        app,
        ServiceCommand::Status,
        NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed),
    )
    .await
    {
        Ok(Some(response)) => {
            let status: ServiceStatusData = data(response)?;
            Ok(Some(snapshot_from_service_status(status, false)))
        }
        Ok(None) => Ok(None),
        Err(error)
            if matches!(
                error.connectivity,
                ServiceConnectivity::ServiceStopped
                    | ServiceConnectivity::ScmStarting
                    | ServiceConnectivity::PipeNotReady
                    | ServiceConnectivity::Transient
                    | ServiceConnectivity::Ambiguous
            ) =>
        {
            Ok(Some(unavailable_tun_snapshot(false, error.to_string())))
        }
        Err(error) => Err((error.to_string()).into()),
    }
}
pub(crate) async fn request_core(
    app: &AppHandle,
    command: ServiceCommand,
) -> crate::error::AppResult<Option<crate::mihomo::CoreStatus>> {
    let Some(response) = try_request(app, command).await? else {
        return Ok(None);
    };
    data(response).map(Some)
}
#[cfg(feature = "validation-fault-injection")]
pub(crate) async fn validation_crash_managed_core(
    app: AppHandle,
) -> crate::error::AppResult<Value> {
    let Some(response) = try_request(&app, ServiceCommand::ValidationCrashManagedCore).await?
    else {
        return Err(("MioProxy Service IPC 不可用，无法注入受管 Mihomo 故障".to_string()).into());
    };
    Ok(response.data.unwrap_or(Value::Null))
}
pub(crate) async fn request_core_update(
    app: &AppHandle,
    command: ServiceCommand,
) -> crate::error::AppResult<Option<crate::core_update::CoreUpdateStatus>> {
    let Some(response) = try_request(app, command).await? else {
        return Ok(None);
    };
    data(response).map(Some)
}
pub(crate) async fn request_service_status(
    app: &AppHandle,
) -> crate::error::AppResult<Option<ServiceStatusData>> {
    let Some(response) = optional_request(app, ServiceCommand::Status).await? else {
        return Ok(None);
    };
    data(response).map(Some)
}
pub(crate) async fn request_service_status_for_update(
    app: &AppHandle,
) -> crate::error::AppResult<UpdateServiceStatus> {
    if let Some(status) = update_scm_snapshot_status(installed_service_state()?)? {
        return Ok(status);
    }
    match try_request_classified(
        app,
        ServiceCommand::Status,
        NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed),
    )
    .await
    {
        Ok(Some(response)) => {
            let status: ServiceStatusData = data(response)?;
            ensure_update_ownership(status.ownership_conflict)?;
            Ok(UpdateServiceStatus::Running(Box::new(status)))
        }
        Ok(None) => Ok(UpdateServiceStatus::NotInstalled),
        Err(error) => classify_update_service_error(error)
            .map_err(|error| crate::error::AppError::from(error.to_string())),
    }
}
pub(crate) async fn request_reload(app: &AppHandle) -> crate::error::AppResult<Option<Value>> {
    let Some(response) = optional_request(app, ServiceCommand::Reload).await? else {
        return Ok(None);
    };
    Ok(Some(response.data.unwrap_or(Value::Null)))
}
pub(crate) async fn request_apply_profile(
    app: &AppHandle,
    profile_id: &str,
) -> crate::error::AppResult<Option<crate::config::ConfigApplyResult>> {
    let Some(response) = optional_request(
        app,
        ServiceCommand::ApplyProfile {
            profile_id: profile_id.to_string(),
        },
    )
    .await?
    else {
        return Ok(None);
    };
    data(response).map(Some)
}
pub(crate) fn tun_actual_state(
    status: &str,
    external_detected: bool,
) -> crate::reconciliation::TunActualState {
    if external_detected {
        return crate::reconciliation::TunActualState::External;
    }
    match status {
        "disabled" => crate::reconciliation::TunActualState::Disabled,
        "running" => crate::reconciliation::TunActualState::Enabled,
        "starting" | "stopping" => crate::reconciliation::TunActualState::Transitioning,
        _ => crate::reconciliation::TunActualState::Unknown,
    }
}
pub(crate) fn snapshot_from_service_status(
    status: ServiceStatusData,
    desired_enabled: bool,
) -> crate::tun::TunStatusSnapshot {
    let tun_status = match status.tun_status.as_str() {
        "disabled" => crate::tun::TunStatus::Disabled,
        "starting" => crate::tun::TunStatus::Starting,
        "running" => crate::tun::TunStatus::Running,
        "stopping" => crate::tun::TunStatus::Stopping,
        _ => crate::tun::TunStatus::Error,
    };
    crate::tun::TunStatusSnapshot {
        status: tun_status,
        message: status.tun_message,
        admin: status.admin,
        profile_id: status.tun_profile_id,
        snapshot: status.tun_snapshot,
        desired_enabled,
        actual_state: crate::tun::tun_state_for_status(tun_status).0,
        owner: crate::tun::tun_state_for_status(tun_status).1,
        external_detected: false,
        projection: match tun_status {
            crate::tun::TunStatus::Starting => crate::reconciliation::TunProjectionState::Enabling,
            crate::tun::TunStatus::Running => crate::reconciliation::TunProjectionState::On,
            crate::tun::TunStatus::Stopping => crate::reconciliation::TunProjectionState::Disabling,
            crate::tun::TunStatus::Error => crate::reconciliation::TunProjectionState::Error,
            crate::tun::TunStatus::Disabled => {
                if desired_enabled {
                    crate::reconciliation::TunProjectionState::Recovering
                } else {
                    crate::reconciliation::TunProjectionState::Off
                }
            }
        },
    }
}
pub(crate) fn unavailable_tun_snapshot(
    desired_enabled: bool,
    message: impl Into<String>,
) -> crate::tun::TunStatusSnapshot {
    crate::tun::TunStatusSnapshot {
        status: crate::tun::TunStatus::Error,
        message: Some(message.into()),
        admin: false,
        profile_id: None,
        snapshot: None,
        desired_enabled,
        actual_state: crate::tun::TunActualState::Unknown,
        owner: crate::tun::TunOwner::Unknown,
        external_detected: false,
        projection: crate::reconciliation::TunProjectionState::Recovering,
    }
}
pub(crate) fn external_tun_snapshot(
    desired_enabled: bool,
    message: impl Into<String>,
) -> crate::tun::TunStatusSnapshot {
    crate::tun::TunStatusSnapshot {
        status: crate::tun::TunStatus::Disabled,
        message: Some(message.into()),
        admin: is_admin(),
        profile_id: None,
        snapshot: None,
        desired_enabled,
        actual_state: crate::tun::TunActualState::ExternalTun,
        owner: crate::tun::TunOwner::External,
        external_detected: true,
        projection: crate::reconciliation::TunProjectionState::External,
    }
}
pub(crate) async fn request_tun(
    app: &AppHandle,
    enabled: bool,
    profile_id: Option<String>,
    system_proxy_enabled: bool,
) -> crate::error::AppResult<Option<crate::tun::TunStatusSnapshot>> {
    if let Some(message) = crate::tun::foreign_tun_conflict()? {
        return Ok(Some(external_tun_snapshot(enabled, message)));
    }
    if !service_is_installed()? {
        return Ok(None);
    }
    if enabled && matches!(installed_service_state()?, Some(ServiceState::Stopped)) {
        tokio::task::spawn_blocking(start_installed_service_once)
            .await
            .map_err(|error| format!("启动 MioProxy Service 任务失败：{error}"))??;
    }
    let generation = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    let mut reconciler = crate::reconciliation::TunReconciler::new(enabled, generation);
    debug_assert_eq!(reconciler.generation(), generation);
    debug_assert_eq!(reconciler.desired_enabled(), enabled);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last_snapshot = None;
    while Instant::now() < deadline {
        let external = crate::tun::foreign_tun_conflict()?.is_some();
        let status_result = try_request_classified(
            app,
            ServiceCommand::Status,
            NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed),
        )
        .await;
        let (connectivity, actual, snapshot) = match status_result {
            Ok(Some(response)) => {
                let status: ServiceStatusData = data(response)?;
                let actual = tun_actual_state(&status.tun_status, external);
                let snapshot = snapshot_from_service_status(status, enabled);
                (ServiceConnectivity::Ready, actual, Some(snapshot))
            }
            Ok(None) => (
                ServiceConnectivity::NotInstalled,
                crate::reconciliation::TunActualState::Unknown,
                None,
            ),
            Err(error) => {
                let actual = if external {
                    crate::reconciliation::TunActualState::External
                } else {
                    crate::reconciliation::TunActualState::Unknown
                };
                (error.connectivity, actual, None)
            }
        };
        if let Some(snapshot) = snapshot {
            last_snapshot = Some(snapshot);
        }
        match reconciler.observe(generation, connectivity, actual, external) {
            crate::reconciliation::ReconcileDecision::Complete => {
                let mut snapshot = last_snapshot.unwrap_or_else(|| {
                    unavailable_tun_snapshot(enabled, "Service TUN 已达到目标状态")
                });
                snapshot.desired_enabled = enabled;
                snapshot.projection = if enabled {
                    crate::reconciliation::TunProjectionState::On
                } else {
                    crate::reconciliation::TunProjectionState::Off
                };
                return Ok(Some(snapshot));
            }
            crate::reconciliation::ReconcileDecision::AbortExternal => {
                return Ok(Some(external_tun_snapshot(
                    enabled,
                    "检测到外部 TUN，已停止 MioProxy TUN 恢复操作",
                )));
            }
            crate::reconciliation::ReconcileDecision::Fail(connectivity) => {
                return Err((format!("MioProxy Service TUN 操作失败（{connectivity:?}）")).into());
            }
            crate::reconciliation::ReconcileDecision::IssueMutation => {
                let command = ServiceCommand::TunSetEnabled {
                    enabled,
                    profile_id: profile_id.clone(),
                    system_proxy_enabled,
                };
                let result = try_request_classified(
                    app,
                    command,
                    NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed),
                )
                .await;
                match result {
                    Ok(Some(response)) => {
                        let value: ServiceTunData = data(response)?;
                        last_snapshot = Some(value.clone().into_snapshot());
                        let _ = reconciler.record_mutation(
                            generation,
                            crate::reconciliation::MutationOutcome::Applied,
                        );
                    }
                    Ok(None) => {
                        let _ = reconciler.record_mutation(
                            generation,
                            crate::reconciliation::MutationOutcome::NotSent,
                        );
                    }
                    Err(error)
                        if matches!(
                            error.connectivity,
                            ServiceConnectivity::ProtocolFailure
                                | ServiceConnectivity::AuthenticationFailure
                                | ServiceConnectivity::CommandFailure
                        ) =>
                    {
                        let _ = reconciler.record_mutation(
                            generation,
                            crate::reconciliation::MutationOutcome::DeterministicFailure,
                        );
                        return Err((error.to_string()).into());
                    }
                    Err(error) if error.request_written => {
                        let _ = reconciler.record_mutation(
                            generation,
                            crate::reconciliation::MutationOutcome::Ambiguous,
                        );
                        last_snapshot = Some(unavailable_tun_snapshot(
                            enabled,
                            "Service 已收到 TUN 请求但响应丢失，正在按权威状态恢复",
                        ));
                    }
                    Err(error)
                        if matches!(
                            error.connectivity,
                            ServiceConnectivity::ScmStarting
                                | ServiceConnectivity::PipeNotReady
                                | ServiceConnectivity::Transient
                                | ServiceConnectivity::ServiceStopped
                        ) =>
                    {
                        let _ = reconciler.record_mutation(
                            generation,
                            crate::reconciliation::MutationOutcome::NotSent,
                        );
                    }
                    Err(error) => {
                        let _ = reconciler.record_mutation(
                            generation,
                            crate::reconciliation::MutationOutcome::DeterministicFailure,
                        );
                        return Err((error.to_string()).into());
                    }
                }
            }
            crate::reconciliation::ReconcileDecision::Wait(projection) => {
                let mut snapshot = last_snapshot.clone().unwrap_or_else(|| {
                    unavailable_tun_snapshot(enabled, "等待 MioProxy Service IPC 恢复")
                });
                snapshot.desired_enabled = enabled;
                snapshot.projection = projection;
                last_snapshot = Some(snapshot);
            }
            crate::reconciliation::ReconcileDecision::Stale => {
                return Ok(Some(unavailable_tun_snapshot(
                    enabled,
                    "TUN 请求已被更新的用户意图取代",
                )));
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut snapshot = last_snapshot.unwrap_or_else(|| {
        unavailable_tun_snapshot(enabled, "MioProxy Service IPC 尚未在期限内恢复")
    });
    snapshot.desired_enabled = enabled;
    snapshot.projection = crate::reconciliation::TunProjectionState::Recovering;
    snapshot.message = Some(
        "MioProxy Service IPC 正在恢复；已保留用户期望 TUN 状态，未重复执行未确认的切换"
            .to_string(),
    );
    Ok(Some(snapshot))
}
pub(crate) async fn restore_for_lifecycle(app: &AppHandle) -> crate::error::AppResult<()> {
    let installed = match service_is_installed() {
        Ok(installed) => installed,
        Err(error) => {
            crate::diagnostics::record_event(
                app,
                "warn",
                "service",
                format!("退出时无法确认 Service 安装状态，保留现有网络状态：{error}"),
            );
            return Ok(());
        }
    };
    if !installed {
        return Ok(());
    }
    let status = match tokio::time::timeout(
        Duration::from_secs(1),
        try_request_classified(
            app,
            ServiceCommand::Status,
            NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed),
        ),
    )
    .await
    {
        Ok(Ok(Some(response))) => match data::<ServiceStatusData>(response) {
            Ok(status) => status,
            Err(error) => {
                crate::diagnostics::record_event(
                    app,
                    "warn",
                    "service",
                    format!("退出时 Service 状态无效，保留现有网络状态：{error}"),
                );
                return Ok(());
            }
        },
        Ok(Ok(None)) | Ok(Err(_)) | Err(_) => {
            crate::diagnostics::record_event(
                app,
                "warn",
                "service",
                "退出时 Service IPC 不可确认，未重复执行 TUN 清理",
            );
            return Ok(());
        }
    };
    if status.tun_status == "disabled" {
        return Ok(());
    }
    let external_tun = match crate::tun::foreign_tun_conflict() {
        Ok(external) => external.is_some(),
        Err(error) => {
            crate::diagnostics::record_event(
                app,
                "warn",
                "service",
                format!("退出时无法确认外部 TUN，未修改任何 TUN 状态：{error}"),
            );
            return Ok(());
        }
    };
    if external_tun {
        crate::diagnostics::record_event(
            app,
            "warn",
            "service",
            "退出时检测到外部 TUN，未修改任何 TUN 状态",
        );
        return Ok(());
    }
    let command = ServiceCommand::TunSetEnabled {
        enabled: false,
        profile_id: None,
        system_proxy_enabled: false,
    };
    match tokio::time::timeout(
        Duration::from_secs(2),
        try_request_classified(
            app,
            command,
            NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed),
        ),
    )
    .await
    {
        Ok(Ok(Some(_))) => Ok(()),
        Ok(Ok(None)) | Ok(Err(_)) | Err(_) => {
            crate::diagnostics::record_event(
                app,
                "warn",
                "service",
                "退出时 TUN 清理未确认，未重复执行或反转请求，保留现有网络状态",
            );
            Ok(())
        }
    }
}
