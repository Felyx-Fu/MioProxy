use super::*;

pub(crate) fn ensure_default_config(
    app: &AppHandle,
) -> crate::error::AppResult<std::path::PathBuf> {
    let (dir, config) = runtime_paths(app)?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    if crate::config::read_text_file_at(&config, "读取 Mihomo 配置")?.is_none() {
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
            controller = CONTROLLER,
            secret = secret(),
        );
        crate::config::write_atomic(&config, yaml.as_bytes())?;
    }

    Ok(config)
}

pub(crate) async fn validate_gui_config(
    app: &AppHandle,
    data_dir: &Path,
    config: &Path,
) -> crate::error::AppResult<()> {
    let data_dir = crate::config::mihomo_path_string(data_dir);
    let config = crate::config::mihomo_path_string(config);
    let output = app
        .shell()
        .sidecar("mihomo")
        .map_err(|error| format!("找不到 Mihomo sidecar：{error}"))?
        .args(["-t", "-d"])
        .arg(data_dir)
        .args(["-f"])
        .arg(config)
        .output()
        .await
        .map_err(|error| format!("执行 Mihomo 配置校验失败：{error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err((format!(
        "Mihomo 配置校验失败：{}",
        if stderr.is_empty() { stdout } else { stderr }
    ))
    .into())
}

pub(crate) async fn api_get(path: &str) -> crate::error::AppResult<Value> {
    api_get_with_timeout(path, Duration::from_secs(2)).await
}

pub(crate) async fn api_get_with_timeout(
    path: &str,
    timeout: Duration,
) -> crate::error::AppResult<Value> {
    api_get_with_timeout_at(&format!("http://{CONTROLLER}"), path, timeout, secret()).await
}

pub(crate) async fn api_get_with_timeout_at(
    base_url: &str,
    path: &str,
    timeout: Duration,
    bearer: &str,
) -> crate::error::AppResult<Value> {
    api_get_with_timeout_classified_at(base_url, path, timeout, bearer)
        .await
        .map_err(|error| crate::error::AppError::core(error.message))
}

pub(crate) async fn api_get_with_timeout_classified_at(
    base_url: &str,
    path: &str,
    timeout: Duration,
    bearer: &str,
) -> Result<Value, ControllerRequestFailure> {
    let url = format!("{base_url}{path}");
    let response = Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|error| ControllerRequestFailure {
            kind: ControllerFailureKind::Invalid,
            message: error.to_string(),
        })?
        .get(url)
        .bearer_auth(bearer)
        .send()
        .await
        .map_err(|error| ControllerRequestFailure {
            kind: if error.is_connect() || error.is_timeout() {
                ControllerFailureKind::Unavailable
            } else {
                ControllerFailureKind::Invalid
            },
            message: error.to_string(),
        })?;
    let status = response.status();
    let response = response
        .error_for_status()
        .map_err(|error| ControllerRequestFailure {
            kind: controller_failure_kind_for_status(status),
            message: error.to_string(),
        })?;
    response
        .json::<Value>()
        .await
        .map_err(|error| ControllerRequestFailure {
            kind: if error.is_timeout() || error.is_connect() {
                ControllerFailureKind::Unavailable
            } else {
                ControllerFailureKind::Invalid
            },
            message: error.to_string(),
        })
}

pub(crate) async fn api_write_with_secret(
    method: Method,
    path: &str,
    payload: Value,
    bearer: &str,
) -> crate::error::AppResult<Value> {
    let url = format!("http://{CONTROLLER}{path}");
    let client = Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| {
            format!(
                "Mihomo Controller 请求构建失败：{}",
                logs::redact_controller_response(&error.to_string())
            )
        })?;
    let request = client
        .request(method, url)
        .bearer_auth(bearer)
        .json(&payload)
        .build()
        .map_err(|error| {
            format!(
                "Mihomo Controller 请求构建失败：{}",
                logs::redact_controller_response(&error.to_string())
            )
        })?;
    let response = client.execute(request).await.map_err(|error| {
        format!(
            "Mihomo Controller 通信失败：{}",
            logs::redact_controller_response(&error.to_string())
        )
    })?;
    let status = response.status();
    let body = response.text().await.map_err(|error| {
        format!(
            "读取 Mihomo Controller 响应失败：{}",
            logs::redact_controller_response(&error.to_string())
        )
    })?;
    if !status.is_success() {
        let reason = status.canonical_reason().unwrap_or("Unknown Status");
        let safe_body = logs::redact_controller_response(&body);
        let detail = if safe_body.trim().is_empty() {
            "响应体为空"
        } else {
            safe_body.trim()
        };
        return Err((format!(
            "Mihomo Controller 拒绝请求（HTTP {} {}）：{detail}",
            status.as_u16(),
            reason
        ))
        .into());
    }
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&body).map_err(|error| {
        crate::error::AppError::from(format!(
            "解析 Mihomo Controller 响应失败：{}；响应：{}",
            logs::redact_controller_response(&error.to_string()),
            logs::redact_controller_response(&body)
        ))
    })
}

pub(crate) async fn api_put(path: &str, payload: Value) -> crate::error::AppResult<Value> {
    api_write_with_secret(Method::PUT, path, payload, secret()).await
}

pub(crate) async fn api_patch(path: &str, payload: Value) -> crate::error::AppResult<Value> {
    api_write_with_secret(Method::PATCH, path, payload, secret()).await
}

pub(crate) async fn api_delete(path: &str) -> crate::error::AppResult<Value> {
    let url = format!("http://{CONTROLLER}{path}");
    let response = Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?
        .delete(url)
        .bearer_auth(secret())
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    let body = response.text().await.map_err(|e| e.to_string())?;
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&body).map_err(|e| crate::error::AppError::from(e.to_string()))
}

pub(crate) fn effective_delay_url(url: Option<&str>) -> String {
    url.map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_DELAY_URL)
        .to_string()
}

pub(crate) fn effective_delay_timeout_ms(timeout_ms: Option<u64>) -> u64 {
    timeout_ms
        .unwrap_or(DELAY_TIMEOUT_MS)
        .clamp(DELAY_TIMEOUT_MIN_MS, DELAY_TIMEOUT_MAX_MS)
}

pub(crate) fn delay_request_path(request: &ProxyDelayRequest) -> crate::error::AppResult<String> {
    if request.group.trim().is_empty() {
        return Err(("延迟测试请求缺少代理组上下文".to_string()).into());
    }
    if request.proxy.trim().is_empty() {
        return Err(("延迟测试请求缺少代理节点".to_string()).into());
    }

    let proxy = encode_path_segment(&request.proxy);
    let provider_allowed = !matches!(
        request.kind,
        Some(ProxyEntryKind::Group) | Some(ProxyEntryKind::Builtin)
    );
    let endpoint = request
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|value| provider_allowed && !value.is_empty())
        .map(|provider| {
            format!(
                "/providers/proxies/{}/{}/healthcheck",
                encode_path_segment(provider),
                proxy,
            )
        })
        .unwrap_or_else(|| format!("/proxies/{proxy}/delay"));

    let test_url = effective_delay_url(request.test_url.as_deref());
    let timeout_ms = effective_delay_timeout_ms(request.timeout_ms);
    let mut path = format!(
        "{endpoint}?url={}&timeout={timeout_ms}",
        encode_path_segment(&test_url),
    );
    if let Some(expected_status) = request
        .expected_status
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        path.push_str("&expected=");
        path.push_str(&encode_path_segment(expected_status));
    }
    Ok(path)
}

pub(crate) fn encode_path_segment(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    encoded
}
