use super::*;

pub(crate) fn app_data_dir(app: &AppHandle) -> crate::error::AppResult<std::path::PathBuf> {
    app.path()
        .app_data_dir()
        .map_err(|e| crate::error::AppError::from(e.to_string()))
}

pub(crate) fn config_path(app: &AppHandle) -> crate::error::AppResult<std::path::PathBuf> {
    Ok(app_data_dir(app)?.join("config.yaml"))
}

pub(crate) fn override_path(app: &AppHandle) -> crate::error::AppResult<std::path::PathBuf> {
    Ok(app_data_dir(app)?.join(OVERRIDE_FILE))
}

pub(crate) fn candidate_path(app: &AppHandle) -> crate::error::AppResult<std::path::PathBuf> {
    Ok(app_data_dir(app)?.join(CANDIDATE_FILE))
}

pub(crate) fn config_path_at(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("config.yaml")
}

/// Returns a path safe to pass across the Mihomo process/Controller boundary.
/// Windows filesystem APIs may expose `\\?\` paths, but Mihomo expects an ordinary
/// DOS or UNC path when resolving its data directory and GeoIP/GeoSite files.
pub(crate) fn mihomo_path_for_external_process(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let mut value = path.as_os_str().to_string_lossy().replace('/', "\\");
        if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
            value = format!(r"\\{rest}");
        } else if let Some(rest) = value.strip_prefix(r"\\?\") {
            value = rest.to_string();
        }
        PathBuf::from(value)
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

pub(crate) fn mihomo_path_string(path: &Path) -> String {
    mihomo_path_for_external_process(path)
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn bundled_geodata_dirs(app: &AppHandle) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(resource_dir) = app.path().resource_dir() {
        dirs.push(resource_dir.clone());
        dirs.push(resource_dir.join("binaries"));
    }
    if let Ok(executable) = std::env::current_exe() {
        if let Some(parent) = executable.parent() {
            dirs.push(parent.to_path_buf());
            dirs.push(parent.join("resources").join("binaries"));
            dirs.push(parent.join("binaries"));
        }
    }
    dirs
}

pub(crate) fn candidate_path_at(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(CANDIDATE_FILE)
}

pub(crate) async fn load_candidate_with_geodata(
    data_dir: &Path,
    candidate: &Path,
    bundled_dirs: &[PathBuf],
) -> crate::error::AppResult<()> {
    crate::geodata::ensure_for_candidate(data_dir, candidate, bundled_dirs).await?;
    match mihomo::api_put(
        "/configs?force=true",
        json!({ "path": mihomo_path_string(candidate) }),
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(error) if crate::geodata::is_geodata_error(&error) => {
            let replacement =
                crate::geodata::replace_after_validation_failure(data_dir, candidate, bundled_dirs)
                    .await
                    .map_err(|repair| {
                        format!(
                    "Mihomo 配置校验失败（{}），geodata 修复失败：{repair}；原错误：{error}",
                    crate::geodata::validation_category(&error)
                )
                    })?;
            match mihomo::api_put(
                "/configs?force=true",
                json!({ "path": mihomo_path_string(candidate) }),
            )
            .await
            {
                Ok(_) => Ok(()),
                Err(retry_error) => {
                    let restore_error = replacement.restore().err();
                    Err((match restore_error {
                        Some(restore_error) => format!(
                            "Mihomo 配置校验失败（{}），已保留当前配置；geodata 回滚失败：{restore_error}；重试错误：{retry_error}",
                            crate::geodata::validation_category(&retry_error)
                        ),
                        None => format!(
                            "Mihomo 配置校验失败（{}），已保留当前配置；重试错误：{retry_error}",
                            crate::geodata::validation_category(&retry_error)
                        ),
                    }).into())
                }
            }
        }
        Err(error) => Err((error).into()),
    }
}

pub(crate) fn override_path_at(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(OVERRIDE_FILE)
}

pub(crate) fn runtime_override_path_at(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(RUNTIME_OVERRIDE_FILE)
}

pub(crate) fn active_base_path_at(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(ACTIVE_BASE_FILE)
}

pub(crate) fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn runtime_value_descriptor(value: Option<&Value>) -> RuntimeValueDescriptor {
    let (present, value_type, item_count) = match value {
        None => (false, "missing", None),
        Some(Value::Null) => (true, "null", None),
        Some(Value::Bool(_)) => (true, "boolean", None),
        Some(Value::Number(_)) => (true, "number", None),
        Some(Value::String(_)) => (true, "string", None),
        Some(Value::Sequence(items)) => (true, "sequence", Some(items.len())),
        Some(Value::Mapping(items)) => (true, "mapping", Some(items.len())),
        Some(Value::Tagged(_)) => (true, "tagged", None),
    };
    RuntimeValueDescriptor {
        present,
        value_type,
        item_count,
    }
}

pub(crate) fn runtime_section<'a>(root: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    root.and_then(Value::as_mapping)
        .and_then(|mapping| mapping_value(mapping, key))
}

pub(crate) fn runtime_section_diff(
    last_known_good: Option<&Value>,
    candidate: Option<&Value>,
    key: &str,
) -> RuntimeSectionDiff {
    let last_known_good = runtime_section(last_known_good, key);
    let candidate = runtime_section(candidate, key);
    RuntimeSectionDiff {
        last_known_good: runtime_value_descriptor(last_known_good),
        candidate: runtime_value_descriptor(candidate),
        unchanged: last_known_good == candidate,
    }
}

pub(crate) fn tun_enable(root: Option<&Value>) -> Option<bool> {
    runtime_section(root, "tun")
        .and_then(Value::as_mapping)
        .and_then(|mapping| mapping_value(mapping, "enable"))
        .and_then(Value::as_bool)
}

pub(crate) fn safe_diagnostic_stage(stage: &str) -> String {
    match stage {
        "local-validation"
        | "controller-reload"
        | "controller-communication"
        | "read-back-verification" => stage.to_string(),
        "controller-read-back" => "read-back-verification".to_string(),
        _ => "unknown".to_string(),
    }
}

pub(crate) fn sanitize_diagnostic_error(error: &str) -> String {
    crate::mihomo::logs::redact_controller_response(error)
}

pub(crate) fn failed_runtime_summary(
    last_known_good_yaml: Option<&str>,
    candidate_yaml: &str,
    stage: &str,
    error: &str,
) -> FailedRuntimeSummary {
    let last_known_good =
        last_known_good_yaml.and_then(|yaml| serde_yaml::from_str::<Value>(yaml).ok());
    let candidate = serde_yaml::from_str::<Value>(candidate_yaml).ok();
    let mut sections = std::collections::BTreeMap::new();
    for key in [
        "tun",
        "dns",
        "rules",
        "proxies",
        "proxy-groups",
        "proxy-providers",
        "interface-name",
        "routing-mark",
        "listeners",
        "mixed-port",
        "external-controller",
    ] {
        sections.insert(
            key,
            runtime_section_diff(last_known_good.as_ref(), candidate.as_ref(), key),
        );
    }
    let last_known_good_secret = runtime_section(last_known_good.as_ref(), "secret");
    let candidate_secret = runtime_section(candidate.as_ref(), "secret");
    FailedRuntimeSummary {
        schema_version: 1,
        stage: safe_diagnostic_stage(stage),
        error: sanitize_diagnostic_error(error),
        last_known_good_present: last_known_good_yaml.is_some(),
        last_known_good_yaml_valid: last_known_good.is_some(),
        candidate_yaml_valid: candidate.is_some(),
        sections,
        tun_enable: RuntimeBooleanDiff {
            last_known_good: tun_enable(last_known_good.as_ref()),
            candidate: tun_enable(candidate.as_ref()),
        },
        secret: RuntimeSensitiveFieldDiff {
            last_known_good_present: last_known_good_secret.is_some(),
            candidate_present: candidate_secret.is_some(),
            unchanged: last_known_good_secret == candidate_secret,
        },
    }
}

pub(crate) fn preserve_failed_runtime_diagnostics_at(
    data_dir: &Path,
    candidate_yaml: &str,
    stage: &str,
    error: &str,
) -> crate::error::AppResult<()> {
    let diagnostics_dir = data_dir.join(RUNTIME_FAILURE_DIAGNOSTICS_DIR);
    fs::create_dir_all(&diagnostics_dir)
        .map_err(|error| format!("创建 Runtime 诊断目录失败：{error}"))?;
    ensure_not_reparse(&diagnostics_dir)?;
    let artifact_dir = diagnostics_dir.join(LAST_RUNTIME_FAILURE_DIR);
    fs::create_dir_all(&artifact_dir)
        .map_err(|error| format!("创建 Runtime 失败诊断目录失败：{error}"))?;
    ensure_not_reparse(&artifact_dir)?;

    let candidate_path = artifact_dir.join("candidate.yaml");
    write_atomic(&candidate_path, candidate_yaml.as_bytes())?;

    let last_known_good_yaml =
        read_text_file_at(&config_path_at(data_dir), "读取 Last Known Good Runtime")?;
    if let Some(yaml) = last_known_good_yaml.as_deref() {
        write_atomic(&artifact_dir.join("last-known-good.yaml"), yaml.as_bytes())?;
    } else {
        remove_file(
            &artifact_dir.join("last-known-good.yaml"),
            "清理旧 Last Known Good Runtime 诊断",
        )?;
    }
    let summary = failed_runtime_summary(
        last_known_good_yaml.as_deref(),
        candidate_yaml,
        stage,
        error,
    );
    let summary_json = serde_json::to_vec_pretty(&summary)
        .map_err(|error| format!("生成 Runtime 失败诊断摘要失败：{error}"))?;
    write_atomic(&artifact_dir.join("summary.json"), &summary_json)
}

/// Lowercase hex encoding with a single pre-sized allocation. Shared by the
/// random token / temp-file suffix generators that previously formatted each
/// byte into its own `String`.
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}
