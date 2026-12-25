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

fn data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_data_dir().map_err(|e| e.to_string())
}

fn profiles_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(data_dir(app)?.join("profiles.json"))
}

pub(crate) fn read_profiles(app: &AppHandle) -> Result<Vec<Profile>, String> {
    let path = profiles_path(app)?;
    let Some(content) = crate::config::read_text_file_at(&path, "读取 Profile 数据")? else {
        return Ok(Vec::new());
    };
    serde_json::from_str(&content).map_err(|e| format!("Profile 数据损坏：{e}"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    crate::config::write_atomic(path, bytes)
}

fn write_profiles(app: &AppHandle, profiles: &[Profile]) -> Result<(), String> {
    let content = serde_json::to_vec_pretty(profiles).map_err(|e| e.to_string())?;
    write_atomic(&profiles_path(app)?, &content)
}

fn validate_subscription_url(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    let url = Url::parse(value).map_err(|_| "订阅 URL 无效".to_string())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("订阅 URL 必须是 http 或 https 地址".to_string());
    }
    Ok(value.to_string())
}

fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn generate_profile_id() -> Result<String, String> {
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

fn staged_profile_path(data_dir: &Path, profile_id: &str) -> Result<PathBuf, String> {
    if profile_id.is_empty()
        || !profile_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err("Profile ID 无效，拒绝生成文件路径".to_string());
    }
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|e| format!("生成 Profile 文件名失败：{e}"))?;
    let suffix = crate::config::hex_encode(&random);
    Ok(data_dir
        .join("profiles")
        .join(format!("{profile_id}-{suffix}.yaml")))
}

fn remove_profile_file(data_dir: &Path, raw_path: &str) -> Result<(), String> {
    let path = Path::new(raw_path);
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    #[cfg(windows)]
    if metadata.file_attributes() & 0x400 != 0 {
        return Err(format!(
            "拒绝删除 Profile Reparse Point：{}",
            path.display()
        ));
    }
    #[cfg(not(windows))]
    if metadata.file_type().is_symlink() {
        return Err(format!("拒绝删除 Profile 符号链接：{}", path.display()));
    }

    let profiles_root = fs::canonicalize(data_dir.join("profiles"))
        .map_err(|e| format!("解析 Profile 目录失败：{e}"))?;
    let canonical_path =
        fs::canonicalize(path).map_err(|e| format!("解析 Profile 文件失败：{e}"))?;
    if !canonical_path.starts_with(&profiles_root) {
        return Err("Profile 文件必须位于应用数据目录的 profiles 文件夹内".to_string());
    }
    fs::remove_file(path).map_err(|e| e.to_string())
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
) -> Result<(Profile, Option<String>), String> {
    let current = profiles
        .iter_mut()
        .find(|profile| profile.id == expected.id)
        .ok_or_else(|| "Profile 已在下载期间删除，已取消更新".to_string())?;
    if !same_profile_revision(current, expected) {
        return Err("Profile 已在下载期间被其他操作更新，请重试".to_string());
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

fn decode_userinfo(value: &str, kind: &str, index: usize) -> Result<String, String> {
    percent_decode_str(value)
        .decode_utf8()
        .map(|decoded| decoded.into_owned())
        .map_err(|_| format!("第 {index} 个 {kind} 节点用户信息不是有效 UTF-8"))
}

fn proxy_name(url: &Url, index: usize, used_names: &mut HashSet<String>) -> Result<String, String> {
    let candidate = url
        .fragment()
        .map(|fragment| {
            percent_decode_str(fragment)
                .decode_utf8()
                .map(|decoded| decoded.into_owned())
                .map_err(|_| format!("第 {index} 个订阅节点名称不是有效 UTF-8"))
        })
        .transpose()?
        .filter(|fragment| !fragment.trim().is_empty())
        .unwrap_or_else(|| format!("Node {index}"));
    if used_names.insert(candidate.clone()) {
        return Ok(candidate);
    }
    for suffix in 2.. {
        let unique = format!("{candidate} {suffix}");
        if used_names.insert(unique.clone()) {
            return Ok(unique);
        }
    }
    unreachable!("the suffix loop always returns a unique name")
}

fn proxy_base(url: &Url, name: String, proxy_type: &str) -> Result<Mapping, String> {
    let server = url
        .host_str()
        .ok_or_else(|| "订阅节点缺少服务器地址".to_string())?;
    let port = url.port().ok_or_else(|| "订阅节点缺少端口".to_string())?;
    let mut map = Mapping::new();
    set_string(&mut map, "name", name);
    set_string(&mut map, "type", proxy_type);
    set_string(&mut map, "server", server);
    map.insert(value_key("port"), Value::Number(port.into()));
    Ok(map)
}

fn parse_proxy_uri(
    line: &str,
    index: usize,
    used_names: &mut HashSet<String>,
) -> Result<Value, String> {
    let url = Url::parse(line).map_err(|_| format!("第 {index} 个订阅节点 URL 无效"))?;
    let name = proxy_name(&url, index, used_names)?;
    // The url crate normalizes schemes to lowercase during parsing.
    let scheme = url.scheme();
    let map = match scheme {
        "vless" => {
            let mut map = proxy_base(&url, name, "vless")?;
            let uuid = decode_userinfo(url.username(), "VLESS", index)?;
            if uuid.is_empty() {
                return Err(format!("第 {index} 个 VLESS 节点缺少 UUID"));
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
                return Err(format!("第 {index} 个 Hysteria2 节点缺少密码"));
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
                return Err(format!("第 {index} 个 TUIC 节点缺少 UUID 或密码"));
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
        _ => return Err(format!("订阅节点协议暂不支持：{scheme}")),
    };
    Ok(Value::Mapping(map))
}

fn uri_subscription_to_yaml(source: &str) -> Result<String, String> {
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
        return Err("订阅中没有可用节点".to_string());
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
    serde_yaml::to_string(&Value::Mapping(root)).map_err(|e| format!("生成订阅 YAML 失败：{e}"))
}

fn decode_subscription_source(body: &str) -> Result<String, String> {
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
    .ok_or_else(|| "订阅格式不是 Mihomo YAML 或可识别的 Base64 节点列表".to_string())?;
    String::from_utf8(decoded).map_err(|_| "订阅 Base64 内容不是 UTF-8 文本".to_string())
}

fn normalize_subscription_body(body: &str) -> Result<String, String> {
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
pub fn profile_list(app: AppHandle) -> Result<Vec<Profile>, String> {
    read_profiles(&app)
}

#[tauri::command]
pub async fn profile_add(app: AppHandle, name: String, url: String) -> Result<Profile, String> {
    crate::ensure_mutations_allowed(&app)?;
    let url = validate_subscription_url(&url)?;
    let name = name.trim();
    if name.is_empty() {
        return Err("Profile 名称不能为空".to_string());
    }

    let _registry = lock_registry().await;
    let mut profiles = read_profiles(&app)?;
    if profiles.iter().any(|profile| profile.url == url) {
        return Err("这个订阅 URL 已经添加".to_string());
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
pub async fn profile_download(app: AppHandle, id: String) -> Result<Profile, String> {
    crate::ensure_mutations_allowed(&app)?;
    let profile = {
        let _registry = lock_registry().await;
        read_profiles(&app)?
            .into_iter()
            .find(|profile| profile.id == id)
            .ok_or_else(|| "找不到这个 Profile".to_string())?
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
        return Err("订阅响应为空".to_string());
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
                eprintln!("清理未提交 Profile 文件失败：{cleanup_error}");
            }
            return Err(error);
        }
    };
    if let Err(error) = write_profiles(&app, &profiles) {
        if let Err(cleanup_error) = remove_profile_file(&data_dir, &path.display().to_string()) {
            eprintln!("清理未提交 Profile 文件失败：{cleanup_error}");
        }
        return Err(error);
    }
    if let Some(previous_path) = previous_path {
        if previous_path != path.display().to_string() {
            if let Err(error) = remove_profile_file(&data_dir, &previous_path) {
                eprintln!("清理旧 Profile 文件失败：{error}");
            }
        }
    }
    crate::diagnostics::record_event(&app, "info", "profile", "Profile updated");
    Ok(updated)
}

#[tauri::command]
pub async fn profile_apply(app: AppHandle, id: String) -> Result<String, String> {
    crate::ensure_mutations_allowed(&app)?;
    crate::config::apply_profile(app, id).await
}

#[tauri::command]
pub async fn profile_remove(app: AppHandle, id: String) -> Result<(), String> {
    crate::ensure_mutations_allowed(&app)?;
    let _registry = lock_registry().await;
    let data_dir = data_dir(&app)?;
    let mut profiles = read_profiles(&app)?;
    let index = profiles
        .iter()
        .position(|profile| profile.id == id)
        .ok_or_else(|| "找不到这个 Profile".to_string())?;
    let previous_path = profiles[index].file_path.clone();
    profiles.remove(index);
    let active_was_removed =
        crate::config::active_profile_id_at(&data_dir)?.as_deref() == Some(&id);
    crate::config::clear_active_profile_if_matches_at(&data_dir, &id)?;
    if let Err(error) = write_profiles(&app, &profiles) {
        if active_was_removed {
            if let Err(rollback_error) = crate::config::set_active_profile_id_at(&data_dir, &id) {
                return Err(format!(
                    "删除 Profile 失败：{error}；恢复活动来源指针失败：{rollback_error}"
                ));
            }
        }
        return Err(error);
    }
    if let Some(path) = previous_path {
        if let Err(error) = remove_profile_file(&data_dir, &path) {
            eprintln!("清理已删除 Profile 文件失败：{error}");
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
            ("ss://abc@example.com:8388#SS", "协议暂不支持"),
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
    fn base64_wrapped_yaml_is_unwrapped_and_garbage_is_rejected() {
        let source = "mixed-port: 7890\nproxies: []\n";
        let encoded = general_purpose::STANDARD.encode(source);
        assert_eq!(normalize_subscription_body(&encoded).unwrap(), source);

        let error = normalize_subscription_body("!!!not-base64!!!").unwrap_err();
        assert!(error.contains("Base64"), "unexpected error: {error}");
    }
}
