//! Structured application errors crossing the Tauri command boundary.
//!
//! Internal modules historically return `Result<_, String>`; those strings are
//! converted here so the frontend always receives `{ code, message }` and can
//! classify by `code` instead of matching message text. The original message
//! is preserved verbatim for logs and diagnostics. New code should construct
//! the explicit variant (e.g. [`AppError::subscription`]) instead of relying
//! on the legacy string classification in `From<String>`.

use serde::ser::{SerializeMap, Serializer};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppError {
    /// User configuration, override YAML, DNS or profile config problems.
    Config(String),
    /// HTTP/download/controller-request failures.
    Network(String),
    /// Mihomo core process lifecycle or controller state problems.
    Core(String),
    /// Administrator rights or OS permission failures.
    Permission(String),
    /// Subscription download/parse/apply problems.
    Subscription(String),
    /// MioProxy Windows Service / IPC problems.
    Service(String),
    /// App or core update problems.
    Update(String),
    /// Filesystem IO problems.
    Io(String),
    /// Anything not classified above.
    Internal(String),
}

impl AppError {
    pub fn config(message: impl Into<String>) -> Self {
        Self::Config(message.into())
    }
    pub fn network(message: impl Into<String>) -> Self {
        Self::Network(message.into())
    }
    pub fn core(message: impl Into<String>) -> Self {
        Self::Core(message.into())
    }
    pub fn permission(message: impl Into<String>) -> Self {
        Self::Permission(message.into())
    }
    pub fn subscription(message: impl Into<String>) -> Self {
        Self::Subscription(message.into())
    }
    pub fn service(message: impl Into<String>) -> Self {
        Self::Service(message.into())
    }
    pub fn update(message: impl Into<String>) -> Self {
        Self::Update(message.into())
    }
    pub fn io(message: impl Into<String>) -> Self {
        Self::Io(message.into())
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }

    /// Stable machine-readable category code sent to the frontend.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Config(_) => "config",
            Self::Network(_) => "network",
            Self::Core(_) => "core",
            Self::Permission(_) => "permission",
            Self::Subscription(_) => "subscription",
            Self::Service(_) => "service",
            Self::Update(_) => "update",
            Self::Io(_) => "io",
            Self::Internal(_) => "internal",
        }
    }

    /// Original detailed message, preserved for logs/diagnostics.
    pub fn message(&self) -> &str {
        match self {
            Self::Config(m)
            | Self::Network(m)
            | Self::Core(m)
            | Self::Permission(m)
            | Self::Subscription(m)
            | Self::Service(m)
            | Self::Update(m)
            | Self::Io(m)
            | Self::Internal(m) => m,
        }
    }

    /// Classify a legacy string error. Transitional: explicit constructors
    /// at the error site are preferred as modules migrate.
    pub fn classify(message: String) -> Self {
        let lower = message.to_lowercase();
        let has = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
        if has(&[
            "mioproxy service",
            "named pipe",
            "命名管道",
            "服务端身份",
            "ipc",
        ]) {
            Self::Service(message)
        } else if has(&[
            "permission denied",
            "access is denied",
            "administrator",
            "管理员",
            "权限不足",
            "需要管理员",
            "os error 5",
        ]) {
            Self::Permission(message)
        } else if has(&["订阅", "subscription", "profile 下载", "节点解析"]) {
            Self::Subscription(message)
        } else if has(&["更新", "updater", "update check", "下载更新"]) {
            Self::Update(message)
        } else if has(&["配置", "yaml", "override", "dns 设置", "config"]) {
            Self::Config(message)
        } else if has(&["mihomo", "内核", "controller", "核心进程"]) {
            Self::Core(message)
        } else if has(&[
            "http",
            "download",
            "下载失败",
            "连接超时",
            "timed out",
            "dns 解析",
            "network",
        ]) {
            Self::Network(message)
        } else if has(&[
            "os error",
            "no such file",
            "文件不存在",
            "读取文件",
            "写入文件",
        ]) {
            Self::Io(message)
        } else {
            Self::Internal(message)
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for AppError {}

/// Lets existing `&str`-taking helpers (diagnostics notes, classifiers)
/// accept `&AppError` without churn at every call site.
impl AsRef<str> for AppError {
    fn as_ref(&self) -> &str {
        self.message()
    }
}

impl std::ops::Deref for AppError {
    type Target = str;
    fn deref(&self) -> &str {
        self.message()
    }
}

impl From<String> for AppError {
    fn from(message: String) -> Self {
        Self::classify(message)
    }
}

impl From<&str> for AppError {
    fn from(message: &str) -> Self {
        Self::classify(message.to_string())
    }
}

/// Transitional bridge while internal modules migrate off `Result<_, String>`
/// in batches: not-yet-migrated callers can still `?` an `AppResult`.
/// Removed once the last internal String signature is migrated.
impl From<AppError> for String {
    fn from(error: AppError) -> Self {
        error.message().to_string()
    }
}

impl From<std::io::Error> for AppError {
    fn from(error: std::io::Error) -> Self {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            Self::Permission(error.to_string())
        } else {
            Self::Io(error.to_string())
        }
    }
}

impl serde::Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("code", self.code())?;
        map.serialize_entry("message", self.message())?;
        map.end()
    }
}

pub type AppResult<T> = Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_code_and_message() {
        let value = serde_json::to_value(AppError::subscription("订阅下载失败")).unwrap();
        assert_eq!(value["code"], "subscription");
        assert_eq!(value["message"], "订阅下载失败");
    }

    #[test]
    fn classify_legacy_strings() {
        assert_eq!(
            AppError::classify("MioProxy Service IPC 失败".into()).code(),
            "service"
        );
        assert_eq!(
            AppError::classify("需要管理员权限".into()).code(),
            "permission"
        );
        assert_eq!(
            AppError::classify("订阅节点解析失败".into()).code(),
            "subscription"
        );
        assert_eq!(AppError::classify("配置 YAML 无效".into()).code(), "config");
        assert_eq!(
            AppError::classify("mihomo 内核未运行".into()).code(),
            "core"
        );
        assert_eq!(
            AppError::classify("something else".into()).code(),
            "internal"
        );
    }

    #[test]
    fn display_preserves_original_message() {
        let error = AppError::network("HTTP 502 from provider");
        assert_eq!(error.to_string(), "HTTP 502 from provider");
        assert_eq!(error.message(), "HTTP 502 from provider");
    }

    #[test]
    fn io_permission_denied_maps_to_permission() {
        let error = AppError::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(error.code(), "permission");
    }
}
