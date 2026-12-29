use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

use base64::{engine::general_purpose, Engine as _};
use percent_encoding::percent_decode_str;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};
use tauri::{AppHandle, Manager};
use tokio::sync::{Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard};

static PROFILE_REGISTRY_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

pub(crate) async fn lock_registry() -> AsyncMutexGuard<'static, ()> {
    PROFILE_REGISTRY_LOCK.lock().await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub url: String,
    pub file_path: Option<String>,
    pub updated_at: Option<u64>,
    #[serde(default)]
    pub node_count: Option<u32>,
}

fn data_dir(app: &AppHandle) -> crate::error::AppResult<PathBuf> {
    app.path()
        .app_data_dir()
        .map_err(|e| crate::error::AppError::from(e.to_string()))
}

fn profiles_path(app: &AppHandle) -> crate::error::AppResult<PathBuf> {
    Ok(data_dir(app)?.join("profiles.json"))
}

pub(crate) fn read_profiles(app: &AppHandle) -> crate::error::AppResult<Vec<Profile>> {
    let path = profiles_path(app)?;
    let Some(content) = crate::config::read_text_file_at(&path, "读取 Profile 数据")? else {
        return Ok(Vec::new());
    };
    serde_json::from_str(&content)
        .map_err(|e| crate::error::AppError::from(format!("Profile 数据损坏：{e}")))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> crate::error::AppResult<()> {
    crate::config::write_atomic(path, bytes)
}

fn write_profiles(app: &AppHandle, profiles: &[Profile]) -> crate::error::AppResult<()> {
    let content = serde_json::to_vec_pretty(profiles).map_err(|e| e.to_string())?;
    write_atomic(&profiles_path(app)?, &content)
}

fn validate_subscription_url(raw: &str) -> crate::error::AppResult<String> {
    let value = raw.trim();
    let url =
        Url::parse(value).map_err(|_| crate::error::AppError::from("订阅 URL 无效".to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(("订阅 URL 必须是 http 或 https 地址".to_string()).into());
    }
    Ok(value.to_string())
}

fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn generate_profile_id() -> crate::error::AppResult<String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| format!("生成 Profile ID 失败：{e}"))?;
    let suffix = crate::config::hex_encode(&random);
    Ok(format!("profile-{suffix}"))
}

fn count_nodes(body: &str) -> Option<u32> {
    let yaml = serde_yaml::from_str::<serde_yaml::Value>(body).ok()?;
    yaml.get("proxies")?
        .as_sequence()
        .map(|items| items.len() as u32)
}

fn staged_profile_path(data_dir: &Path, profile_id: &str) -> crate::error::AppResult<PathBuf> {
    if profile_id.is_empty()
        || !profile_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(("Profile ID 无效，拒绝生成文件路径".to_string()).into());
    }
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|e| format!("生成 Profile 文件名失败：{e}"))?;
    let suffix = crate::config::hex_encode(&random);
    Ok(data_dir
        .join("profiles")
        .join(format!("{profile_id}-{suffix}.yaml")))
}

fn remove_profile_file(data_dir: &Path, raw_path: &str) -> crate::error::AppResult<()> {
    let path = Path::new(raw_path);
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err((error.to_string()).into()),
    };
    #[cfg(windows)]
    if metadata.file_attributes() & 0x400 != 0 {
        return Err((format!("拒绝删除 Profile Reparse Point：{}", path.display())).into());
    }
    #[cfg(not(windows))]
    if metadata.file_type().is_symlink() {
        return Err((format!("拒绝删除 Profile 符号链接：{}", path.display())).into());
    }

    let profiles_root = fs::canonicalize(data_dir.join("profiles"))
        .map_err(|e| format!("解析 Profile 目录失败：{e}"))?;
    let canonical_path =
        fs::canonicalize(path).map_err(|e| format!("解析 Profile 文件失败：{e}"))?;
    if !canonical_path.starts_with(&profiles_root) {
        return Err(("Profile 文件必须位于应用数据目录的 profiles 文件夹内".to_string()).into());
    }
    fs::remove_file(path).map_err(|e| crate::error::AppError::from(e.to_string()))
}

fn same_profile_revision(current: &Profile, expected: &Profile) -> bool {
    current.id == expected.id
        && current.url == expected.url
        && current.file_path == expected.file_path
        && current.updated_at == expected.updated_at
}

fn commit_download_metadata(
    profiles: &mut [Profile],
    expected: &Profile,
    path: &Path,
    updated_at: u64,
    node_count: Option<u32>,
) -> crate::error::AppResult<(Profile, Option<String>)> {
    let current = profiles
        .iter_mut()
        .find(|profile| profile.id == expected.id)
        .ok_or_else(|| {
            crate::error::AppError::from("Profile 已在下载期间删除，已取消更新".to_string())
        })?;
    if !same_profile_revision(current, expected) {
        return Err(("Profile 已在下载期间被其他操作更新，请重试".to_string()).into());
    }
    let previous_path = current.file_path.replace(path.display().to_string());
    current.updated_at = Some(updated_at);
    current.node_count = node_count;
    Ok((current.clone(), previous_path))
}

fn value_key(value: &str) -> Value {
    Value::String(value.to_string())
}

fn set_string(map: &mut Mapping, key: &str, value: impl Into<String>) {
    map.insert(value_key(key), Value::String(value.into()));
}

fn set_bool(map: &mut Mapping, key: &str, value: bool) {
    map.insert(value_key(key), Value::Bool(value));
}

fn query_value(url: &Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find_map(|(candidate, value)| (candidate == key).then(|| value.into_owned()))
        .filter(|value| !value.trim().is_empty())
}

fn query_bool(url: &Url, key: &str) -> Option<bool> {
    query_value(url, key).and_then(|value| match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    })
}

fn set_alpn(map: &mut Mapping, url: &Url) {
    let Some(value) = query_value(url, "alpn") else {
        return;
    };
    let values = value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| Value::String(item.to_string()))
        .collect::<Vec<_>>();
    if !values.is_empty() {
        map.insert(value_key("alpn"), Value::Sequence(values));
    }
}

fn decode_userinfo(value: &str, kind: &str, index: usize) -> crate::error::AppResult<String> {
    percent_decode_str(value)
        .decode_utf8()
        .map(|decoded| decoded.into_owned())
        .map_err(|_| {
            crate::error::AppError::from(format!("第 {index} 个 {kind} 节点用户信息不是有效 UTF-8"))
        })
}

fn decode_base64_any(value: &str) -> Option<Vec<u8>> {
    let compact = value.trim().trim_end_matches('/');
    [
        general_purpose::STANDARD.decode(compact.as_bytes()),
        general_purpose::STANDARD_NO_PAD.decode(compact.as_bytes()),
        general_purpose::URL_SAFE.decode(compact.as_bytes()),
        general_purpose::URL_SAFE_NO_PAD.decode(compact.as_bytes()),
    ]
    .into_iter()
    .find_map(Result::ok)
}

fn decode_base64_text(value: &str) -> Option<String> {
    String::from_utf8(decode_base64_any(value)?).ok()
}

fn percent_decode_text(value: &str) -> Option<String> {
    percent_decode_str(value)
        .decode_utf8()
        .map(|decoded| decoded.into_owned())
        .ok()
}

fn unique_proxy_name(
    candidate: Option<String>,
    index: usize,
    used_names: &mut HashSet<String>,
) -> String {
    let candidate = candidate
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| format!("Node {index}"));
    if used_names.insert(candidate.clone()) {
        return candidate;
    }
    for suffix in 2.. {
        let unique = format!("{candidate} {suffix}");
        if used_names.insert(unique.clone()) {
            return unique;
        }
    }
    unreachable!("the suffix loop always returns a unique name")
}

fn proxy_name(
    url: &Url,
    index: usize,
    used_names: &mut HashSet<String>,
) -> crate::error::AppResult<String> {
    let candidate = url
        .fragment()
        .map(|fragment| {
            percent_decode_str(fragment)
                .decode_utf8()
                .map(|decoded| decoded.into_owned())
                .map_err(|_| {
                    crate::error::AppError::from(format!("第 {index} 个订阅节点名称不是有效 UTF-8"))
                })
        })
        .transpose()?;
    Ok(unique_proxy_name(candidate, index, used_names))
}

/// Shared ws/grpc transport options used by trojan/vmess URI parameters.
fn apply_transport(map: &mut Mapping, url: &Url) {
    let network = query_value(url, "type").unwrap_or_else(|| "tcp".to_string());
    let lower = network.to_ascii_lowercase();
    if lower != "tcp" {
        set_string(map, "network", &lower);
    }
    match lower.as_str() {
        "ws" => {
            let mut ws = Mapping::new();
            if let Some(path) = query_value(url, "path") {
                set_string(&mut ws, "path", path);
            }
            if let Some(host) = query_value(url, "host") {
                let mut headers = Mapping::new();
                set_string(&mut headers, "Host", host);
                ws.insert(value_key("headers"), Value::Mapping(headers));
            }
            if !ws.is_empty() {
                map.insert(value_key("ws-opts"), Value::Mapping(ws));
            }
        }
        "grpc" => {
            if let Some(service) =
                query_value(url, "serviceName").or_else(|| query_value(url, "path"))
            {
                let mut grpc = Mapping::new();
                set_string(&mut grpc, "grpc-service-name", service);
                map.insert(value_key("grpc-opts"), Value::Mapping(grpc));
            }
        }
        _ => {}
    }
}

fn skip_cert_verify(url: &Url) -> bool {
    query_bool(url, "allowInsecure").or_else(|| query_bool(url, "insecure")) == Some(true)
}

fn proxy_base(url: &Url, name: String, proxy_type: &str) -> crate::error::AppResult<Mapping> {
    let server = url
        .host_str()
        .ok_or_else(|| crate::error::AppError::from("订阅节点缺少服务器地址".to_string()))?;
    let port = url
        .port()
        .ok_or_else(|| crate::error::AppError::from("订阅节点缺少端口".to_string()))?;
    let mut map = Mapping::new();
    set_string(&mut map, "name", name);
    set_string(&mut map, "type", proxy_type);
    set_string(&mut map, "server", server);
    map.insert(value_key("port"), Value::Number(port.into()));
    Ok(map)
}

fn apply_ss_plugin(map: &mut Mapping, plugin: &str, index: usize) -> crate::error::AppResult<()> {
    let mut parts = plugin.split(';');
    let name = parts.next().unwrap_or_default().trim();
    let mut options: Vec<(String, Option<String>)> = Vec::new();
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once('=') {
            Some((key, value)) => options.push((key.trim().to_string(), Some(value.to_string()))),
            None => options.push((part.to_string(), None)),
        }
    }
    let option = |key: &str| {
        options
            .iter()
            .find(|(candidate, _)| candidate == key)
            .and_then(|(_, value)| value.clone())
    };
    let flag = |key: &str| options.iter().any(|(candidate, _)| candidate == key);
    match name {
        "obfs-local" | "simple-obfs" | "obfs" => {
            set_string(map, "plugin", "obfs");
            let mut opts = Mapping::new();
            set_string(
                &mut opts,
                "mode",
                option("obfs").unwrap_or_else(|| "http".to_string()),
            );
            if let Some(host) = option("obfs-host") {
                set_string(&mut opts, "host", host);
            }
            map.insert(value_key("plugin-opts"), Value::Mapping(opts));
            Ok(())
        }
        "v2ray-plugin" => {
            set_string(map, "plugin", "v2ray-plugin");
            let mut opts = Mapping::new();
            set_string(
                &mut opts,
                "mode",
                option("mode").unwrap_or_else(|| "websocket".to_string()),
            );
            if flag("tls") {
                set_bool(&mut opts, "tls", true);
            }
            if let Some(host) = option("host") {
                set_string(&mut opts, "host", host);
            }
            if let Some(path) = option("path") {
                set_string(&mut opts, "path", path);
            }
            if let Some(mux) = option("mux").and_then(|value| value.parse::<i64>().ok()) {
                opts.insert(value_key("mux"), Value::Number(mux.into()));
            }
            map.insert(value_key("plugin-opts"), Value::Mapping(opts));
            Ok(())
        }
        other => Err((format!("第 {index} 个 Shadowsocks 节点插件暂不支持：{other}")).into()),
    }
}

fn parse_shadowsocks(
    line: &str,
    index: usize,
    used_names: &mut HashSet<String>,
) -> crate::error::AppResult<Value> {
    let rest = &line[line.find("://").map(|pos| pos + 3).unwrap_or(0)..];
    let (body, fragment) = match rest.split_once('#') {
        Some((body, fragment)) => (body, Some(fragment.to_string())),
        None => (rest, None),
    };
    // Legacy form: ss://base64(method:password@host:port)#name (no '@' outside base64).
    let decoded_legacy = if body.contains('@') {
        None
    } else {
        decode_base64_text(body.trim_end_matches('/')).filter(|decoded| decoded.contains('@'))
    };
    let effective;
    let url = if let Some(decoded) = decoded_legacy {
        let (userinfo, hostport) = decoded
            .rsplit_once('@')
            .ok_or_else(|| format!("第 {index} 个 Shadowsocks 节点格式无效"))?;
        let (method, password) = userinfo
            .split_once(':')
            .ok_or_else(|| format!("第 {index} 个 Shadowsocks 节点缺少加密方式或密码"))?;
        effective = format!(
            "ss://{}:{}@{}",
            percent_encoding::utf8_percent_encode(method, percent_encoding::NON_ALPHANUMERIC),
            percent_encoding::utf8_percent_encode(password, percent_encoding::NON_ALPHANUMERIC),
            hostport
        );
        Url::parse(&effective).map_err(|_| format!("第 {index} 个 Shadowsocks 节点 URL 无效"))?
    } else {
        Url::parse(line).map_err(|_| format!("第 {index} 个 Shadowsocks 节点 URL 无效"))?
    };
    let name = unique_proxy_name(
        fragment.and_then(|value| percent_decode_text(&value)),
        index,
        used_names,
    );
    let mut map = proxy_base(&url, name, "ss").map_err(|error| {
        format!(
            "第 {index} 个 Shadowsocks 节点{}",
            error.trim_start_matches("订阅节点")
        )
    })?;
    let (method, password) = if let Some(password) = url.password() {
        (
            decode_userinfo(url.username(), "Shadowsocks", index)?,
            decode_userinfo(password, "Shadowsocks", index)?,
        )
    } else {
        // SIP002: userinfo is base64url(method:password).
        let raw = percent_decode_text(url.username()).unwrap_or_default();
        let decoded = decode_base64_text(&raw).unwrap_or(raw);
        decoded
            .split_once(':')
            .map(|(method, password)| (method.to_string(), password.to_string()))
            .ok_or_else(|| format!("第 {index} 个 Shadowsocks 节点缺少加密方式或密码"))?
    };
    if method.trim().is_empty() || password.is_empty() {
        return Err((format!("第 {index} 个 Shadowsocks 节点缺少加密方式或密码")).into());
    }
    set_string(&mut map, "cipher", method);
    set_string(&mut map, "password", password);
    set_bool(&mut map, "udp", true);
    if let Some(plugin) = query_value(&url, "plugin") {
        apply_ss_plugin(&mut map, &plugin, index)?;
    }
    Ok(Value::Mapping(map))
}

fn json_text(value: &serde_json::Value, key: &str) -> Option<String> {
    match value.get(key) {
        Some(serde_json::Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
        Some(serde_json::Value::Number(number)) => Some(number.to_string()),
        _ => None,
    }
}

fn parse_vmess(
    line: &str,
    index: usize,
    used_names: &mut HashSet<String>,
) -> crate::error::AppResult<Value> {
    let rest = &line[line.find("://").map(|pos| pos + 3).unwrap_or(0)..];
    let (body, fragment) = match rest.split_once('#') {
        Some((body, fragment)) => (body, Some(fragment.to_string())),
        None => (rest, None),
    };
    if body.contains('@') {
        // URI form: vmess://uuid@host:port?security=&type=&host=&path=&tls=&sni=#name
        let url = Url::parse(line).map_err(|_| format!("第 {index} 个 VMess 节点 URL 无效"))?;
        let name = proxy_name(&url, index, used_names)?;
        let mut map = proxy_base(&url, name, "vmess")?;
        let uuid = decode_userinfo(url.username(), "VMess", index)?;
        if uuid.is_empty() {
            return Err((format!("第 {index} 个 VMess 节点缺少 UUID")).into());
        }
        set_string(&mut map, "uuid", uuid);
        map.insert(value_key("alterId"), Value::Number(0.into()));
        set_string(
            &mut map,
            "cipher",
            query_value(&url, "security")
                .or_else(|| query_value(&url, "encryption"))
                .unwrap_or_else(|| "auto".to_string()),
        );
        set_bool(&mut map, "udp", true);
        if query_value(&url, "tls").is_some_and(|value| value != "none")
            || query_value(&url, "security").as_deref() == Some("tls")
        {
            set_bool(&mut map, "tls", true);
        }
        if let Some(value) = query_value(&url, "sni").or_else(|| query_value(&url, "host")) {
            set_string(&mut map, "servername", value);
        }
        if skip_cert_verify(&url) {
            set_bool(&mut map, "skip-cert-verify", true);
        }
        apply_transport(&mut map, &url);
        set_alpn(&mut map, &url);
        return Ok(Value::Mapping(map));
    }
    // Classic form: vmess://base64(JSON)
    let decoded = decode_base64_text(body.trim_end_matches('/'))
        .ok_or_else(|| format!("第 {index} 个 VMess 节点不是有效的 Base64 JSON"))?;
    let json: serde_json::Value = serde_json::from_str(&decoded)
        .map_err(|_| format!("第 {index} 个 VMess 节点不是有效的 Base64 JSON"))?;
    let server =
        json_text(&json, "add").ok_or_else(|| format!("第 {index} 个 VMess 节点缺少服务器地址"))?;
    let port = json_text(&json, "port")
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| format!("第 {index} 个 VMess 节点缺少有效端口"))?;
    let uuid =
        json_text(&json, "id").ok_or_else(|| format!("第 {index} 个 VMess 节点缺少 UUID"))?;
    let name = unique_proxy_name(
        fragment
            .and_then(|value| percent_decode_text(&value))
            .or_else(|| json_text(&json, "ps")),
        index,
        used_names,
    );
    let mut map = Mapping::new();
    set_string(&mut map, "name", name);
    set_string(&mut map, "type", "vmess");
    set_string(&mut map, "server", server);
    map.insert(value_key("port"), Value::Number(port.into()));
    set_string(&mut map, "uuid", uuid);
    let alter_id = json_text(&json, "aid")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    map.insert(value_key("alterId"), Value::Number(alter_id.into()));
    set_string(
        &mut map,
        "cipher",
        json_text(&json, "scy").unwrap_or_else(|| "auto".to_string()),
    );
    set_bool(&mut map, "udp", true);
    let network = json_text(&json, "net")
        .unwrap_or_else(|| "tcp".to_string())
        .to_ascii_lowercase();
    if network != "tcp" {
        set_string(&mut map, "network", &network);
    }
    let tls = json_text(&json, "tls").is_some_and(|value| value.eq_ignore_ascii_case("tls"));
    if tls {
        set_bool(&mut map, "tls", true);
    }
    if let Some(value) = json_text(&json, "sni").or_else(|| json_text(&json, "host")) {
        set_string(&mut map, "servername", value);
    }
    if let Some(value) = json_text(&json, "fp") {
        set_string(&mut map, "client-fingerprint", value);
    }
    if let Some(value) = json_text(&json, "alpn") {
        let values = value
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(|item| Value::String(item.to_string()))
            .collect::<Vec<_>>();
        if !values.is_empty() {
            map.insert(value_key("alpn"), Value::Sequence(values));
        }
    }
    let host = json_text(&json, "host");
    let path = json_text(&json, "path");
    match network.as_str() {
        "ws" => {
            let mut ws = Mapping::new();
            if let Some(path) = path {
                set_string(&mut ws, "path", path);
            }
            if let Some(host) = host {
                let mut headers = Mapping::new();
                set_string(&mut headers, "Host", host);
                ws.insert(value_key("headers"), Value::Mapping(headers));
            }
            if !ws.is_empty() {
                map.insert(value_key("ws-opts"), Value::Mapping(ws));
            }
        }
        "h2" => {
            let mut h2 = Mapping::new();
            if let Some(host) = host {
                h2.insert(
                    value_key("host"),
                    Value::Sequence(
                        host.split(',')
                            .map(str::trim)
                            .filter(|item| !item.is_empty())
                            .map(|item| Value::String(item.to_string()))
                            .collect(),
                    ),
                );
            }
            if let Some(path) = path {
                set_string(&mut h2, "path", path);
            }
            if !h2.is_empty() {
                map.insert(value_key("h2-opts"), Value::Mapping(h2));
            }
        }
        "grpc" => {
            if let Some(service) = path {
                let mut grpc = Mapping::new();
                set_string(&mut grpc, "grpc-service-name", service);
                map.insert(value_key("grpc-opts"), Value::Mapping(grpc));
            }
        }
        "http" => {
            let mut http = Mapping::new();
            if let Some(path) = path {
                http.insert(
                    value_key("path"),
                    Value::Sequence(vec![Value::String(path)]),
                );
            }
            if let Some(host) = host {
                let mut headers = Mapping::new();
                headers.insert(
                    value_key("Host"),
                    Value::Sequence(vec![Value::String(host)]),
                );
                http.insert(value_key("headers"), Value::Mapping(headers));
            }
            if !http.is_empty() {
                map.insert(value_key("http-opts"), Value::Mapping(http));
            }
        }
        "tcp" => {
            if json_text(&json, "type").as_deref() == Some("http") {
                let mut http = Mapping::new();
                if let Some(path) = path {
                    http.insert(
                        value_key("path"),
                        Value::Sequence(vec![Value::String(path)]),
                    );
                }
                if let Some(host) = host {
                    let mut headers = Mapping::new();
                    headers.insert(
                        value_key("Host"),
                        Value::Sequence(vec![Value::String(host)]),
                    );
                    http.insert(value_key("headers"), Value::Mapping(headers));
                }
                if !http.is_empty() {
                    map.insert(value_key("http-opts"), Value::Mapping(http));
                }
            }
        }
        other => return Err((format!("第 {index} 个 VMess 节点传输方式暂不支持：{other}")).into()),
    }
    Ok(Value::Mapping(map))
}

fn parse_proxy_uri(
    line: &str,
    index: usize,
    used_names: &mut HashSet<String>,
) -> crate::error::AppResult<Value> {
    let scheme_hint = line
        .split("://")
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match scheme_hint.as_str() {
        "ss" => return parse_shadowsocks(line, index, used_names),
        "vmess" => return parse_vmess(line, index, used_names),
        _ => {}
    }
    let url = Url::parse(line).map_err(|_| format!("第 {index} 个订阅节点 URL 无效"))?;
    let name = proxy_name(&url, index, used_names)?;
    // The url crate normalizes schemes to lowercase during parsing.
    let scheme = url.scheme();
    let map = match scheme {
        "vless" => {
            let mut map = proxy_base(&url, name, "vless")?;
            let uuid = decode_userinfo(url.username(), "VLESS", index)?;
            if uuid.is_empty() {
                return Err((format!("第 {index} 个 VLESS 节点缺少 UUID")).into());
            }
            set_string(&mut map, "uuid", uuid);
            set_bool(&mut map, "udp", true);
            let network = query_value(&url, "type").unwrap_or_else(|| "tcp".to_string());
            let is_ws = network.eq_ignore_ascii_case("ws");
            let is_grpc = network.eq_ignore_ascii_case("grpc");
            set_string(&mut map, "network", network);
            let security = query_value(&url, "security");
            if security.as_deref().is_some_and(|value| value != "none") {
                set_bool(&mut map, "tls", true);
            }
            if let Some(value) = query_value(&url, "sni") {
                set_string(&mut map, "servername", value);
            }
            if let Some(value) = query_value(&url, "fp") {
                set_string(&mut map, "client-fingerprint", value);
            }
            if let Some(value) = query_value(&url, "flow") {
                set_string(&mut map, "flow", value);
            }
            if let Some(value) = query_value(&url, "encryption") {
                set_string(
                    &mut map,
                    "encryption",
                    if value == "none" { "" } else { &value },
                );
            }
            if let Some(public_key) = query_value(&url, "pbk") {
                let mut reality = Mapping::new();
                set_string(&mut reality, "public-key", public_key);
                if let Some(short_id) = query_value(&url, "sid") {
                    set_string(&mut reality, "short-id", short_id);
                }
                map.insert(value_key("reality-opts"), Value::Mapping(reality));
            }
            if is_ws {
                let mut ws = Mapping::new();
                if let Some(path) = query_value(&url, "path") {
                    set_string(&mut ws, "path", path);
                }
                if let Some(host) = query_value(&url, "host") {
                    let mut headers = Mapping::new();
                    set_string(&mut headers, "Host", host);
                    ws.insert(value_key("headers"), Value::Mapping(headers));
                }
                if !ws.is_empty() {
                    map.insert(value_key("ws-opts"), Value::Mapping(ws));
                }
            }
            if is_grpc {
                if let Some(service_name) = query_value(&url, "serviceName") {
                    let mut grpc = Mapping::new();
                    set_string(&mut grpc, "grpc-service-name", service_name);
                    map.insert(value_key("grpc-opts"), Value::Mapping(grpc));
                }
            }
            if query_bool(&url, "allowInsecure").or_else(|| query_bool(&url, "insecure"))
                == Some(true)
            {
                set_bool(&mut map, "skip-cert-verify", true);
            }
            set_alpn(&mut map, &url);
            map
        }
        "hysteria2" | "hy2" => {
            let mut map = proxy_base(&url, name, "hysteria2")?;
            let password = match query_value(&url, "password") {
                Some(value) => value,
                None => decode_userinfo(url.username(), "Hysteria2", index)?,
            };
            if password.is_empty() {
                return Err((format!("第 {index} 个 Hysteria2 节点缺少密码")).into());
            }
            set_string(&mut map, "password", password);
            if let Some(value) = query_value(&url, "sni") {
                set_string(&mut map, "sni", value);
            }
            if query_bool(&url, "insecure") == Some(true) {
                set_bool(&mut map, "skip-cert-verify", true);
            }
            if let Some(value) = query_value(&url, "obfs") {
                set_string(&mut map, "obfs", value);
            }
            if let Some(value) = query_value(&url, "obfs-password") {
                set_string(&mut map, "obfs-password", value);
            }
            set_alpn(&mut map, &url);
            map
        }
        "tuic" => {
            let mut map = proxy_base(&url, name, "tuic")?;
            let uuid = match query_value(&url, "uuid") {
                Some(value) => value,
                None => decode_userinfo(url.username(), "TUIC", index)?,
            };
            let password = if let Some(value) = query_value(&url, "password") {
                Some(value)
            } else {
                url.password()
                    .map(|value| decode_userinfo(value, "TUIC", index))
                    .transpose()?
            };
            let token = query_value(&url, "token");
            let has_credentials =
                !uuid.is_empty() && password.as_deref().is_some_and(|value| !value.is_empty());
            if !has_credentials && token.is_none() {
                return Err((format!("第 {index} 个 TUIC 节点缺少 UUID 或密码")).into());
            }
            if has_credentials {
                set_string(&mut map, "uuid", uuid);
                set_string(&mut map, "password", password.unwrap_or_default());
            }
            if let Some(value) = query_value(&url, "sni") {
                set_string(&mut map, "sni", value);
            }
            if query_bool(&url, "insecure") == Some(true) {
                set_bool(&mut map, "skip-cert-verify", true);
            }
            if let Some(value) = query_value(&url, "congestion_control") {
                set_string(&mut map, "congestion-controller", value);
            }
            if let Some(value) = query_value(&url, "udp_relay_mode") {
                set_string(&mut map, "udp-relay-mode", value);
            }
            if let Some(value) = query_bool(&url, "reduce_rtt") {
                set_bool(&mut map, "reduce-rtt", value);
            }
            if let Some(value) = query_bool(&url, "disable_sni") {
                set_bool(&mut map, "disable-sni", value);
            }
            if let Some(value) = token {
                set_string(&mut map, "token", value);
            }
            set_alpn(&mut map, &url);
            map
        }
        "trojan" => {
            let mut map = proxy_base(&url, name, "trojan")?;
            let password = decode_userinfo(url.username(), "Trojan", index)?;
            if password.is_empty() {
                return Err((format!("第 {index} 个 Trojan 节点缺少密码")).into());
            }
            set_string(&mut map, "password", password);
            set_bool(&mut map, "udp", true);
            if let Some(value) = query_value(&url, "sni").or_else(|| query_value(&url, "peer")) {
                set_string(&mut map, "sni", value);
            }
            if skip_cert_verify(&url) {
                set_bool(&mut map, "skip-cert-verify", true);
            }
            if let Some(value) = query_value(&url, "fp") {
                set_string(&mut map, "client-fingerprint", value);
            }
            apply_transport(&mut map, &url);
            set_alpn(&mut map, &url);
            map
        }
        "anytls" => {
            let mut map = proxy_base(&url, name, "anytls")?;
            let password = decode_userinfo(url.username(), "AnyTLS", index)?;
            if password.is_empty() {
                return Err((format!("第 {index} 个 AnyTLS 节点缺少密码")).into());
            }
            set_string(&mut map, "password", password);
            set_bool(&mut map, "udp", true);
            if let Some(value) = query_value(&url, "sni").or_else(|| query_value(&url, "peer")) {
                set_string(&mut map, "sni", value);
            }
            if skip_cert_verify(&url) {
                set_bool(&mut map, "skip-cert-verify", true);
            }
            if let Some(value) = query_value(&url, "fp") {
                set_string(&mut map, "client-fingerprint", value);
            }
            set_alpn(&mut map, &url);
            map
        }
        "socks5" | "socks" => {
            let mut map = proxy_base(&url, name, "socks5")?;
            let username = decode_userinfo(url.username(), "SOCKS5", index)?;
            if !username.is_empty() {
                set_string(&mut map, "username", username);
            }
            if let Some(password) = url.password() {
                set_string(
                    &mut map,
                    "password",
                    decode_userinfo(password, "SOCKS5", index)?,
                );
            }
            set_bool(&mut map, "udp", true);
            map
        }
        "http" | "https" => {
            let mut map = proxy_base(&url, name, "http")?;
            let username = decode_userinfo(url.username(), "HTTP", index)?;
            if !username.is_empty() {
                set_string(&mut map, "username", username);
            }
            if let Some(password) = url.password() {
                set_string(
                    &mut map,
                    "password",
                    decode_userinfo(password, "HTTP", index)?,
                );
            }
            if scheme == "https" {
                set_bool(&mut map, "tls", true);
            }
            if let Some(value) = query_value(&url, "sni") {
                set_string(&mut map, "sni", value);
            }
            if skip_cert_verify(&url) {
                set_bool(&mut map, "skip-cert-verify", true);
            }
            map
        }
        "hysteria" => {
            let mut map = proxy_base(&url, name, "hysteria")?;
            if let Some(value) = query_value(&url, "auth") {
                set_string(&mut map, "auth-str", value);
            }
            if let Some(value) = query_value(&url, "peer").or_else(|| query_value(&url, "sni")) {
                set_string(&mut map, "sni", value);
            }
            if skip_cert_verify(&url) {
                set_bool(&mut map, "skip-cert-verify", true);
            }
            if let Some(value) = query_value(&url, "upmbps") {
                set_string(&mut map, "up", value);
            }
            if let Some(value) = query_value(&url, "downmbps") {
                set_string(&mut map, "down", value);
            }
            if let Some(value) = query_value(&url, "obfs") {
                set_string(&mut map, "obfs", value);
            }
            if let Some(value) = query_value(&url, "protocol") {
                set_string(&mut map, "protocol", value);
            }
            set_alpn(&mut map, &url);
            map
        }
        "wireguard" | "wg" => {
            let mut map = proxy_base(&url, name, "wireguard")?;
            let private_key = decode_userinfo(url.username(), "WireGuard", index)?;
            if private_key.is_empty() {
                return Err((format!("第 {index} 个 WireGuard 节点缺少私钥")).into());
            }
            set_string(&mut map, "private-key", private_key);
            let public_key = query_value(&url, "publickey")
                .or_else(|| query_value(&url, "public-key"))
                .ok_or_else(|| format!("第 {index} 个 WireGuard 节点缺少公钥"))?;
            set_string(&mut map, "public-key", public_key);
            if let Some(value) =
                query_value(&url, "presharedkey").or_else(|| query_value(&url, "pre-shared-key"))
            {
                set_string(&mut map, "pre-shared-key", value);
            }
            if let Some(address) = query_value(&url, "address") {
                for item in address.split(',').map(str::trim) {
                    let ip = item.split('/').next().unwrap_or_default();
                    if ip.contains(':') {
                        set_string(&mut map, "ipv6", ip);
                    } else if !ip.is_empty() {
                        set_string(&mut map, "ip", ip);
                    }
                }
            }
            if let Some(mtu) = query_value(&url, "mtu").and_then(|v| v.parse::<i64>().ok()) {
                map.insert(value_key("mtu"), Value::Number(mtu.into()));
            }
            if let Some(reserved) = query_value(&url, "reserved") {
                let values = reserved
                    .split(',')
                    .filter_map(|item| item.trim().parse::<i64>().ok())
                    .map(|item| Value::Number(item.into()))
                    .collect::<Vec<_>>();
                if !values.is_empty() {
                    map.insert(value_key("reserved"), Value::Sequence(values));
                }
            }
            set_bool(&mut map, "udp", true);
            map
        }
        "snell" => {
            let mut map = proxy_base(&url, name, "snell")?;
            let psk = decode_userinfo(url.username(), "Snell", index)?;
            if psk.is_empty() {
                return Err((format!("第 {index} 个 Snell 节点缺少 PSK")).into());
            }
            set_string(&mut map, "psk", psk);
            if let Some(version) = query_value(&url, "version").and_then(|v| v.parse::<i64>().ok())
            {
                map.insert(value_key("version"), Value::Number(version.into()));
            }
            if let Some(mode) = query_value(&url, "obfs") {
                let mut opts = Mapping::new();
                set_string(&mut opts, "mode", mode);
                if let Some(host) = query_value(&url, "obfs-host") {
                    set_string(&mut opts, "host", host);
                }
                map.insert(value_key("obfs-opts"), Value::Mapping(opts));
            }
            set_bool(&mut map, "udp", true);
            map
        }
        _ => return Err((format!("订阅节点协议暂不支持：{scheme}")).into()),
    };
    Ok(Value::Mapping(map))
}

fn uri_subscription_to_yaml(source: &str) -> crate::error::AppResult<String> {
    let mut proxies = Vec::new();
    let mut used_names = HashSet::new();
    used_names.insert("DIRECT".to_string());
    for (offset, line) in source.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        proxies.push(parse_proxy_uri(line, offset + 1, &mut used_names)?);
    }
    if proxies.is_empty() {
        return Err(("订阅中没有可用节点".to_string()).into());
    }

    let proxy_names = proxies
        .iter()
        .filter_map(|proxy| proxy.get("name").and_then(Value::as_str))
        .map(|name| Value::String(name.to_string()))
        .chain(std::iter::once(Value::String("DIRECT".to_string())))
        .collect::<Vec<_>>();
    let mut group = Mapping::new();
    set_string(&mut group, "name", "PROXY");
    set_string(&mut group, "type", "select");
    group.insert(value_key("proxies"), Value::Sequence(proxy_names));

    let mut dns = Mapping::new();
    set_bool(&mut dns, "enable", true);
    set_string(&mut dns, "enhanced-mode", "redir-host");
    dns.insert(
        value_key("nameserver"),
        Value::Sequence(vec![Value::String("system".to_string())]),
    );

    let mut root = Mapping::new();
    root.insert(value_key("mixed-port"), Value::Number(7890.into()));
    set_bool(&mut root, "allow-lan", false);
    set_string(&mut root, "mode", "rule");
    set_string(&mut root, "log-level", "info");
    root.insert(value_key("proxies"), Value::Sequence(proxies));
    root.insert(
        value_key("proxy-groups"),
        Value::Sequence(vec![Value::Mapping(group)]),
    );
    root.insert(
        value_key("rules"),
        Value::Sequence(vec![
            Value::String("GEOSITE,private,DIRECT".to_string()),
            Value::String("GEOIP,private,DIRECT,no-resolve".to_string()),
            Value::String("GEOSITE,CN,DIRECT".to_string()),
            Value::String("GEOIP,CN,DIRECT".to_string()),
            Value::String("MATCH,PROXY".to_string()),
        ]),
    );
    root.insert(value_key("dns"), Value::Mapping(dns));
    serde_yaml::to_string(&Value::Mapping(root))
        .map_err(|e| crate::error::AppError::from(format!("生成订阅 YAML 失败：{e}")))
}

fn decode_subscription_source(body: &str) -> crate::error::AppResult<String> {
    let trimmed = body.trim();
    if trimmed.lines().any(|line| line.contains("://")) {
        return Ok(trimmed.to_string());
    }

    let compact = trimmed
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>();
    let decoded = [
        general_purpose::STANDARD.decode(compact.as_bytes()),
        general_purpose::STANDARD_NO_PAD.decode(compact.as_bytes()),
        general_purpose::URL_SAFE.decode(compact.as_bytes()),
        general_purpose::URL_SAFE_NO_PAD.decode(compact.as_bytes()),
    ]
    .into_iter()
    .find_map(Result::ok)
    .ok_or_else(|| {
        crate::error::AppError::from(
            "订阅格式不是 Mihomo YAML 或可识别的 Base64 节点列表".to_string(),
        )
    })?;
    String::from_utf8(decoded)
        .map_err(|_| crate::error::AppError::from("订阅 Base64 内容不是 UTF-8 文本".to_string()))
}

fn normalize_subscription_body(body: &str) -> crate::error::AppResult<String> {
    if let Ok(value) = serde_yaml::from_str::<Value>(body) {
        if value.is_mapping() {
            return Ok(body.to_string());
        }
    }
    let decoded = decode_subscription_source(body)?;
    if let Ok(value) = serde_yaml::from_str::<Value>(&decoded) {
        if value.is_mapping() {
            return Ok(decoded);
        }
    }
    uri_subscription_to_yaml(&decoded)
}

#[tauri::command]
pub fn profile_list(app: AppHandle) -> crate::error::AppResult<Vec<Profile>> {
    read_profiles(&app).map_err(crate::error::AppError::subscription)
}

#[tauri::command]
pub async fn profile_add(
    app: AppHandle,
    name: String,
    url: String,
) -> crate::error::AppResult<Profile> {
    crate::ensure_mutations_allowed(&app)?;
    let url = validate_subscription_url(&url)?;
    let name = name.trim();
    if name.is_empty() {
        return Err(crate::error::AppError::subscription(
            "Profile 名称不能为空".to_string(),
        ));
    }

    let _registry = lock_registry().await;
    let mut profiles = read_profiles(&app)?;
    if profiles.iter().any(|profile| profile.url == url) {
        return Err(crate::error::AppError::subscription(
            "这个订阅 URL 已经添加".to_string(),
        ));
    }

    let profile = Profile {
        id: generate_profile_id()?,
        name: name.to_string(),
        url,
        file_path: None,
        updated_at: None,
        node_count: None,
    };
    profiles.push(profile.clone());
    write_profiles(&app, &profiles)?;
    crate::diagnostics::record_event(&app, "info", "profile", "Profile added");
    Ok(profile)
}

#[tauri::command]
pub async fn profile_download(app: AppHandle, id: String) -> crate::error::AppResult<Profile> {
    crate::ensure_mutations_allowed(&app)?;
    let profile = {
        let _registry = lock_registry().await;
        read_profiles(&app)?
            .into_iter()
            .find(|profile| profile.id == id)
            .ok_or_else(|| crate::error::AppError::from("找不到这个 Profile".to_string()))?
    };

    let client = Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(&profile.url)
        .header("User-Agent", "MioProxy/0.2")
        .send()
        .await
        .map_err(|e| format!("订阅下载失败：{e}"))?
        .error_for_status()
        .map_err(|e| format!("订阅响应失败：{e}"))?;
    let body = response
        .text()
        .await
        .map_err(|e| format!("读取订阅失败：{e}"))?;
    if body.trim().is_empty() {
        return Err(crate::error::AppError::subscription(
            "订阅响应为空".to_string(),
        ));
    }
    let body = normalize_subscription_body(&body)?;
    crate::config::validate_profile_yaml(&body)?;

    let _registry = lock_registry().await;
    let data_dir = data_dir(&app)?;
    let mut profiles = read_profiles(&app)?;
    let path = staged_profile_path(&data_dir, &profile.id)?;
    write_atomic(&path, body.as_bytes())?;

    let updated_at = timestamp();
    let (updated, previous_path) = match commit_download_metadata(
        &mut profiles,
        &profile,
        &path,
        updated_at,
        count_nodes(&body),
    ) {
        Ok(result) => result,
        Err(error) => {
            if let Err(cleanup_error) = remove_profile_file(&data_dir, &path.display().to_string())
            {
                crate::diagnostics::warn(
                    "profile",
                    format!("清理未提交 Profile 文件失败：{cleanup_error}"),
                );
            }
            return Err(crate::error::AppError::subscription(error));
        }
    };
    if let Err(error) = write_profiles(&app, &profiles) {
        if let Err(cleanup_error) = remove_profile_file(&data_dir, &path.display().to_string()) {
            crate::diagnostics::warn(
                "profile",
                format!("清理未提交 Profile 文件失败：{cleanup_error}"),
            );
        }
        return Err(crate::error::AppError::subscription(error));
    }
    if let Some(previous_path) = previous_path {
        if previous_path != path.display().to_string() {
            if let Err(error) = remove_profile_file(&data_dir, &previous_path) {
                crate::diagnostics::warn("profile", format!("清理旧 Profile 文件失败：{error}"));
            }
        }
    }
    crate::diagnostics::record_event(&app, "info", "profile", "Profile updated");
    Ok(updated)
}

#[tauri::command]
pub async fn profile_apply(app: AppHandle, id: String) -> Result<String, crate::error::AppError> {
    crate::ensure_mutations_allowed(&app)?;
    crate::config::apply_profile(app, id)
        .await
        .map_err(crate::error::AppError::subscription)
}

#[tauri::command]
pub async fn profile_remove(app: AppHandle, id: String) -> Result<(), crate::error::AppError> {
    crate::ensure_mutations_allowed(&app)?;
    let _registry = lock_registry().await;
    let data_dir = data_dir(&app)?;
    let mut profiles = read_profiles(&app)?;
    let index = profiles
        .iter()
        .position(|profile| profile.id == id)
        .ok_or_else(|| crate::error::AppError::from("找不到这个 Profile".to_string()))?;
    let previous_path = profiles[index].file_path.clone();
    profiles.remove(index);
    let active_was_removed =
        crate::config::active_profile_id_at(&data_dir)?.as_deref() == Some(&id);
    crate::config::clear_active_profile_if_matches_at(&data_dir, &id)?;
    if let Err(error) = write_profiles(&app, &profiles) {
        if active_was_removed {
            if let Err(rollback_error) = crate::config::set_active_profile_id_at(&data_dir, &id) {
                return Err(crate::error::AppError::subscription(format!(
                    "删除 Profile 失败：{error}；恢复活动来源指针失败：{rollback_error}"
                )));
            }
        }
        return Err(crate::error::AppError::subscription(error));
    }
    if let Some(path) = previous_path {
        if let Err(error) = remove_profile_file(&data_dir, &path) {
            crate::diagnostics::warn("profile", format!("清理已删除 Profile 文件失败：{error}"));
        }
    }
    crate::diagnostics::record_event(&app, "info", "profile", "Profile removed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        commit_download_metadata, count_nodes, generate_profile_id, normalize_subscription_body,
        remove_profile_file, staged_profile_path, validate_subscription_url, Profile,
    };
    use base64::{engine::general_purpose, Engine as _};
    use serde_yaml::Value;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn normalizes_base64_proxy_subscription() {
        let source = concat!(
            "vless://11111111-1111-1111-1111-111111111111@example.com:443?type=grpc&security=reality&pbk=public-key&sid=short-id&sni=example.com&serviceName=update&fp=chrome&alpn=h2&allowInsecure=1#Alpha\n",
            "hysteria2://password@example.org:443?insecure=1&sni=example.org&obfs=salamander&obfs-password=obfs-pass#Beta\n",
            "tuic://22222222-2222-2222-2222-222222222222:password@example.net:443?insecure=1&sni=example.net&congestion_control=bbr&udp_relay_mode=quic#Gamma\n",
        );
        let encoded = general_purpose::STANDARD.encode(source);
        let yaml = normalize_subscription_body(&encoded).unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        let proxies = value["proxies"].as_sequence().unwrap();
        assert_eq!(proxies.len(), 3);
        assert_eq!(proxies[0]["type"].as_str(), Some("vless"));
        assert_eq!(proxies[0]["network"].as_str(), Some("grpc"));
        assert_eq!(
            proxies[0]["reality-opts"]["public-key"].as_str(),
            Some("public-key")
        );
        assert_eq!(proxies[0]["alpn"][0].as_str(), Some("h2"));
        assert_eq!(proxies[0]["skip-cert-verify"].as_bool(), Some(true));
        assert_eq!(proxies[1]["type"].as_str(), Some("hysteria2"));
        assert_eq!(proxies[1]["skip-cert-verify"].as_bool(), Some(true));
        assert_eq!(proxies[2]["type"].as_str(), Some("tuic"));
        assert_eq!(proxies[2]["congestion-controller"].as_str(), Some("bbr"));
        assert_eq!(
            value["proxy-groups"][0]["proxies"][3].as_str(),
            Some("DIRECT")
        );
        assert_eq!(value["dns"]["nameserver"][0].as_str(), Some("system"));
        assert_eq!(value["dns"]["nameserver"].as_sequence().unwrap().len(), 1);
        assert_eq!(value["rules"][0].as_str(), Some("GEOSITE,private,DIRECT"));
        assert_eq!(
            value["rules"][1].as_str(),
            Some("GEOIP,private,DIRECT,no-resolve")
        );
        assert_eq!(value["rules"][2].as_str(), Some("GEOSITE,CN,DIRECT"));
        assert_eq!(value["rules"][3].as_str(), Some("GEOIP,CN,DIRECT"));
        assert_eq!(value["rules"][4].as_str(), Some("MATCH,PROXY"));
    }

    #[test]
    fn keeps_mihomo_yaml_profiles_unchanged() {
        let source = "mixed-port: 7890\nproxies: []\n";
        assert_eq!(normalize_subscription_body(source).unwrap(), source);
    }

    #[test]
    fn imports_ws_options_and_decodes_userinfo() {
        let source = concat!(
            "vless://11111111-1111-1111-1111-111111111111@example.com:443?type=ws&path=%2Fedge&host=cdn.example.com#WS\n",
            "hysteria2://p%40ss@example.org:443#Hy2\n",
            "tuic://22222222-2222-2222-2222-222222222222:pass%40word@example.net:443#TUIC\n",
        );
        let yaml = normalize_subscription_body(source).unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        let proxies = value["proxies"].as_sequence().unwrap();
        assert_eq!(proxies[0]["ws-opts"]["path"].as_str(), Some("/edge"));
        assert_eq!(
            proxies[0]["ws-opts"]["headers"]["Host"].as_str(),
            Some("cdn.example.com")
        );
        assert_eq!(proxies[1]["password"].as_str(), Some("p@ss"));
        assert_eq!(proxies[2]["password"].as_str(), Some("pass@word"));
    }

    #[test]
    fn accepts_tuic_token_authentication() {
        let yaml = normalize_subscription_body(
            "tuic://example.net:443?token=token-value&sni=example.net#Token",
        )
        .unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        assert_eq!(value["proxies"][0]["token"].as_str(), Some("token-value"));
        assert!(value["proxies"][0].get("uuid").is_none());
        assert!(value["proxies"][0].get("password").is_none());
    }

    #[test]
    fn reserves_direct_for_the_builtin_outbound() {
        let yaml = normalize_subscription_body(
            "vless://11111111-1111-1111-1111-111111111111@example.com:443#DIRECT",
        )
        .unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        assert_eq!(value["proxies"][0]["name"].as_str(), Some("DIRECT 2"));
        assert_eq!(
            value["proxy-groups"][0]["proxies"][0].as_str(),
            Some("DIRECT 2")
        );
        assert_eq!(
            value["proxy-groups"][0]["proxies"][1].as_str(),
            Some("DIRECT")
        );
    }

    #[test]
    fn accepts_unpadded_standard_base64() {
        let source = "vless://11111111-1111-1111-1111-111111111111@example.com:443#A~";
        let encoded = general_purpose::STANDARD_NO_PAD.encode(source);
        let yaml = normalize_subscription_body(&encoded).unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        assert_eq!(value["proxies"][0]["name"].as_str(), Some("A~"));
    }

    #[test]
    fn decodes_percent_encoded_proxy_names() {
        let source = "vless://11111111-1111-1111-1111-111111111111@example.com:443#Hong%20Kong";
        let yaml = normalize_subscription_body(source).unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        assert_eq!(value["proxies"][0]["name"].as_str(), Some("Hong Kong"));
    }

    #[test]
    fn generates_unique_profile_ids_for_rapid_additions() {
        let first = generate_profile_id().unwrap();
        let second = generate_profile_id().unwrap();

        assert_ne!(first, second);
        assert!(first.starts_with("profile-"));
        assert_eq!(first.len(), "profile-".len() + 32);
    }

    #[test]
    fn download_commit_rejects_removed_or_stale_profile_revisions() {
        let expected = Profile {
            id: "profile-1".to_string(),
            name: "Primary".to_string(),
            url: "https://example.invalid/profile".to_string(),
            file_path: Some("old.yaml".to_string()),
            updated_at: Some(1),
            node_count: Some(1),
        };
        let mut removed = Vec::new();
        assert!(commit_download_metadata(
            &mut removed,
            &expected,
            std::path::Path::new("next.yaml"),
            2,
            Some(2),
        )
        .is_err());

        let mut stale = vec![Profile {
            file_path: Some("newer.yaml".to_string()),
            updated_at: Some(2),
            ..expected.clone()
        }];
        assert!(commit_download_metadata(
            &mut stale,
            &expected,
            std::path::Path::new("late.yaml"),
            3,
            Some(3),
        )
        .is_err());
        assert_eq!(stale[0].file_path.as_deref(), Some("newer.yaml"));
    }

    #[test]
    fn download_commit_updates_only_the_expected_registry_entry() {
        let expected = Profile {
            id: "profile-1".to_string(),
            name: "Primary".to_string(),
            url: "https://example.invalid/profile".to_string(),
            file_path: Some("old.yaml".to_string()),
            updated_at: Some(1),
            node_count: Some(1),
        };
        let other = Profile {
            id: "profile-2".to_string(),
            name: "Other".to_string(),
            url: "https://example.invalid/other".to_string(),
            file_path: None,
            updated_at: None,
            node_count: None,
        };
        let mut profiles = vec![expected.clone(), other.clone()];
        let (updated, previous_path) = commit_download_metadata(
            &mut profiles,
            &expected,
            std::path::Path::new("next.yaml"),
            2,
            Some(4),
        )
        .unwrap();

        assert_eq!(previous_path.as_deref(), Some("old.yaml"));
        assert_eq!(updated.file_path.as_deref(), Some("next.yaml"));
        assert_eq!(updated.node_count, Some(4));
        assert_eq!(profiles[1].id, other.id);
        assert_eq!(profiles[1].file_path, other.file_path);
    }

    #[test]
    fn profile_paths_are_scoped_to_the_profiles_directory() {
        let root = std::env::temp_dir().join(format!(
            "mioproxy-profile-path-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let profiles_dir = root.join("profiles");
        fs::create_dir_all(&profiles_dir).unwrap();
        let inside = profiles_dir.join("profile.yaml");
        let outside = root.join("outside.yaml");
        fs::write(&inside, "proxies: []\n").unwrap();
        fs::write(&outside, "do not remove\n").unwrap();
        assert!(remove_profile_file(&root, inside.to_str().unwrap()).is_ok());
        assert!(!inside.exists());
        assert!(remove_profile_file(&root, outside.to_str().unwrap()).is_err());
        assert!(outside.exists());
        assert!(staged_profile_path(&root, "../outside").is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn subscription_url_must_be_http_with_a_host() {
        assert_eq!(
            validate_subscription_url("  https://example.com/sub?token=1  ").unwrap(),
            "https://example.com/sub?token=1"
        );
        assert!(validate_subscription_url("http://127.0.0.1:8080/sub").is_ok());
        for invalid in [
            "",
            "not a url",
            "ftp://example.com/sub",
            "file:///etc/passwd",
            "example.com/sub",
        ] {
            assert!(
                validate_subscription_url(invalid).is_err(),
                "expected {invalid:?} to be rejected"
            );
        }
    }

    #[test]
    fn count_nodes_reads_only_a_proxies_sequence() {
        assert_eq!(
            count_nodes("proxies:\n  - {name: A}\n  - {name: B}\n"),
            Some(2)
        );
        assert_eq!(count_nodes("proxies: []\n"), Some(0));
        assert_eq!(count_nodes("mixed-port: 7890\n"), None);
        assert_eq!(count_nodes("proxies: not-a-list\n"), None);
        assert_eq!(count_nodes("proxies: [unclosed\n"), None);
        assert_eq!(count_nodes(""), None);
    }

    #[test]
    fn duplicate_and_missing_proxy_names_are_made_unique() {
        let source = concat!(
            "# comment lines and blanks are skipped\n",
            "\n",
            "vless://11111111-1111-1111-1111-111111111111@example.com:443#Same\n",
            "vless://11111111-1111-1111-1111-111111111111@example.com:443#Same\n",
            "vless://11111111-1111-1111-1111-111111111111@example.com:443#Same\n",
            "hysteria2://password@example.org:443\n",
        );
        let yaml = normalize_subscription_body(source).unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        let names: Vec<_> = value["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|proxy| proxy["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Same", "Same 2", "Same 3", "Node 6"]);
    }

    #[test]
    fn proxy_uri_errors_name_the_problem() {
        for (source, expected) in [
            ("unknown://abc@example.com:8388#X", "协议暂不支持"),
            ("vless://@example.com:443#NoUuid", "缺少 UUID"),
            ("hysteria2://@example.org:443#NoPassword", "缺少密码"),
            ("tuic://example.net:443#NoCreds", "缺少 UUID 或密码"),
            (
                "vless://11111111-1111-1111-1111-111111111111@example.com#NoPort",
                "缺少端口",
            ),
            (
                &general_purpose::STANDARD.encode("# only a comment\n"),
                "没有可用节点",
            ),
        ] {
            let error = normalize_subscription_body(source).unwrap_err();
            assert!(
                error.contains(expected),
                "{source:?} error {error:?} should mention {expected:?}"
            );
        }
    }

    #[test]
    fn insecure_query_accepts_common_boolean_spellings_only() {
        for (query, expected) in [
            ("insecure=1", Some(true)),
            ("insecure=TRUE", Some(true)),
            ("insecure=yes", Some(true)),
            ("insecure=on", Some(true)),
            ("insecure=0", None),
            ("insecure=false", None),
            ("insecure=maybe", None),
            ("", None),
        ] {
            let source = format!("hysteria2://password@example.org:443?{query}#Hy2");
            let yaml = normalize_subscription_body(&source).unwrap();
            let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
            assert_eq!(
                value["proxies"][0]["skip-cert-verify"].as_bool(),
                expected,
                "query {query:?}"
            );
        }
    }

    #[test]
    fn uppercase_scheme_and_url_safe_base64_are_accepted() {
        let yaml = normalize_subscription_body(
            "VLESS://11111111-1111-1111-1111-111111111111@example.com:443#Upper",
        )
        .unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        assert_eq!(value["proxies"][0]["type"].as_str(), Some("vless"));

        let source = "vless://11111111-1111-1111-1111-111111111111@example.com:443#~?>";
        let encoded = general_purpose::URL_SAFE_NO_PAD.encode(source);
        let yaml = normalize_subscription_body(&encoded).unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        assert_eq!(value["proxies"][0]["name"].as_str(), Some("~?>"));
    }

    #[test]
    fn parses_shadowsocks_sip002_legacy_and_plugins() {
        let sip002_userinfo = general_purpose::URL_SAFE_NO_PAD.encode("aes-256-gcm:p@ss:word");
        let legacy =
            general_purpose::STANDARD.encode("chacha20-ietf-poly1305:secret@example.org:8388");
        let source = format!(
            "ss://{sip002_userinfo}@example.com:8388#SIP002\n\
             ss://{legacy}#Legacy\n\
             ss://2022-blake3-aes-128-gcm:plainpass@example.net:8388/?plugin=obfs-local%3Bobfs%3Dhttp%3Bobfs-host%3Dcdn.example.net#Obfs\n\
             ss://aes-128-gcm:pw@example.net:8388/?plugin=v2ray-plugin%3Bmode%3Dwebsocket%3Bhost%3Dcdn.example.net%3Bpath%3D%2Fws%3Btls#V2Ray\n"
        );
        let yaml = normalize_subscription_body(&source).unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        let proxies = value["proxies"].as_sequence().unwrap();
        assert_eq!(proxies.len(), 4);
        assert_eq!(proxies[0]["type"].as_str(), Some("ss"));
        assert_eq!(proxies[0]["cipher"].as_str(), Some("aes-256-gcm"));
        assert_eq!(proxies[0]["password"].as_str(), Some("p@ss:word"));
        assert_eq!(
            proxies[1]["cipher"].as_str(),
            Some("chacha20-ietf-poly1305")
        );
        assert_eq!(proxies[1]["server"].as_str(), Some("example.org"));
        assert_eq!(proxies[1]["port"].as_u64(), Some(8388));
        assert_eq!(proxies[2]["plugin"].as_str(), Some("obfs"));
        assert_eq!(proxies[2]["plugin-opts"]["mode"].as_str(), Some("http"));
        assert_eq!(
            proxies[2]["plugin-opts"]["host"].as_str(),
            Some("cdn.example.net")
        );
        assert_eq!(proxies[3]["plugin"].as_str(), Some("v2ray-plugin"));
        assert_eq!(proxies[3]["plugin-opts"]["tls"].as_bool(), Some(true));
        assert_eq!(proxies[3]["plugin-opts"]["path"].as_str(), Some("/ws"));

        let error =
            normalize_subscription_body("ss://aes-128-gcm:pw@example.net:8388/?plugin=kcptun#Bad")
                .unwrap_err();
        assert!(error.contains("插件暂不支持"), "unexpected: {error}");
        let error = normalize_subscription_body("ss://not-base64!!!#Bad").unwrap_err();
        assert!(error.contains("Shadowsocks"), "unexpected: {error}");
    }

    #[test]
    fn parses_trojan_with_transport_options() {
        let source = concat!(
            "trojan://p%40ss@example.com:443?sni=cdn.example.com&allowInsecure=1&type=ws&host=cdn.example.com&path=%2Fws&alpn=h2,http%2F1.1#TrojanWS\n",
            "trojan://pass@example.org:443?peer=example.org&type=grpc&serviceName=gun#TrojanGrpc\n",
        );
        let yaml = normalize_subscription_body(source).unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        let proxies = value["proxies"].as_sequence().unwrap();
        assert_eq!(proxies[0]["type"].as_str(), Some("trojan"));
        assert_eq!(proxies[0]["password"].as_str(), Some("p@ss"));
        assert_eq!(proxies[0]["sni"].as_str(), Some("cdn.example.com"));
        assert_eq!(proxies[0]["skip-cert-verify"].as_bool(), Some(true));
        assert_eq!(proxies[0]["network"].as_str(), Some("ws"));
        assert_eq!(proxies[0]["ws-opts"]["path"].as_str(), Some("/ws"));
        assert_eq!(proxies[0]["alpn"][1].as_str(), Some("http/1.1"));
        assert_eq!(proxies[1]["sni"].as_str(), Some("example.org"));
        assert_eq!(
            proxies[1]["grpc-opts"]["grpc-service-name"].as_str(),
            Some("gun")
        );
        assert!(normalize_subscription_body("trojan://@example.com:443#NoPass").is_err());
    }

    #[test]
    fn parses_vmess_json_and_uri_forms() {
        let json = r#"{"v":"2","ps":"VMess WS","add":"example.com","port":"443","id":"11111111-1111-1111-1111-111111111111","aid":"0","scy":"aes-128-gcm","net":"ws","type":"none","host":"cdn.example.com","path":"/ws","tls":"tls","sni":"sni.example.com","alpn":"h2"}"#;
        let encoded = general_purpose::STANDARD.encode(json);
        let h2 = general_purpose::STANDARD.encode(
            r#"{"ps":"VMess H2","add":"example.org","port":8443,"id":"22222222-2222-2222-2222-222222222222","aid":0,"net":"h2","host":"a.example.org,b.example.org","path":"/h2","tls":"tls"}"#,
        );
        let source = format!(
            "vmess://{encoded}\nvmess://{h2}\nvmess://33333333-3333-3333-3333-333333333333@example.net:443?security=aes-128-gcm&type=grpc&path=gun&tls=tls&sni=example.net#VMessURI\n"
        );
        let yaml = normalize_subscription_body(&source).unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        let proxies = value["proxies"].as_sequence().unwrap();
        assert_eq!(proxies.len(), 3);
        assert_eq!(proxies[0]["name"].as_str(), Some("VMess WS"));
        assert_eq!(proxies[0]["type"].as_str(), Some("vmess"));
        assert_eq!(proxies[0]["cipher"].as_str(), Some("aes-128-gcm"));
        assert_eq!(proxies[0]["tls"].as_bool(), Some(true));
        assert_eq!(proxies[0]["servername"].as_str(), Some("sni.example.com"));
        assert_eq!(
            proxies[0]["ws-opts"]["headers"]["Host"].as_str(),
            Some("cdn.example.com")
        );
        assert_eq!(proxies[1]["network"].as_str(), Some("h2"));
        assert_eq!(
            proxies[1]["h2-opts"]["host"][1].as_str(),
            Some("b.example.org")
        );
        assert_eq!(proxies[2]["network"].as_str(), Some("grpc"));
        assert_eq!(
            proxies[2]["grpc-opts"]["grpc-service-name"].as_str(),
            Some("gun")
        );
        assert!(normalize_subscription_body("vmess://not-json-base64!!!").is_err());
    }

    #[test]
    fn parses_anytls_socks_http_hysteria_wireguard_snell() {
        let source = concat!(
            "anytls://pass@example.com:443?sni=example.com&insecure=1#AnyTLS\n",
            "socks5://user:pass@example.org:1080#Socks\n",
            "https://user:pass@example.net:8443?sni=example.net#HttpsProxy\n",
            "hysteria://example.com:443?auth=secret&peer=example.com&insecure=1&upmbps=50&downmbps=100&alpn=h3#Hy1\n",
            "wireguard://privatekey%3D@example.org:51820?publickey=publickey%3D&presharedkey=psk%3D&address=10.0.0.2%2F32%2Cfd00%3A%3A2%2F128&mtu=1280&reserved=1%2C2%2C3#WG\n",
            "snell://psk-value@example.net:443?version=4&obfs=http&obfs-host=cdn.example.net#Snell\n",
        );
        let yaml = normalize_subscription_body(source).unwrap();
        let value = serde_yaml::from_str::<Value>(&yaml).unwrap();
        let proxies = value["proxies"].as_sequence().unwrap();
        let types: Vec<_> = proxies
            .iter()
            .map(|proxy| proxy["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            types,
            ["anytls", "socks5", "http", "hysteria", "wireguard", "snell"]
        );
        assert_eq!(proxies[2]["tls"].as_bool(), Some(true));
        assert_eq!(proxies[3]["auth-str"].as_str(), Some("secret"));
        assert_eq!(proxies[3]["up"].as_str(), Some("50"));
        assert_eq!(proxies[4]["private-key"].as_str(), Some("privatekey="));
        assert_eq!(proxies[4]["ip"].as_str(), Some("10.0.0.2"));
        assert_eq!(proxies[4]["ipv6"].as_str(), Some("fd00::2"));
        assert_eq!(proxies[4]["reserved"][2].as_i64(), Some(3));
        assert_eq!(proxies[5]["version"].as_i64(), Some(4));
        assert!(
            normalize_subscription_body("wireguard://private@example.org:51820#NoPublic").is_err()
        );
    }

    #[test]
    fn base64_wrapped_yaml_is_unwrapped_and_garbage_is_rejected() {
        let source = "mixed-port: 7890\nproxies: []\n";
        let encoded = general_purpose::STANDARD.encode(source);
        assert_eq!(normalize_subscription_body(&encoded).unwrap(), source);

        let error = normalize_subscription_body("!!!not-base64!!!").unwrap_err();
        assert!(error.contains("Base64"), "unexpected error: {error}");
    }
}
