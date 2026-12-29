use super::*;

pub(crate) fn build_value(
    app: &AppHandle,
    profile_id: &str,
) -> crate::error::AppResult<(profiles::Profile, Value, bool)> {
    let built = build_value_at(&app_data_dir(app)?, profile_id)?;
    Ok((built.profile, built.value, built.override_active))
}

pub(crate) fn settings_from_value(value: &Value) -> DnsSettings {
    let Some(map) = value.as_mapping() else {
        return DnsSettings {
            enhanced_mode: "redir-host".to_string(),
            fake_ip_filter_mode: "blacklist".to_string(),
            ..Default::default()
        };
    };
    let values = |key: &str| {
        mapping_value(map, key)
            .and_then(Value::as_sequence)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    DnsSettings {
        enabled: mapping_value(map, "enable")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        enhanced_mode: mapping_value(map, "enhanced-mode")
            .and_then(Value::as_str)
            .unwrap_or("redir-host")
            .to_string(),
        default_nameserver: values("default-nameserver"),
        nameserver: values("nameserver"),
        fallback: values("fallback"),
        fake_ip_filter_mode: mapping_value(map, "fake-ip-filter-mode")
            .and_then(Value::as_str)
            .unwrap_or("blacklist")
            .to_string(),
        fake_ip_filter: values("fake-ip-filter"),
    }
}

pub(crate) fn dns_value(settings: &DnsSettings) -> Value {
    let mut map = Mapping::new();
    map.insert(value_key("enable"), Value::Bool(settings.enabled));
    map.insert(
        value_key("enhanced-mode"),
        Value::String(settings.enhanced_mode.clone()),
    );
    map.insert(
        value_key("default-nameserver"),
        Value::Sequence(
            settings
                .default_nameserver
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    map.insert(
        value_key("nameserver"),
        Value::Sequence(
            settings
                .nameserver
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    map.insert(
        value_key("fallback"),
        Value::Sequence(
            settings
                .fallback
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    map.insert(
        value_key("fake-ip-filter-mode"),
        Value::String(settings.fake_ip_filter_mode.clone()),
    );
    map.insert(
        value_key("fake-ip-filter"),
        Value::Sequence(
            settings
                .fake_ip_filter
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    Value::Mapping(map)
}

pub(crate) fn write_override_value(
    app: &AppHandle,
    value: &Value,
) -> crate::error::AppResult<OverrideSnapshot> {
    validate_config(&serde_yaml::to_value(value).map_err(|e| e.to_string())?)?;
    let content = if value.as_mapping().is_some_and(Mapping::is_empty) {
        String::new()
    } else {
        serde_yaml::to_string(value).map_err(|e| format!("生成 Override YAML 失败：{e}"))?
    };
    let has_content = !content.trim().is_empty();
    let path = override_path(app)?;
    write_atomic(&path, content.as_bytes())?;
    Ok(OverrideSnapshot {
        content,
        path: path.display().to_string(),
        has_content,
        updated_at: Some(timestamp()),
    })
}

pub(crate) async fn ensure_override_editable(
    app: &AppHandle,
) -> crate::error::AppResult<tokio::sync::MutexGuard<'static, ()>> {
    crate::ensure_mutations_allowed(app)?;
    Ok(crate::tun::lock_transitions().await)
}

pub(crate) fn restore_override_content_at(
    data_dir: &Path,
    content: &str,
) -> crate::error::AppResult<()> {
    let value = if content.trim().is_empty() {
        empty_mapping()
    } else {
        serde_yaml::from_str::<Value>(content)
            .map_err(|e| format!("恢复 Local Override 失败：{e}"))?
    };
    if !value.is_mapping() {
        return Err(("恢复的 Local Override 根节点必须是 YAML 对象".to_string()).into());
    }
    validate_config(&value)?;
    let path = override_path_at(data_dir);
    write_atomic(&path, content.as_bytes())
}

pub(crate) fn restore_override_content(
    app: &AppHandle,
    content: &str,
) -> crate::error::AppResult<()> {
    restore_override_content_at(&app_data_dir(app)?, content)
}

pub(crate) fn set_tun_enabled_at(data_dir: &Path, enabled: bool) -> crate::error::AppResult<()> {
    let mut value = read_runtime_override_value_at(data_dir)?;
    let map = value.as_mapping_mut().ok_or_else(|| {
        crate::error::AppError::from("Runtime Override 根节点必须是 YAML 对象".to_string())
    })?;
    if !enabled {
        map.remove(value_key("tun"));
        map.remove(value_key("dns"));
        if map.is_empty() {
            return remove_file(
                &runtime_override_path_at(data_dir),
                "清理 TUN Runtime Override",
            );
        }
        let content = serde_yaml::to_string(&value)
            .map_err(|e| format!("生成 Runtime Override YAML 失败：{e}"))?;
        return write_atomic(&runtime_override_path_at(data_dir), content.as_bytes());
    }
    let existing_tun = map.remove(value_key("tun")).unwrap_or_else(empty_mapping);
    let mut tun = existing_tun;
    let tun_map = tun.as_mapping_mut().ok_or_else(|| {
        crate::error::AppError::from("Runtime Override 的 tun 必须是 YAML 对象".to_string())
    })?;
    tun_map.insert(value_key("enable"), Value::Bool(enabled));
    let existing_dns = map.remove(value_key("dns")).unwrap_or_else(empty_mapping);
    let mut dns = existing_dns;
    let dns_map = dns.as_mapping_mut().ok_or_else(|| {
        crate::error::AppError::from("Runtime Override 的 dns 必须是 YAML 对象".to_string())
    })?;
    dns_map.insert(value_key("enable"), Value::Bool(true));
    map.insert(value_key("dns"), dns);
    tun_map.insert(value_key("stack"), Value::String("mixed".to_string()));
    tun_map.insert(value_key("device"), Value::String("MioProxy".to_string()));
    tun_map.insert(value_key("auto-route"), Value::Bool(true));
    tun_map.insert(value_key("auto-detect-interface"), Value::Bool(true));
    tun_map.insert(value_key("strict-route"), Value::Bool(true));
    tun_map.insert(
        value_key("dns-hijack"),
        Value::Sequence(vec![
            Value::String("any:53".to_string()),
            Value::String("tcp://any:53".to_string()),
        ]),
    );
    map.insert(value_key("tun"), tun);
    let content = serde_yaml::to_string(&value)
        .map_err(|e| format!("生成 Runtime Override YAML 失败：{e}"))?;
    validate_config(&value)?;
    write_atomic(&runtime_override_path_at(data_dir), content.as_bytes())
}

pub(crate) fn set_tun_enabled(app: &AppHandle, enabled: bool) -> crate::error::AppResult<()> {
    set_tun_enabled_at(&app_data_dir(app)?, enabled)
}
