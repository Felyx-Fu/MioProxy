use std::path::Path;

use serde::Serialize;
use tauri::{AppHandle, Manager};
use winreg::{enums::HKEY_CURRENT_USER, RegKey};

const RUN_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "MioProxy";
const MINIMIZED_FLAG: &str = "--minimized";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupSettings {
    pub enabled: bool,
    pub start_minimized: bool,
}

fn run_key() -> crate::error::AppResult<RegKey> {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(RUN_PATH, winreg::enums::KEY_READ | winreg::enums::KEY_WRITE)
        .map_err(|e| crate::error::AppError::from(format!("读取 Windows 启动项失败：{e}")))
}

fn format_command_line(executable: &Path, start_minimized: bool) -> String {
    let suffix = if start_minimized { " --minimized" } else { "" };
    format!("\"{}\"{suffix}", executable.display())
}

fn command_line(start_minimized: bool) -> crate::error::AppResult<String> {
    let executable = std::env::current_exe().map_err(|e| format!("读取 MioProxy 路径失败：{e}"))?;
    Ok(format_command_line(&executable, start_minimized))
}

fn args_request_minimized<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .any(|argument| argument.as_ref() == MINIMIZED_FLAG)
}

pub fn should_start_minimized() -> bool {
    args_request_minimized(std::env::args())
}

pub fn apply_start_minimized(app: &AppHandle) {
    if should_start_minimized() {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.set_skip_taskbar(true);
            let _ = window.hide();
        }
    }
}

/// Interprets the raw Run-key command. A whitespace-only value counts as
/// disabled, and only a standalone `--minimized` argument counts as
/// minimized (a path merely containing that text does not).
fn parse_status(command: Option<&str>) -> StartupSettings {
    let command = command.unwrap_or_default();
    StartupSettings {
        enabled: !command.trim().is_empty(),
        start_minimized: command
            .split_whitespace()
            .any(|argument| argument == MINIMIZED_FLAG),
    }
}

pub fn status() -> crate::error::AppResult<StartupSettings> {
    let key = run_key()?;
    let command: Option<String> = key.get_value(RUN_VALUE).ok();
    Ok(parse_status(command.as_deref()))
}

pub fn set_enabled(
    enabled: bool,
    start_minimized: bool,
) -> crate::error::AppResult<StartupSettings> {
    let key = run_key()?;
    if enabled {
        key.set_value(RUN_VALUE, &command_line(start_minimized)?)
            .map_err(|e| format!("写入 Windows 启动项失败：{e}"))?;
    } else if let Err(error) = key.delete_value(RUN_VALUE) {
        // A missing value already means "disabled"; anything else is a real
        // failure the caller should see instead of a stale enabled status.
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err((format!("删除 Windows 启动项失败：{error}")).into());
        }
    }
    status()
}

#[tauri::command]
pub fn startup_status() -> Result<StartupSettings, crate::error::AppError> {
    status().map_err(crate::error::AppError::permission)
}

#[tauri::command]
pub fn startup_set(
    enabled: bool,
    start_minimized: bool,
) -> Result<StartupSettings, crate::error::AppError> {
    set_enabled(enabled, start_minimized).map_err(crate::error::AppError::permission)
}

#[cfg(test)]
mod tests {
    use super::{args_request_minimized, format_command_line, parse_status};
    use std::path::Path;

    #[test]
    fn command_line_quotes_the_executable_and_appends_the_flag() {
        let executable = Path::new(r"C:\Program Files\MioProxy\MioProxy.exe");
        assert_eq!(
            format_command_line(executable, false),
            r#""C:\Program Files\MioProxy\MioProxy.exe""#
        );
        assert_eq!(
            format_command_line(executable, true),
            r#""C:\Program Files\MioProxy\MioProxy.exe" --minimized"#
        );
    }

    #[test]
    fn formatted_command_line_round_trips_through_parse_status() {
        let executable = Path::new(r"C:\Program Files\MioProxy\MioProxy.exe");
        let minimized = parse_status(Some(&format_command_line(executable, true)));
        assert!(minimized.enabled);
        assert!(minimized.start_minimized);
        let normal = parse_status(Some(&format_command_line(executable, false)));
        assert!(normal.enabled);
        assert!(!normal.start_minimized);
    }

    #[test]
    fn missing_or_blank_run_value_is_disabled() {
        for command in [None, Some(""), Some("   "), Some("\t\r\n")] {
            let status = parse_status(command);
            assert!(!status.enabled, "command: {command:?}");
            assert!(!status.start_minimized, "command: {command:?}");
        }
    }

    #[test]
    fn minimized_requires_a_standalone_flag_argument() {
        // The flag text inside a quoted path or as part of another argument
        // must not be mistaken for the real flag.
        let in_path = parse_status(Some(r#""C:\--minimized\MioProxy.exe""#));
        assert!(in_path.enabled);
        assert!(!in_path.start_minimized);
        let suffixed = parse_status(Some(r#""C:\MioProxy.exe" --minimized-extra"#));
        assert!(!suffixed.start_minimized);
        let standalone = parse_status(Some(r#""C:\MioProxy.exe" --other --minimized"#));
        assert!(standalone.start_minimized);
    }

    #[test]
    fn minimized_flag_detection_matches_exact_arguments_only() {
        assert!(args_request_minimized(["MioProxy.exe", "--minimized"]));
        assert!(!args_request_minimized(["MioProxy.exe"]));
        assert!(!args_request_minimized([
            "MioProxy.exe",
            "--minimized=true"
        ]));
        assert!(!args_request_minimized(Vec::<&str>::new()));
    }
}
