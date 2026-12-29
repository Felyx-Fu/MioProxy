use super::*;

#[tauri::command]
pub fn override_get(app: AppHandle) -> Result<OverrideSnapshot, crate::error::AppError> {
    let (_value, content) = read_override_value(&app)?;
    let path = override_path(&app)?;
    Ok(OverrideSnapshot {
        content: content.clone(),
        path: path.display().to_string(),
        has_content: !content.trim().is_empty(),
        updated_at: None,
    })
}

#[tauri::command]
pub async fn override_set(
    app: AppHandle,
    content: String,
) -> Result<OverrideSnapshot, crate::error::AppError> {
    let _transition = ensure_override_editable(&app).await?;
    let value = if content.trim().is_empty() {
        empty_mapping()
    } else {
        serde_yaml::from_str::<Value>(&content)
            .map_err(|e| format!("本地 Override YAML 无效：{e}"))?
    };
    if !value.is_mapping() {
        return Err(crate::error::AppError::config(
            "本地 Override 根节点必须是 YAML 对象".to_string(),
        ));
    }
    let snapshot = write_override_value(&app, &value)?;
    Ok(OverrideSnapshot {
        content,
        ..snapshot
    })
}

#[tauri::command]
pub async fn config_preview(
    app: AppHandle,
    profile_id: String,
) -> Result<ConfigPreview, crate::error::AppError> {
    let _registry = crate::profiles::lock_registry().await;
    let (profile, value, override_active) = build_value(&app, &profile_id)?;
    let yaml = serde_yaml::to_string(&value).map_err(|e| format!("生成最终配置失败：{e}"))?;
    Ok(ConfigPreview {
        profile_id,
        profile_name: profile.name,
        yaml,
        override_active,
    })
}

pub(crate) async fn apply_config(
    app: AppHandle,
    profile_id: String,
) -> crate::error::AppResult<ConfigApplyResult> {
    let data_dir = app_data_dir(&app)?;
    let built = build_value_at(&data_dir, &profile_id)?;
    let profile_name = built.profile.name.clone();
    let override_active = built.override_active;
    let expected_tun = tun_enabled_in_value(&built.value);
    let yaml = serde_yaml::to_string(&built.value).map_err(|e| format!("生成最终配置失败：{e}"))?;
    let stable = config_path(&app)?;
    let candidate = candidate_path(&app)?;
    let previous_stable =
        read_text_file_at(&stable, "读取当前 Runtime 配置")?.ok_or_else(|| {
            crate::error::AppError::from(
                "当前 Runtime 配置不存在，拒绝无回滚点应用 Profile".to_string(),
            )
        })?;
    write_atomic(&candidate, yaml.as_bytes())?;
    if let Err(error) = mihomo::ensure_managed_core(&app).await {
        let _ = remove_file(&candidate, "清理候选配置");
        return Err((format!("Core 尚未 Ready，无法应用 Profile：{error}")).into());
    }
    if let Err(error) =
        load_candidate_with_geodata(&data_dir, &candidate, &bundled_geodata_dirs(&app)).await
    {
        let _ = remove_file(&candidate, "清理候选配置");
        return Err((format!("{error}；已保留当前配置")).into());
    }
    let finish = async {
        verify_controller_runtime(Some(expected_tun)).await?;
        commit_runtime_state_at(&data_dir, &profile_id, &built.base_value, &yaml)
    }
    .await;
    if let Err(error) = finish {
        let stable_restore = write_atomic(&stable, previous_stable.as_bytes());
        let controller_restore = if stable_restore.is_ok() {
            mihomo::api_put(
                "/configs?force=true",
                json!({ "path": mihomo_path_string(&stable) }),
            )
            .await
            .map(|_| ())
            .map_err(crate::error::AppError::from)
        } else {
            Err(crate::error::AppError::from(
                "旧 Runtime 配置文件恢复失败".to_string(),
            ))
        };
        let _ = remove_file(&candidate, "清理候选配置");
        return Err((match (stable_restore, controller_restore) {
            (Ok(()), Ok(())) => format!("应用 Profile 事务失败，已回滚：{error}"),
            (stable_result, controller_result) => format!(
                "应用 Profile 事务失败：{error}；Runtime 回滚：{}；Controller 回滚：{}",
                stable_result
                    .err()
                    .map(|e| e.message().to_string())
                    .unwrap_or_else(|| "成功".to_string()),
                controller_result
                    .err()
                    .map(|e| e.message().to_string())
                    .unwrap_or_else(|| "成功".to_string())
            ),
        })
        .into());
    }
    let _ = remove_file(&candidate, "清理候选配置");
    Ok(ConfigApplyResult {
        profile_id,
        profile_name,
        path: mihomo_path_string(&stable),
        controller_validated: true,
        override_active,
    })
}

pub(crate) async fn verify_controller_runtime(
    expected_tun: Option<bool>,
) -> crate::error::AppResult<()> {
    let configs = mihomo::api_get("/configs")
        .await
        .map_err(|error| format!("Controller 配置回读失败：{error}"))?;
    let proxies = mihomo::api_get("/proxies")
        .await
        .map_err(|error| format!("Controller 代理组回读失败：{error}"))?;
    if !proxies.is_object() {
        return Err(("Controller /proxies 返回格式无效".to_string()).into());
    }
    if let Some(expected) = expected_tun {
        let actual = configs
            .get("tun")
            .and_then(|tun| tun.as_object())
            .and_then(|tun| tun.get("enable"))
            .and_then(|enabled| enabled.as_bool())
            .unwrap_or(false);
        if actual != expected {
            return Err(
                (format!("Controller TUN 回读不一致：期望 {expected}，实际 {actual}")).into(),
            );
        }
    }
    Ok(())
}

pub async fn apply_profile(app: AppHandle, profile_id: String) -> crate::error::AppResult<String> {
    crate::ensure_mutations_allowed(&app)?;
    let _transition = crate::tun::lock_transitions().await;
    crate::tun::ensure_profile_apply_allowed(&app)?;
    let _registry = crate::profiles::lock_registry().await;
    let result =
        if let Some(result) = crate::service::request_apply_profile(&app, &profile_id).await? {
            result
        } else {
            let result = apply_config(app.clone(), profile_id.clone()).await?;
            crate::tun::rebind_active_profile(&app, &profile_id)?;
            result
        };
    Ok(format!(
        "{} · {} · {}",
        result.profile_name,
        "Mihomo 已校验并加载",
        if result.override_active {
            "已合并 Local Override"
        } else {
            "未使用 Local Override"
        }
    ))
}

#[tauri::command]
pub async fn config_apply(
    app: AppHandle,
    profile_id: String,
) -> Result<ConfigApplyResult, crate::error::AppError> {
    crate::ensure_mutations_allowed(&app)?;
    let _transition = crate::tun::lock_transitions().await;
    crate::tun::ensure_profile_apply_allowed(&app)?;
    let _registry = crate::profiles::lock_registry().await;
    if let Some(result) = crate::service::request_apply_profile(&app, &profile_id).await? {
        return Ok(result);
    }
    let result = apply_config(app.clone(), profile_id.clone()).await?;
    crate::tun::rebind_active_profile(&app, &profile_id)?;
    Ok(result)
}

#[tauri::command]
pub async fn dns_get(
    app: AppHandle,
    profile_id: String,
) -> Result<DnsSettings, crate::error::AppError> {
    let _registry = crate::profiles::lock_registry().await;
    let (_, value, _) = build_value(&app, &profile_id)?;
    let dns = value.as_mapping().and_then(|map| mapping_value(map, "dns"));
    Ok(settings_from_value(dns.unwrap_or(&Value::Null)))
}

#[tauri::command]
pub async fn dns_set(
    app: AppHandle,
    settings: DnsSettings,
) -> Result<OverrideSnapshot, crate::error::AppError> {
    let _transition = ensure_override_editable(&app).await?;
    let (mut value, _) = read_override_value(&app)?;
    let map = value.as_mapping_mut().ok_or_else(|| {
        crate::error::AppError::from("本地 Override 根节点必须是 YAML 对象".to_string())
    })?;
    let existing_dns = map.remove(value_key("dns")).unwrap_or_else(empty_mapping);
    let mut dns = existing_dns;
    merge_values(&mut dns, dns_value(&settings));
    map.insert(value_key("dns"), dns);
    write_override_value(&app, &value).map_err(crate::error::AppError::config)
}
