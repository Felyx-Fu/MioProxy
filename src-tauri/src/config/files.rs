use super::*;

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> crate::error::AppResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        ensure_not_reparse(parent)?;
    }
    ensure_not_reparse(path)?;

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("无法生成临时文件名：{}", path.display()))?;
    let parent = path
        .parent()
        .ok_or_else(|| format!("无法确定临时文件目录：{}", path.display()))?;
    let mut temp = None;
    for _ in 0..8 {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|e| format!("生成临时文件名失败：{e}"))?;
        let suffix = hex_encode(&random);
        let candidate = parent.join(format!(".{file_name}.{suffix}.tmp"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                let result = file
                    .write_all(bytes)
                    .and_then(|_| file.flush())
                    .and_then(|_| file.sync_all());
                if let Err(error) = result {
                    drop(file);
                    let _ = fs::remove_file(&candidate);
                    return Err((error.to_string()).into());
                }
                if let Err(error) = ensure_not_reparse(&candidate) {
                    drop(file);
                    let _ = fs::remove_file(&candidate);
                    return Err(error);
                }
                temp = Some(candidate);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err((error.to_string()).into()),
        }
    }
    let temp =
        temp.ok_or_else(|| crate::error::AppError::from("无法创建唯一临时文件".to_string()))?;
    if let Err(error) = replace_file(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

#[cfg(windows)]
pub(crate) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

#[cfg(windows)]
pub(crate) fn ensure_not_reparse(path: &Path) -> crate::error::AppResult<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err((error.to_string()).into()),
    };
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err((format!("拒绝写入 Reparse Point 路径：{}", path.display())).into());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn ensure_not_reparse(_path: &Path) -> crate::error::AppResult<()> {
    Ok(())
}

pub(crate) fn read_text_file_at(
    path: &Path,
    label: &str,
) -> crate::error::AppResult<Option<String>> {
    #[cfg(not(windows))]
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() {
            return Err((format!("拒绝读取 Reparse Point 路径：{}", path.display())).into());
        }
    }

    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err((format!("{label}失败：{error}")).into()),
    };
    #[cfg(windows)]
    {
        let metadata = file
            .metadata()
            .map_err(|e| format!("检查 {label} 路径失败：{e}"))?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err((format!("拒绝读取 Reparse Point 路径：{}", path.display())).into());
        }
    }
    let mut content = String::new();
    file.read_to_string(&mut content)
        .map_err(|e| format!("{label}失败：{e}"))?;
    Ok(Some(content))
}

pub(crate) fn read_binary_file_at(
    path: &Path,
    label: &str,
) -> crate::error::AppResult<Option<Vec<u8>>> {
    ensure_not_reparse(path)?;
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err((format!("{label}失败：{error}")).into()),
    }
}

pub(crate) fn remove_file(path: &Path, label: &str) -> crate::error::AppResult<()> {
    if let Some(parent) = path.parent() {
        ensure_not_reparse(parent)?;
    }
    ensure_not_reparse(path)?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err((format!("{label}失败：{error}")).into()),
    }
}

#[cfg(windows)]
pub(crate) fn replace_file(temp: &Path, path: &Path) -> crate::error::AppResult<()> {
    let source = temp
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let target = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let moved = unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        return Err((io::Error::last_os_error().to_string()).into());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn replace_file(temp: &Path, path: &Path) -> crate::error::AppResult<()> {
    fs::rename(temp, path).map_err(|e| e.to_string())
}

pub(crate) fn empty_mapping() -> Value {
    Value::Mapping(Mapping::new())
}

pub(crate) fn read_override_value_at(data_dir: &Path) -> crate::error::AppResult<(Value, String)> {
    let path = override_path_at(data_dir);
    let Some(content) = read_text_file_at(&path, "读取本地 Override")? else {
        return Ok((empty_mapping(), String::new()));
    };
    if content.trim().is_empty() {
        return Ok((empty_mapping(), content));
    }
    let value = serde_yaml::from_str::<Value>(&content)
        .map_err(|e| format!("本地 Override YAML 无效：{e}"))?;
    if !value.is_mapping() {
        return Err(("本地 Override 根节点必须是 YAML 对象".to_string()).into());
    }
    Ok((value, content))
}

pub(crate) fn read_runtime_override_value_at(data_dir: &Path) -> crate::error::AppResult<Value> {
    let path = runtime_override_path_at(data_dir);
    let Some(content) = read_text_file_at(&path, "读取 Runtime Override")? else {
        return Ok(empty_mapping());
    };
    if content.trim().is_empty() {
        return Ok(empty_mapping());
    }
    let value = serde_yaml::from_str::<Value>(&content)
        .map_err(|e| format!("Runtime Override YAML 无效：{e}"))?;
    let Some(map) = value.as_mapping() else {
        return Err(("Runtime Override 根节点必须是 YAML 对象".to_string()).into());
    };
    if map
        .keys()
        .any(|key| !matches!(key.as_str(), Some("tun") | Some("dns")))
    {
        return Err(
            ("Runtime Override 只能包含 MioProxy 管理的 tun 或 dns 字段".to_string()).into(),
        );
    }
    Ok(value)
}

pub(crate) fn read_override_value(app: &AppHandle) -> crate::error::AppResult<(Value, String)> {
    read_override_value_at(&app_data_dir(app)?)
}

pub(crate) fn merge_values(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Mapping(base_map), Value::Mapping(overlay_map)) => {
            for (key, value) in overlay_map {
                if let Some(existing) = base_map.get_mut(&key) {
                    merge_values(existing, value);
                } else {
                    base_map.insert(key, value);
                }
            }
        }
        (base, overlay) => *base = overlay,
    }
}

pub(crate) fn value_key(value: &str) -> Value {
    Value::String(value.to_string())
}

pub(crate) fn mapping_value<'a>(map: &'a Mapping, key: &str) -> Option<&'a Value> {
    map.get(value_key(key))
}

pub(crate) fn mapping_value_mut<'a>(map: &'a mut Mapping, key: &str) -> Option<&'a mut Value> {
    map.get_mut(value_key(key))
}

pub(crate) fn configured_port(map: &Mapping, key: &str) -> Option<u16> {
    mapping_value(map, key)
        .and_then(Value::as_i64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
}
