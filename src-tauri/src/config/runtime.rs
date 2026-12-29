use super::*;

#[derive(Deserialize, Serialize)]
pub(crate) struct RuntimeListenerState {
    pub(crate) mixed_port: u16,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ActiveProfileState {
    pub(crate) profile_id: String,
}

pub(crate) fn active_profile_id_at(data_dir: &Path) -> crate::error::AppResult<Option<String>> {
    let path = data_dir.join(ACTIVE_PROFILE_FILE);
    let Some(content) = read_text_file_at(&path, "读取活动 Profile")? else {
        return Ok(None);
    };
    let state = serde_json::from_str::<ActiveProfileState>(&content)
        .map_err(|error| format!("活动 Profile 状态损坏：{error}"))?;
    if state.profile_id.trim().is_empty() {
        return Err(("活动 Profile 状态无效".to_string()).into());
    }
    Ok(Some(state.profile_id))
}

pub(crate) fn set_active_profile_id_at(
    data_dir: &Path,
    profile_id: &str,
) -> crate::error::AppResult<()> {
    let value = serde_json::to_vec(&ActiveProfileState {
        profile_id: profile_id.to_string(),
    })
    .map_err(|error| error.to_string())?;
    write_atomic(&data_dir.join(ACTIVE_PROFILE_FILE), &value)
}

pub(crate) fn clear_active_profile_if_matches_at(
    data_dir: &Path,
    profile_id: &str,
) -> crate::error::AppResult<()> {
    if active_profile_id_at(data_dir)?.as_deref() == Some(profile_id) {
        remove_file(
            &data_dir.join(ACTIVE_PROFILE_FILE),
            "清理已删除 Profile 的活动来源指针",
        )?;
    }
    Ok(())
}

pub(crate) fn read_active_base_at(data_dir: &Path) -> crate::error::AppResult<Option<Value>> {
    let path = active_base_path_at(data_dir);
    let Some(content) = read_text_file_at(&path, "读取活动 Profile 基线")? else {
        return Ok(None);
    };
    let value = serde_yaml::from_str::<Value>(&content)
        .map_err(|error| format!("活动 Profile 基线损坏：{error}"))?;
    if !value.is_mapping() {
        return Err(("活动 Profile 基线根节点必须是 YAML 对象".to_string()).into());
    }
    Ok(Some(value))
}

pub(crate) fn read_active_base_or_migrate_at(
    data_dir: &Path,
) -> crate::error::AppResult<Option<Value>> {
    if let Some(value) = read_active_base_at(data_dir)? {
        return Ok(Some(value));
    }
    let Some(content) = read_text_file_at(&config_path_at(data_dir), "读取旧 Runtime 配置")?
    else {
        return Ok(None);
    };
    let value = serde_yaml::from_str::<Value>(&content)
        .map_err(|error| format!("旧 Runtime 配置损坏：{error}"))?;
    validate_config(&value)?;
    write_active_base_at(data_dir, &value)?;
    Ok(Some(value))
}

pub(crate) fn write_active_base_at(data_dir: &Path, value: &Value) -> crate::error::AppResult<()> {
    let yaml = serde_yaml::to_string(value)
        .map_err(|error| format!("生成活动 Profile 基线失败：{error}"))?;
    write_atomic(&active_base_path_at(data_dir), yaml.as_bytes())
}

pub(crate) fn restore_optional_file(
    path: &Path,
    content: Option<&str>,
    label: &str,
) -> crate::error::AppResult<()> {
    match content {
        Some(content) => write_atomic(path, content.as_bytes()),
        None => remove_file(path, label),
    }
}

pub(crate) fn commit_runtime_state_at(
    data_dir: &Path,
    profile_id: &str,
    base_value: &Value,
    runtime_yaml: &str,
) -> crate::error::AppResult<()> {
    let stable_path = config_path_at(data_dir);
    let base_path = active_base_path_at(data_dir);
    let active_path = data_dir.join(ACTIVE_PROFILE_FILE);
    let previous_stable = read_text_file_at(&stable_path, "读取旧 Runtime 配置")?;
    let previous_base = read_text_file_at(&base_path, "读取旧活动 Profile 基线")?;
    let previous_active = read_text_file_at(&active_path, "读取旧活动 Profile 状态")?;

    let commit = write_active_base_at(data_dir, base_value)
        .and_then(|_| write_atomic(&stable_path, runtime_yaml.as_bytes()))
        .and_then(|_| set_active_profile_id_at(data_dir, profile_id));
    if let Err(error) = commit {
        let mut rollback_errors = Vec::new();
        if let Err(rollback) = restore_optional_file(
            &base_path,
            previous_base.as_deref(),
            "回滚活动 Profile 基线",
        ) {
            rollback_errors.push(rollback);
        }
        if let Err(rollback) = restore_optional_file(
            &stable_path,
            previous_stable.as_deref(),
            "回滚 Runtime 配置",
        ) {
            rollback_errors.push(rollback);
        }
        if let Err(rollback) = restore_optional_file(
            &active_path,
            previous_active.as_deref(),
            "回滚活动 Profile 状态",
        ) {
            rollback_errors.push(rollback);
        }
        return Err((if rollback_errors.is_empty() {
            error.message().to_string()
        } else {
            format!(
                "{error}；回滚持久状态失败：{}",
                rollback_errors
                    .iter()
                    .map(|e| e.message())
                    .collect::<Vec<_>>()
                    .join("；")
            )
        })
        .into());
    }
    Ok(())
}

pub(crate) fn restore_active_runtime_config_at(data_dir: &Path) -> crate::error::AppResult<bool> {
    let Some(mut value) = read_active_base_or_migrate_at(data_dir)? else {
        return Ok(false);
    };
    apply_runtime_layers(data_dir, &mut value)?;
    let yaml = serde_yaml::to_string(&value)
        .map_err(|error| format!("生成活动 Runtime 配置失败：{error}"))?;
    write_atomic(&config_path_at(data_dir), yaml.as_bytes())?;
    Ok(true)
}

pub(crate) fn active_runtime_value_at(data_dir: &Path) -> crate::error::AppResult<Option<Value>> {
    let Some(mut value) = read_active_base_or_migrate_at(data_dir)? else {
        return Ok(None);
    };
    apply_runtime_layers(data_dir, &mut value)?;
    Ok(Some(value))
}

pub(crate) fn restore_active_profile_config_at(data_dir: &Path) -> crate::error::AppResult<bool> {
    restore_active_runtime_config_at(data_dir)
}

pub(crate) fn clear_actual_runtime_mixed_port_at(data_dir: &Path) -> crate::error::AppResult<()> {
    let path = data_dir.join(RUNTIME_LISTENER_FILE);
    if path.exists() {
        remove_file(&path, "清理 MioProxy runtime listener state")?;
    }
    Ok(())
}

pub(crate) fn commit_actual_runtime_mixed_port_at(
    data_dir: &Path,
    mixed_port: u16,
) -> crate::error::AppResult<()> {
    let value = serde_json::to_vec(&RuntimeListenerState { mixed_port })
        .map_err(|error| error.to_string())?;
    write_atomic(&data_dir.join(RUNTIME_LISTENER_FILE), &value)
}

pub(crate) fn actual_runtime_mixed_port_at(data_dir: &Path) -> Option<u16> {
    let path = data_dir.join(RUNTIME_LISTENER_FILE);
    let content = read_text_file_at(&path, "读取 MioProxy runtime listener state").ok()??;
    serde_json::from_str::<RuntimeListenerState>(&content)
        .ok()
        .map(|state| state.mixed_port)
}

pub(crate) fn runtime_mixed_port_at(data_dir: &Path) -> Option<u16> {
    let path = config_path_at(data_dir);
    let content = read_text_file_at(&path, "读取 MioProxy 运行配置").ok()??;
    let value = serde_yaml::from_str::<Value>(&content).ok()?;
    value
        .as_mapping()
        .and_then(|map| configured_port(map, "mixed-port"))
}

pub(crate) fn validate_config(value: &Value) -> crate::error::AppResult<()> {
    let map = value.as_mapping().ok_or_else(|| {
        crate::error::AppError::from("最终配置根节点必须是 YAML 对象".to_string())
    })?;
    if let Some(port) = mapping_value(map, "mixed-port") {
        let port = port
            .as_i64()
            .ok_or_else(|| crate::error::AppError::from("mixed-port 必须是数字".to_string()))?;
        if !(1..=65535).contains(&port) {
            return Err(("mixed-port 必须在 1 到 65535 之间".to_string()).into());
        }
    }
    for key in ["proxies", "proxy-groups", "rules"] {
        if let Some(value) = mapping_value(map, key) {
            if !value.is_sequence() {
                return Err((format!("{key} 必须是 YAML 列表")).into());
            }
        }
    }
    for key in ["dns", "rule-providers"] {
        if let Some(value) = mapping_value(map, key) {
            if !value.is_mapping() {
                return Err((format!("{key} 必须是 YAML 对象")).into());
            }
        }
    }
    if let Some(dns) = mapping_value(map, "dns").and_then(Value::as_mapping) {
        if let Some(enable) = mapping_value(dns, "enable") {
            if !enable.is_bool() {
                return Err(("dns.enable 必须是布尔值".to_string()).into());
            }
        }
        if let Some(mode) = mapping_value(dns, "enhanced-mode") {
            let mode = mode.as_str().ok_or_else(|| {
                crate::error::AppError::from("dns.enhanced-mode 必须是字符串".to_string())
            })?;
            if !matches!(mode, "fake-ip" | "redir-host") {
                return Err(("dns.enhanced-mode 只支持 fake-ip 或 redir-host".to_string()).into());
            }
        }
        if let Some(mode) = mapping_value(dns, "fake-ip-filter-mode") {
            let mode = mode.as_str().ok_or_else(|| {
                crate::error::AppError::from("dns.fake-ip-filter-mode 必须是字符串".to_string())
            })?;
            if !matches!(mode, "blacklist" | "whitelist" | "rule") {
                return Err(
                    ("dns.fake-ip-filter-mode 只支持 blacklist、whitelist 或 rule".to_string())
                        .into(),
                );
            }
        }
        for key in [
            "default-nameserver",
            "nameserver",
            "fallback",
            "fake-ip-filter",
            "proxy-server-nameserver",
        ] {
            if let Some(items) = mapping_value(dns, key) {
                let sequence = items
                    .as_sequence()
                    .ok_or_else(|| format!("dns.{key} 必须是 YAML 列表"))?;
                if sequence.iter().any(|item| !item.is_string()) {
                    return Err((format!("dns.{key} 只能包含字符串")).into());
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_profile_yaml(source: &str) -> crate::error::AppResult<()> {
    let value =
        serde_yaml::from_str::<Value>(source).map_err(|e| format!("Profile YAML 无效：{e}"))?;
    validate_config(&value)
}

pub(crate) fn build_value_at(
    data_dir: &Path,
    profile_id: &str,
) -> crate::error::AppResult<BuiltConfig> {
    let profiles_path = data_dir.join("profiles.json");
    let profiles_content =
        read_text_file_at(&profiles_path, "读取 Profile 数据")?.ok_or_else(|| {
            crate::error::AppError::from("读取 Profile 数据失败：文件不存在".to_string())
        })?;
    let profile = serde_json::from_str::<Vec<profiles::Profile>>(&profiles_content)
        .map_err(|e| format!("Profile 数据损坏：{e}"))?
        .into_iter()
        .find(|candidate| candidate.id == profile_id)
        .ok_or_else(|| crate::error::AppError::from("找不到这个 Profile".to_string()))?;
    let source_path = profile
        .file_path
        .as_ref()
        .ok_or_else(|| crate::error::AppError::from("请先下载这个 Profile".to_string()))?;
    let source_path = profile_source_path_at(data_dir, source_path)?;
    let source = read_text_file_at(&source_path, "读取 Profile YAML")?.ok_or_else(|| {
        crate::error::AppError::from("读取 Profile YAML 失败：文件不存在".to_string())
    })?;
    if source.trim().is_empty() {
        return Err(("Profile YAML 为空".to_string()).into());
    }
    let mut base =
        serde_yaml::from_str::<Value>(&source).map_err(|e| format!("Profile YAML 无效：{e}"))?;
    let (override_value, override_content) = read_override_value_at(data_dir)?;
    merge_values(&mut base, override_value);
    validate_config(&base)?;
    let base_value = base.clone();
    apply_runtime_layers(data_dir, &mut base)?;
    Ok(BuiltConfig {
        profile,
        base_value,
        value: base,
        override_active: !override_content.trim().is_empty(),
    })
}

pub(crate) fn apply_runtime_layers(
    data_dir: &Path,
    base: &mut Value,
) -> crate::error::AppResult<()> {
    let runtime_override = read_runtime_override_value_at(data_dir)?;
    let tun_enabled = runtime_override
        .as_mapping()
        .and_then(|map| mapping_value(map, "tun"))
        .and_then(Value::as_mapping)
        .and_then(|tun| mapping_value(tun, "enable"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    merge_values(base, runtime_override);
    let map = base.as_mapping_mut().ok_or_else(|| {
        crate::error::AppError::from("Profile YAML 根节点必须是 YAML 对象".to_string())
    })?;
    let existing_tun = map.remove(value_key("tun")).unwrap_or_else(empty_mapping);
    let mut tun = existing_tun;
    let tun_map = tun.as_mapping_mut().ok_or_else(|| {
        crate::error::AppError::from("最终配置的 tun 必须是 YAML 对象".to_string())
    })?;
    tun_map.insert(value_key("enable"), Value::Bool(tun_enabled));
    map.insert(value_key("tun"), tun);
    map.insert(
        value_key("external-controller"),
        Value::String(mihomo::CONTROLLER.to_string()),
    );
    map.insert(
        value_key("secret"),
        Value::String(mihomo::secret().to_string()),
    );
    if let Some(port) = runtime_mixed_port_at(data_dir) {
        map.insert(value_key("mixed-port"), Value::Number(port.into()));
    }
    apply_auto_outbound_compatibility(map);
    validate_config(base)?;
    Ok(())
}

pub(crate) fn apply_auto_outbound_compatibility(
    map: &mut Mapping,
) -> outbound::OutboundCompatibility {
    let compatibility = outbound::resolve().unwrap_or_default();
    apply_auto_outbound_compatibility_with(map, &compatibility);
    compatibility
}

pub(crate) fn apply_auto_outbound_compatibility_with(
    map: &mut Mapping,
    compatibility: &outbound::OutboundCompatibility,
) {
    if !compatibility.foreign_tun_detected {
        return;
    }
    if mapping_value(map, "interface-name").is_none() {
        if let Some(interface) = compatibility.selected.as_ref() {
            map.insert(
                value_key("interface-name"),
                Value::String(interface.alias.clone()),
            );
        }
    }
    if mapping_value(map, "dns").is_none() {
        map.insert(value_key("dns"), Value::Mapping(Mapping::new()));
    }
    let Some(dns) = mapping_value_mut(map, "dns").and_then(Value::as_mapping_mut) else {
        return;
    };
    if mapping_value(dns, "proxy-server-nameserver").is_none() {
        let resolvers = ["default-nameserver", "nameserver"]
            .into_iter()
            .find_map(|key| {
                mapping_value(dns, key)
                    .and_then(Value::as_sequence)
                    .filter(|values| !values.is_empty())
                    .cloned()
            })
            .unwrap_or_else(|| vec![Value::String("system".to_string())]);
        dns.insert(
            value_key("proxy-server-nameserver"),
            Value::Sequence(resolvers),
        );
    }
}

pub(crate) fn profile_source_path_at(
    data_dir: &Path,
    source_path: &str,
) -> crate::error::AppResult<std::path::PathBuf> {
    let profiles_dir = data_dir.join("profiles");
    ensure_not_reparse(&profiles_dir)?;
    let source_path = Path::new(source_path);
    if !source_path.is_absolute() || is_network_path(source_path) {
        return Err(("Profile 文件必须位于应用数据目录的 profiles 文件夹内".to_string()).into());
    }
    ensure_not_reparse(source_path)?;
    let profiles_root =
        fs::canonicalize(&profiles_dir).map_err(|e| format!("解析 Profile 目录失败：{e}"))?;
    let canonical_source =
        fs::canonicalize(source_path).map_err(|e| format!("解析 Profile 文件失败：{e}"))?;
    if !canonical_source.starts_with(&profiles_root) {
        return Err(("Profile 文件必须位于应用数据目录的 profiles 文件夹内".to_string()).into());
    }
    Ok(canonical_source)
}

#[cfg(windows)]
pub(crate) fn is_network_path(path: &Path) -> bool {
    let value = path.as_os_str().to_string_lossy().to_ascii_lowercase();
    value.starts_with(r"\\.\")
        || value.starts_with(r"\\?\unc\")
        || (value.starts_with(r"\\") && !value.starts_with(r"\\?\"))
}

#[cfg(not(windows))]
pub(crate) fn is_network_path(_path: &Path) -> bool {
    false
}

pub(crate) fn tun_enabled_in_value(value: &Value) -> bool {
    value
        .as_mapping()
        .and_then(|map| mapping_value(map, "tun"))
        .and_then(Value::as_mapping)
        .and_then(|tun| mapping_value(tun, "enable"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}
