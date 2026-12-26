use std::{
    fs,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
use std::os::windows::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
};

#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

#[cfg(windows)]
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};

use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_yaml::{Mapping, Value};
use tauri::{AppHandle, Manager};

use crate::{mihomo, outbound, profiles};

pub(crate) const OVERRIDE_FILE: &str = "local-override.yaml";
pub(crate) const RUNTIME_OVERRIDE_FILE: &str = "runtime-override.yaml";
pub(crate) const ACTIVE_BASE_FILE: &str = "active-profile-base.yaml";
pub(crate) const CANDIDATE_FILE: &str = "config.candidate.yaml";
pub(crate) const RUNTIME_LISTENER_FILE: &str = "runtime-listener-state.json";
pub(crate) const ACTIVE_PROFILE_FILE: &str = "active-profile.json";
pub(crate) const RUNTIME_FAILURE_DIAGNOSTICS_DIR: &str = "diagnostics";
pub(crate) const LAST_RUNTIME_FAILURE_DIR: &str = "last-runtime-reload-failure";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ListenerOwner {
    MioProxyManaged,
    External,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TcpListenerDiagnostic {
    pub address_family: String,
    pub local_address: String,
    pub local_port: u16,
    pub state: String,
    pub owning_pid: Option<u32>,
    pub owner: ListenerOwner,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverrideSnapshot {
    pub content: String,
    pub path: String,
    pub has_content: bool,
    pub updated_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigPreview {
    pub profile_id: String,
    pub profile_name: String,
    pub yaml: String,
    pub override_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigApplyResult {
    pub profile_id: String,
    pub profile_name: String,
    pub path: String,
    pub controller_validated: bool,
    pub override_active: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnsSettings {
    pub enabled: bool,
    pub enhanced_mode: String,
    pub default_nameserver: Vec<String>,
    pub nameserver: Vec<String>,
    pub fallback: Vec<String>,
    pub fake_ip_filter_mode: String,
    pub fake_ip_filter: Vec<String>,
}

pub(crate) struct BuiltConfig {
    pub profile: profiles::Profile,
    pub base_value: Value,
    pub value: Value,
    pub override_active: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuntimeValueDescriptor {
    pub(crate) present: bool,
    pub(crate) value_type: &'static str,
    pub(crate) item_count: Option<usize>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuntimeSectionDiff {
    pub(crate) last_known_good: RuntimeValueDescriptor,
    pub(crate) candidate: RuntimeValueDescriptor,
    pub(crate) unchanged: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuntimeBooleanDiff {
    pub(crate) last_known_good: Option<bool>,
    pub(crate) candidate: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuntimeSensitiveFieldDiff {
    pub(crate) last_known_good_present: bool,
    pub(crate) candidate_present: bool,
    pub(crate) unchanged: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FailedRuntimeSummary {
    pub(crate) schema_version: u8,
    pub(crate) stage: String,
    pub(crate) error: String,
    pub(crate) last_known_good_present: bool,
    pub(crate) last_known_good_yaml_valid: bool,
    pub(crate) candidate_yaml_valid: bool,
    pub(crate) sections: std::collections::BTreeMap<&'static str, RuntimeSectionDiff>,
    pub(crate) tun_enable: RuntimeBooleanDiff,
    pub(crate) secret: RuntimeSensitiveFieldDiff,
}

mod build;
mod commands;
mod diagnostics;
mod files;
mod listeners;
mod runtime;
#[cfg(test)]
mod tests;

pub use self::commands::{
    apply_profile, config_apply, config_preview, dns_get, dns_set, override_get, override_set,
};
#[allow(unused_imports)]
pub(crate) use self::{build::*, commands::*, diagnostics::*, files::*, listeners::*, runtime::*};
