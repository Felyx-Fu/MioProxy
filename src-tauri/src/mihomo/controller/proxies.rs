use super::*;

pub(crate) fn expected_status_string(value: &serde_yaml::Value) -> Option<String> {
    match value {
        serde_yaml::Value::String(value) => Some(value.clone()),
        serde_yaml::Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

pub(crate) fn proxy_entries_mut(value: &mut Value) -> Option<&mut serde_json::Map<String, Value>> {
    if value.get("proxies").and_then(Value::as_object).is_some() {
        value.get_mut("proxies").and_then(Value::as_object_mut)
    } else {
        value.as_object_mut()
    }
}

pub(crate) fn proxy_entries(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    value
        .get("proxies")
        .and_then(Value::as_object)
        .or_else(|| value.as_object())
}

pub(crate) fn provider_entries(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    value
        .get("providers")
        .and_then(Value::as_object)
        .or_else(|| value.as_object())
}

pub(crate) fn provider_contains_node(provider: &Value, node: &str) -> bool {
    provider
        .get("proxies")
        .and_then(Value::as_array)
        .is_some_and(|nodes| {
            nodes.iter().any(|entry| {
                entry
                    .get("name")
                    .and_then(Value::as_str)
                    .or_else(|| entry.as_str())
                    == Some(node)
            })
        })
}

pub(crate) fn is_actual_proxy_provider(provider: &Value) -> bool {
    matches!(
        provider.get("vehicleType").and_then(Value::as_str),
        Some("HTTP" | "File" | "Inline")
    )
}

pub(crate) fn explicit_provider_hint(entry: Option<&Value>) -> Option<String> {
    ["provider-name", "providerName"]
        .into_iter()
        .find_map(|key| {
            entry
                .and_then(|value| value.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
        })
}

pub(crate) fn is_proxy_group_type(entry: Option<&Value>) -> bool {
    matches!(
        entry
            .and_then(|value| value.get("type"))
            .and_then(Value::as_str),
        Some(
            "Selector"
                | "URLTest"
                | "Fallback"
                | "LoadBalance"
                | "Relay"
                | "Smart"
                | "Random"
                | "Script"
        )
    )
}

pub(crate) fn is_strategy_group_type(entry: Option<&Value>) -> bool {
    matches!(
        entry
            .and_then(|value| value.get("type"))
            .and_then(Value::as_str),
        Some("Selector" | "URLTest" | "Fallback" | "LoadBalance")
    )
}

pub(crate) fn proxy_entry_kind(entry: Option<&Value>) -> ProxyEntryKind {
    if is_proxy_group_type(entry) {
        return ProxyEntryKind::Group;
    }
    if matches!(
        entry
            .and_then(|value| value.get("type"))
            .and_then(Value::as_str),
        Some("Direct" | "Reject" | "RejectDrop" | "Pass" | "PassRule" | "Compatible")
    ) {
        return ProxyEntryKind::Builtin;
    }
    ProxyEntryKind::Ordinary
}

pub(crate) fn provider_source_names(
    group: &RuntimeProxyGroup,
    config: &RuntimeProxyGroupConfig,
    providers: &serde_json::Map<String, Value>,
) -> BTreeSet<String> {
    let mut sources = BTreeSet::new();
    for provider in &group.use_providers {
        if providers
            .get(provider)
            .is_some_and(is_actual_proxy_provider)
        {
            sources.insert(provider.clone());
        }
    }
    if group.include_all || group.include_all_providers {
        for provider in config.proxy_providers.keys() {
            if providers
                .get(provider)
                .is_some_and(is_actual_proxy_provider)
            {
                sources.insert(provider.clone());
            }
        }
    }
    sources
}

pub(crate) fn runtime_proxy_member_context(
    group: Option<&RuntimeProxyGroup>,
    config: Option<&RuntimeProxyGroupConfig>,
    provider_data: Option<&Value>,
    node: &str,
    node_entry: Option<&Value>,
) -> RuntimeProxyMemberContext {
    let kind = proxy_entry_kind(node_entry);
    if matches!(kind, ProxyEntryKind::Group | ProxyEntryKind::Builtin) {
        return RuntimeProxyMemberContext {
            kind,
            provider: None,
            provider_candidates: None,
            provider_resolution: None,
        };
    }

    let providers = provider_data.and_then(provider_entries);
    if let Some(hint) = explicit_provider_hint(node_entry) {
        if providers
            .and_then(|entries| entries.get(&hint))
            .is_some_and(|provider| {
                is_actual_proxy_provider(provider) && provider_contains_node(provider, node)
            })
        {
            return RuntimeProxyMemberContext {
                kind: ProxyEntryKind::Provider,
                provider: Some(hint),
                provider_candidates: None,
                provider_resolution: Some("resolved"),
            };
        }
        if providers.is_none() {
            return RuntimeProxyMemberContext {
                kind: ProxyEntryKind::Ordinary,
                provider: None,
                provider_candidates: None,
                provider_resolution: Some("unresolved"),
            };
        }
    }

    let Some(group) = group else {
        return RuntimeProxyMemberContext {
            kind: ProxyEntryKind::Ordinary,
            provider: None,
            provider_candidates: None,
            provider_resolution: None,
        };
    };
    let has_provider_sources =
        !group.use_providers.is_empty() || group.include_all || group.include_all_providers;
    let has_only_all_proxy_source = group.include_all_proxies && !has_provider_sources;
    if !has_provider_sources || has_only_all_proxy_source {
        return RuntimeProxyMemberContext {
            kind: ProxyEntryKind::Ordinary,
            provider: None,
            provider_candidates: None,
            provider_resolution: None,
        };
    }

    let Some(config) = config else {
        return RuntimeProxyMemberContext {
            kind: ProxyEntryKind::Ordinary,
            provider: None,
            provider_candidates: None,
            provider_resolution: Some("unresolved"),
        };
    };
    let Some(providers) = providers else {
        return RuntimeProxyMemberContext {
            kind: ProxyEntryKind::Ordinary,
            provider: None,
            provider_candidates: None,
            provider_resolution: Some("unresolved"),
        };
    };

    let sources = provider_source_names(group, config, providers);
    let candidates = sources
        .into_iter()
        .filter(|provider| {
            providers.get(provider).is_some_and(|entry| {
                is_actual_proxy_provider(entry) && provider_contains_node(entry, node)
            })
        })
        .collect::<Vec<_>>();
    let explicit_proxy_member = group.proxies.iter().any(|member| member == node);

    match candidates.as_slice() {
        [provider] if !explicit_proxy_member => RuntimeProxyMemberContext {
            kind: ProxyEntryKind::Provider,
            provider: Some(provider.clone()),
            provider_candidates: None,
            provider_resolution: Some("resolved"),
        },
        [] => RuntimeProxyMemberContext {
            kind: ProxyEntryKind::Ordinary,
            provider: None,
            provider_candidates: None,
            provider_resolution: None,
        },
        _ => RuntimeProxyMemberContext {
            kind: ProxyEntryKind::Ordinary,
            provider: None,
            provider_candidates: Some(candidates),
            provider_resolution: Some("ambiguous"),
        },
    }
}

pub(crate) fn merge_runtime_proxy_group_context_from_config(
    proxies: &mut Value,
    config: &RuntimeProxyGroupConfig,
    provider_data: Option<&Value>,
) {
    let Some(groups) = proxy_entries_mut(proxies) else {
        return;
    };
    let group_names = groups.keys().cloned().collect::<Vec<_>>();

    for group_name in group_names {
        let runtime_group = config
            .proxy_groups
            .iter()
            .find(|group| group.name == group_name);
        let member_names = groups
            .get(&group_name)
            .and_then(|entry| entry.get("all"))
            .and_then(Value::as_array)
            .map(|members| {
                members
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>()
            });

        let member_contexts = member_names.map(|members| {
            members
                .into_iter()
                .map(|node| {
                    let node_entry = groups.get(&node);
                    let context = runtime_proxy_member_context(
                        runtime_group,
                        Some(config),
                        provider_data,
                        &node,
                        node_entry,
                    );
                    (
                        node,
                        serde_json::to_value(context).expect("latency member context serializes"),
                    )
                })
                .collect::<serde_json::Map<_, _>>()
        });

        let Some(entry) = groups.get_mut(&group_name).and_then(Value::as_object_mut) else {
            continue;
        };
        if let Some(group) = runtime_group {
            if let Some(url) = group.url.as_ref().filter(|value| !value.trim().is_empty()) {
                entry.insert("testUrl".to_string(), Value::String(url.clone()));
            }
            if let Some(expected_status) = group
                .expected_status
                .as_ref()
                .and_then(expected_status_string)
            {
                entry.insert("expectedStatus".to_string(), Value::String(expected_status));
            }
        }
        if let Some(member_contexts) = member_contexts {
            entry.insert("memberContexts".to_string(), Value::Object(member_contexts));
        }
    }
}

pub(crate) fn strategy_group_order(
    proxies: &Value,
    config: Option<&RuntimeProxyGroupConfig>,
) -> Vec<String> {
    let Some(groups) = proxy_entries(proxies) else {
        return Vec::new();
    };
    let runtime_group_names = groups
        .iter()
        .filter(|(_, entry)| is_strategy_group_type(Some(entry)))
        .map(|(name, _)| name.clone())
        .collect::<BTreeSet<_>>();
    let mut configured_order = Vec::new();
    let mut included = BTreeSet::new();

    if let Some(config) = config {
        for group in &config.proxy_groups {
            if runtime_group_names.contains(&group.name) && included.insert(group.name.clone()) {
                configured_order.push(group.name.clone());
            }
        }
    }

    let mut runtime_only = runtime_group_names
        .into_iter()
        .filter(|name| !included.contains(name))
        .collect::<Vec<_>>();
    runtime_only.sort();
    configured_order.extend(runtime_only);
    configured_order
}

pub(crate) fn add_strategy_group_order_metadata(
    proxies: &mut Value,
    config: Option<&RuntimeProxyGroupConfig>,
) {
    let order = strategy_group_order(proxies, config)
        .into_iter()
        .map(Value::String)
        .collect();
    if let Some(response) = proxies.as_object_mut() {
        response.insert("groupOrder".to_string(), Value::Array(order));
    }
}

#[cfg(test)]
pub(crate) fn merge_runtime_proxy_group_context(proxies: &mut Value, yaml: &str) {
    let Ok(config) = serde_yaml::from_str::<RuntimeProxyGroupConfig>(yaml) else {
        return;
    };
    merge_runtime_proxy_group_context_from_config(proxies, &config, None);
}

pub(crate) async fn authoritative_runtime_config(app: &AppHandle) -> Option<String> {
    let service_path = crate::service::request_service_status(app)
        .await
        .ok()
        .flatten()
        .and_then(|status| {
            let path = PathBuf::from(status.core.config_path.trim());
            (!path.as_os_str().is_empty() && path.is_absolute()).then_some(path)
        });
    let path = match service_path {
        Some(path) => path,
        None => runtime_paths(app).ok()?.1,
    };
    crate::config::read_text_file_at(&path, "读取 Mihomo Runtime 配置")
        .ok()
        .flatten()
}

#[tauri::command]
pub async fn mihomo_proxies(app: AppHandle) -> Result<Value, crate::error::AppError> {
    let mut proxies = api_get("/proxies").await?;
    let provider_data = api_get("/providers/proxies").await.ok();
    let runtime_config = authoritative_runtime_config(&app)
        .await
        .and_then(|yaml| serde_yaml::from_str::<RuntimeProxyGroupConfig>(&yaml).ok());
    if let Some(config) = runtime_config.as_ref() {
        merge_runtime_proxy_group_context_from_config(&mut proxies, config, provider_data.as_ref());
    } else {
        // Keep the raw /proxies response renderable when the generated Runtime
        // is missing or stale. Explicit provider hints are still accepted only
        // after validation against /providers/proxies; no name-only identity is
        // fabricated from an unavailable Runtime source.
        let empty_config = RuntimeProxyGroupConfig::default();
        merge_runtime_proxy_group_context_from_config(
            &mut proxies,
            &empty_config,
            provider_data.as_ref(),
        );
    }
    add_strategy_group_order_metadata(&mut proxies, runtime_config.as_ref());
    Ok(proxies)
}

#[tauri::command]
pub async fn mihomo_rules() -> Result<Value, crate::error::AppError> {
    api_get("/rules")
        .await
        .map_err(crate::error::AppError::core)
}

#[tauri::command]
pub async fn mihomo_rule_providers() -> Result<Value, crate::error::AppError> {
    api_get("/providers/rules")
        .await
        .map_err(crate::error::AppError::core)
}

#[tauri::command]
pub async fn mihomo_rule_provider_update(
    app: AppHandle,
    name: String,
) -> Result<Value, crate::error::AppError> {
    ensure_managed_core(&app).await?;
    api_put(
        &format!("/providers/rules/{}", encode_path_segment(&name)),
        Value::Null,
    )
    .await
    .map_err(crate::error::AppError::core)
}

pub(crate) fn selected_node_from_snapshot(value: &Value) -> Option<String> {
    let groups = value
        .get("proxies")
        .and_then(Value::as_object)
        .or_else(|| value.as_object())?;
    groups
        .get("PROXY")
        .and_then(|group| group.get("now"))
        .and_then(Value::as_str)
        .or_else(|| {
            groups
                .values()
                .find_map(|group| group.get("now").and_then(Value::as_str))
        })
        .map(ToOwned::to_owned)
}

pub async fn current_node() -> Option<String> {
    api_get("/proxies")
        .await
        .ok()
        .and_then(|value| selected_node_from_snapshot(&value))
}

#[tauri::command]
pub async fn mihomo_reload(app: AppHandle) -> Result<Value, crate::error::AppError> {
    if let Some(result) = crate::service::request_reload(&app).await? {
        return Ok(result);
    }
    let (_, config) = runtime_paths(&app)?;
    if crate::config::read_text_file_at(&config, "读取 Mihomo 配置")?.is_none() {
        return Err(crate::error::AppError::core(
            "运行配置不存在，请等待 Core Ready".to_string(),
        ));
    }
    ensure_managed_core(&app).await?;
    api_put(
        "/configs?force=true",
        serde_json::json!({ "path": crate::config::mihomo_path_string(&config) }),
    )
    .await
    .map_err(crate::error::AppError::core)
}

#[tauri::command]
pub async fn mihomo_select_proxy(
    app: AppHandle,
    group: String,
    proxy: String,
) -> Result<Value, crate::error::AppError> {
    ensure_managed_core(&app).await?;
    let result = api_put(
        &format!("/proxies/{}", encode_path_segment(&group)),
        serde_json::json!({ "name": proxy }),
    )
    .await;
    if result.is_ok() {
        crate::tray::update_current_node(&app).await;
    }
    result.map_err(crate::error::AppError::core)
}

pub(crate) fn normalize_mode(value: &str) -> Result<String, String> {
    let mode = value.trim().to_ascii_lowercase();
    match mode.as_str() {
        "rule" | "global" | "direct" => Ok(mode),
        _ => Err(format!(
            "不支持的 Mihomo 模式：{value}（仅支持 rule、global、direct）"
        )),
    }
}

#[tauri::command]
pub async fn mihomo_set_mode(
    app: AppHandle,
    mode: String,
) -> Result<CoreStatus, crate::error::AppError> {
    let mode = normalize_mode(&mode)?;
    ensure_managed_core(&app).await?;
    api_patch("/configs", serde_json::json!({ "mode": mode }))
        .await
        .map_err(|error| format!("切换 Mihomo 模式失败：{error}"))?;
    let status = mihomo_status(app).await?;
    if status.mode != mode {
        return Err(crate::error::AppError::core(format!(
            "Mihomo 模式切换后权威状态仍为 {}，预期为 {}",
            status.mode, mode
        )));
    }
    Ok(status)
}

#[tauri::command]
pub async fn mihomo_proxy_delay(
    request: ProxyDelayRequest,
) -> Result<Value, crate::error::AppError> {
    let path = delay_request_path(&request)?;
    let outer_timeout_ms =
        effective_delay_timeout_ms(request.timeout_ms) + DELAY_OUTER_TIMEOUT_BUFFER_MS;
    api_get_with_timeout(&path, Duration::from_millis(outer_timeout_ms))
        .await
        .map_err(crate::error::AppError::core)
}
