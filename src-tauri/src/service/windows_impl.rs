//! Windows service implementation, split by responsibility:
//! `client` (named-pipe IPC client and GUI-side requests), `lifecycle`
//! (SCM start/stop and update handoff), `state` (persisted TUN/core state
//! and recovery policy), `runtime`/`runtime_core`/`runtime_tun` (the
//! service-side `ServiceRuntime`), and `server` (named-pipe server/daemon).

#[allow(unused_imports)]
use super::{
    token_path, AppHandle, Manager, ServiceCommand, ServiceConnectionStatus,
    ServiceProjectionState, ServiceRequest, ServiceResponse, ServiceStatusData,
    UpdateServiceStatus, Value, CORE_CONTROLLER_GRACE_SECS, CORE_RECOVERY_ERROR_MAX_CHARS,
    CORE_RECOVERY_FAILURE_WINDOW_SECS, CORE_RECOVERY_HEALTHY_RESET_SECS,
    CORE_RECOVERY_MAX_FAILURES, CORE_RECOVERY_RETRY_DELAYS_SECS, CORE_RECOVERY_STATE_FILE,
    CORE_RECOVERY_STATE_FORMAT_VERSION, CORE_START_MAX_CANDIDATES, CORE_STATE_FILE,
    CORE_STATE_FORMAT_VERSION, PIPE_NAME, SERVICE_CORE_OWNER_FILE, SERVICE_NAME,
    SERVICE_PROTOCOL_VERSION, SERVICE_VERSION, TOKEN_FILE, USER_SID_FILE,
};
use crate::reconciliation::ServiceConnectivity;
use crate::{
    config::{self, write_atomic},
    mihomo, outbound,
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
#[cfg(not(test))]
use std::os::windows::io::AsRawHandle;
use std::{
    fs,
    io::{self},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions},
    sync::{watch, Mutex as AsyncMutex},
};
use windows_service::{
    service::{ServiceAccess, ServiceExitCode, ServiceState},
    service_manager::{ServiceManager, ServiceManagerAccess},
};
#[cfg(not(test))]
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        GetTokenInformation, TokenUser, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    },
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        },
    },
};

mod client;
mod lifecycle;
mod runtime;
mod runtime_core;
mod runtime_tun;
mod server;
mod state;
#[cfg(test)]
mod tests;

pub use self::client::{ensure_install_token, ensure_install_user_sid};
pub use self::server::{port_diagnostics, run_service_console, run_service_daemon};
#[allow(unused_imports)]
pub(crate) use self::{client::*, lifecycle::*, runtime::*, server::*, state::*};
