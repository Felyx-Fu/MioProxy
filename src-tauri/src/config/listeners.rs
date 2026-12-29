use super::*;

pub(crate) fn listener_owner(owning_pid: Option<u32>, managed_pid: Option<u32>) -> ListenerOwner {
    match owning_pid {
        Some(pid) if Some(pid) == managed_pid => ListenerOwner::MioProxyManaged,
        Some(_) => ListenerOwner::External,
        None => ListenerOwner::Unknown,
    }
}

#[cfg(windows)]
pub(crate) fn windows_tcp_listener_diagnostics(
    port: u16,
    managed_pid: Option<u32>,
) -> crate::error::AppResult<Vec<TcpListenerDiagnostic>> {
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;

    unsafe fn table_size(family: u32) -> crate::error::AppResult<u32> {
        let mut size = 0;
        let result = GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            family,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        );
        if result == ERROR_INSUFFICIENT_BUFFER {
            Ok(size)
        } else {
            Err((format!("读取 Windows TCP 监听表大小失败：{result}")).into())
        }
    }

    unsafe fn read_table(family: u32, size: u32) -> crate::error::AppResult<Vec<u8>> {
        let mut buffer = vec![0u8; size as usize];
        let mut actual_size = size;
        let result = GetExtendedTcpTable(
            buffer.as_mut_ptr().cast(),
            &mut actual_size,
            0,
            family,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        );
        if result == 0 {
            Ok(buffer)
        } else {
            Err((format!("读取 Windows TCP 监听表失败：{result}")).into())
        }
    }

    unsafe fn rows<T: Copy>(buffer: &[u8]) -> crate::error::AppResult<Vec<T>> {
        if buffer.len() < std::mem::size_of::<u32>() {
            return Err(("Windows TCP 监听表无效".to_string()).into());
        }
        let count = *(buffer.as_ptr().cast::<u32>()) as usize;
        let row_size = std::mem::size_of::<T>();
        let rows_size = count.checked_mul(row_size).ok_or_else(|| {
            crate::error::AppError::from("Windows TCP 监听表大小溢出".to_string())
        })?;
        let offset = std::mem::size_of::<u32>();
        if buffer.len() < offset + rows_size {
            return Err(("Windows TCP 监听表长度无效".to_string()).into());
        }
        Ok((0..count)
            .map(|index| {
                std::ptr::read_unaligned(buffer.as_ptr().add(offset + index * row_size).cast::<T>())
            })
            .collect())
    }

    let mut listeners = Vec::new();
    let v4 = unsafe { read_table(AF_INET, table_size(AF_INET)?)? };
    for row in unsafe { rows::<MIB_TCPROW_OWNER_PID>(&v4)? } {
        let local_port = u16::from_be((row.dwLocalPort & 0xffff) as u16);
        if local_port != port {
            continue;
        }
        let owning_pid = (row.dwOwningPid != 0).then_some(row.dwOwningPid);
        listeners.push(TcpListenerDiagnostic {
            address_family: "ipv4".to_string(),
            local_address: IpAddr::V4(Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes())).to_string(),
            local_port,
            state: "listen".to_string(),
            owning_pid,
            owner: listener_owner(owning_pid, managed_pid),
        });
    }
    let v6 = unsafe { read_table(AF_INET6, table_size(AF_INET6)?)? };
    for row in unsafe { rows::<MIB_TCP6ROW_OWNER_PID>(&v6)? } {
        let local_port = u16::from_be((row.dwLocalPort & 0xffff) as u16);
        if local_port != port {
            continue;
        }
        let owning_pid = (row.dwOwningPid != 0).then_some(row.dwOwningPid);
        let address = IpAddr::V6(Ipv6Addr::from(row.ucLocalAddr));
        let local_address = if row.dwLocalScopeId == 0 {
            address.to_string()
        } else {
            format!("{address}%{}", row.dwLocalScopeId)
        };
        listeners.push(TcpListenerDiagnostic {
            address_family: "ipv6".to_string(),
            local_address,
            local_port,
            state: "listen".to_string(),
            owning_pid,
            owner: listener_owner(owning_pid, managed_pid),
        });
    }
    Ok(listeners)
}

#[cfg(not(windows))]
pub(crate) fn windows_tcp_listener_diagnostics(
    _port: u16,
    _managed_pid: Option<u32>,
) -> crate::error::AppResult<Vec<TcpListenerDiagnostic>> {
    Ok(Vec::new())
}

#[cfg(windows)]
pub(crate) fn windows_tcp_listener_uses_port(port: u16) -> crate::error::AppResult<bool> {
    Ok(!windows_tcp_listener_diagnostics(port, None)?.is_empty())
}

pub(crate) fn port_is_available(port: u16) -> crate::error::AppResult<bool> {
    #[cfg(windows)]
    if windows_tcp_listener_uses_port(port)? {
        return Ok(false);
    }
    fn can_bind(address: &str, port: u16) -> bool {
        TcpListener::bind((address, port)).is_ok()
    }
    Ok(can_bind("127.0.0.1", port)
        && can_bind("0.0.0.0", port)
        && can_bind("::1", port)
        && can_bind("::", port))
}

pub(crate) fn scan_available_port<F>(
    preferred: u16,
    mut available: F,
) -> crate::error::AppResult<Option<u16>>
where
    F: FnMut(u16) -> crate::error::AppResult<bool>,
{
    for offset in 0..=100 {
        let candidate = preferred.saturating_add(offset);
        if candidate != 0 && available(candidate)? {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

pub(crate) fn select_available_port(preferred: u16) -> crate::error::AppResult<u16> {
    if let Some(port) = scan_available_port(preferred, port_is_available)? {
        return Ok(port);
    }
    TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(|error| {
            crate::error::AppError::from(format!("无法为 MioProxy 分配可用 mixed-port：{error}"))
        })
}

pub(crate) fn select_available_port_from(
    preferred: u16,
    minimum: Option<u16>,
) -> crate::error::AppResult<u16> {
    select_available_port(minimum.map_or(preferred, |port| preferred.max(port)))
}

pub(crate) fn controller_port(controller: &str) -> crate::error::AppResult<u16> {
    controller
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .ok_or_else(|| crate::error::AppError::from("MioProxy Controller 地址无效".to_string()))
}

/// Applies MioProxy-owned listener settings to a generated runtime config.
/// The source profile is never changed. This is called only before starting a
/// MioProxy-owned core, so an occupied listener is a real external conflict.
pub(crate) fn prepare_runtime_resources_at(
    config_path: &Path,
    controller: &str,
    secret: &str,
) -> crate::error::AppResult<u16> {
    prepare_runtime_resources_from_at(config_path, controller, secret, None)
}

pub(crate) fn prepare_runtime_resources_from_at(
    config_path: &Path,
    controller: &str,
    secret: &str,
    minimum_mixed_port: Option<u16>,
) -> crate::error::AppResult<u16> {
    let content = read_text_file_at(config_path, "读取 MioProxy 运行配置")?
        .ok_or_else(|| crate::error::AppError::from("MioProxy 运行配置不存在".to_string()))?;
    let mut value = serde_yaml::from_str::<Value>(&content)
        .map_err(|error| format!("MioProxy 运行配置无效：{error}"))?;
    let map = value.as_mapping_mut().ok_or_else(|| {
        crate::error::AppError::from("MioProxy 运行配置根节点必须是 YAML 对象".to_string())
    })?;

    let preferred = configured_port(map, "mixed-port").unwrap_or(7890);
    let mixed_port = select_available_port_from(preferred, minimum_mixed_port)?;
    let controller_port = controller_port(controller)?;
    if !port_is_available(controller_port)? {
        return Err((format!(
            "MioProxy Controller 端口 {controller_port} 已被占用；请先处理该资源冲突"
        ))
        .into());
    }
    for key in ["port", "socks-port", "redir-port", "tproxy-port"] {
        if let Some(port) = configured_port(map, key) {
            if port != mixed_port && !port_is_available(port)? {
                return Err((format!("MioProxy {key} 端口 {port} 已被占用")).into());
            }
        }
    }

    map.insert(value_key("mixed-port"), Value::Number(mixed_port.into()));
    map.insert(
        value_key("external-controller"),
        Value::String(controller.to_string()),
    );
    map.insert(value_key("secret"), Value::String(secret.to_string()));
    let yaml = serde_yaml::to_string(&value).map_err(|error| error.to_string())?;
    if yaml != content {
        write_atomic(config_path, yaml.as_bytes())?;
    }
    Ok(mixed_port)
}
