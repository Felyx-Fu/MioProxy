use super::*;
use std::{
    fs,
    time::{SystemTime, UNIX_EPOCH},
};
fn recovery_test_dir(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "mioproxy-service-core-recovery-{label}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}
#[test]
fn core_recovery_uses_bounded_backoff_then_suspends() {
    let mut state = CoreRecoveryState::default();
    state.record_failure(100, "first failure");
    assert_eq!(state.failure_count, 1);
    assert_eq!(state.next_retry_at, Some(115));
    assert_eq!(state.mode(114), CoreRecoveryMode::BackingOff);
    assert_eq!(state.retry_remaining_secs(114), Some(1));
    assert!(core_recovery_message(&state, 114)
        .unwrap()
        .contains("约 1 秒后重试"));
    assert_eq!(state.mode(115), CoreRecoveryMode::Active);
    state.record_failure(115, "second failure");
    assert_eq!(state.failure_count, 2);
    assert_eq!(state.next_retry_at, Some(145));
    state.record_failure(145, "third failure");
    assert_eq!(state.failure_count, 3);
    assert_eq!(state.next_retry_at, Some(205));
    state.record_failure(205, "fourth failure");
    assert_eq!(state.failure_count, CORE_RECOVERY_MAX_FAILURES);
    assert_eq!(state.mode(205), CoreRecoveryMode::Suspended);
    assert!(!state.can_attempt(205));
    assert_eq!(state.next_retry_at, None);
    assert!(core_recovery_message(&state, 205)
        .unwrap()
        .contains("自动恢复已暂停，请手动重试"));
}
#[test]
fn core_recovery_budget_accounts_for_internal_start_candidates() {
    assert_eq!(CORE_RECOVERY_MAX_FAILURES * CORE_START_MAX_CANDIDATES, 16);
}
#[test]
fn core_recovery_explicit_retry_or_stop_resets_a_suspended_policy() {
    let mut state = CoreRecoveryState::default();
    for (now, error) in [(100, "one"), (115, "two"), (145, "three"), (205, "four")] {
        state.record_failure(now, error);
    }
    assert_eq!(state.mode(205), CoreRecoveryMode::Suspended);
    state.reset();
    assert_eq!(state, CoreRecoveryState::default());
    assert_eq!(state.mode(205), CoreRecoveryMode::Active);
    assert!(state.can_attempt(205));
    assert_eq!(core_recovery_message(&state, 205), None);
}
#[test]
fn controller_grace_is_bounded_without_touching_recovery_policy() {
    let mut grace = ControllerGraceState::default();
    let recovery = CoreRecoveryState::default();
    assert_eq!(
        grace.observe_unavailable(100, 42),
        ControllerGraceDecision::Started
    );
    assert_eq!(recovery, CoreRecoveryState::default());
    assert_eq!(
        grace.observe_unavailable(120, 42),
        ControllerGraceDecision::Waiting { remaining_secs: 16 }
    );
    assert_eq!(
        grace.observe_unavailable(136, 42),
        ControllerGraceDecision::Expired
    );
    assert_eq!(recovery.failure_count, 0);
}
#[test]
fn controller_grace_requires_live_owned_process_and_transient_failure() {
    assert!(controller_grace_eligible(
        true,
        true,
        mihomo::CoreReadiness::ControllerUnavailable
    ));
    assert!(!controller_grace_eligible(
        false,
        true,
        mihomo::CoreReadiness::ControllerUnavailable
    ));
    assert!(!controller_grace_eligible(
        true,
        false,
        mihomo::CoreReadiness::ControllerUnavailable
    ));
    assert!(!controller_grace_eligible(
        true,
        true,
        mihomo::CoreReadiness::ListenerExternal
    ));
    assert!(!controller_grace_eligible(
        true,
        true,
        mihomo::CoreReadiness::ControllerRejected
    ));
    assert!(!controller_grace_eligible(
        true,
        true,
        mihomo::CoreReadiness::ControllerInvalid
    ));
    assert!(!controller_grace_eligible(
        true,
        true,
        mihomo::CoreReadiness::ListenerMissing
    ));
    assert!(!controller_grace_eligible(
        true,
        true,
        mihomo::CoreReadiness::ControllerExternal
    ));
}
#[test]
fn controller_grace_reset_supports_explicit_stop_and_retry() {
    let mut grace = ControllerGraceState::default();
    assert_eq!(
        grace.observe_unavailable(100, 42),
        ControllerGraceDecision::Started
    );
    grace.reset();
    assert_eq!(
        grace.observe_unavailable(101, 42),
        ControllerGraceDecision::Started
    );
    assert_eq!(grace.managed_pid, Some(42));
    assert_eq!(grace.started_at, Some(101));
    assert_eq!(
        grace.observe_unavailable(102, 43),
        ControllerGraceDecision::Started
    );
    assert_eq!(grace.managed_pid, Some(43));
    assert_eq!(grace.started_at, Some(102));
}
#[test]
fn core_recovery_resets_only_after_sustained_ready() {
    let mut state = CoreRecoveryState::default();
    state.record_failure(100, "startup failure");
    assert!(state.mark_ready(110));
    assert_eq!(state.failure_count, 1);
    assert_eq!(state.healthy_since, Some(110));
    assert_eq!(state.next_retry_at, None);
    assert_eq!(core_recovery_message(&state, 120), None);
    assert!(!state.mark_ready(169));
    assert_eq!(state.failure_count, 1);
    assert!(state.mark_ready(170));
    assert_eq!(state, CoreRecoveryState::default());
}
#[test]
fn core_recovery_failure_window_expires_during_runtime() {
    let mut state = CoreRecoveryState::default();
    state.record_failure(100, "old failure");
    assert!(state.expired(100 + CORE_RECOVERY_FAILURE_WINDOW_SECS));
    state.record_failure(
        100 + CORE_RECOVERY_FAILURE_WINDOW_SECS,
        "new failure after window",
    );
    assert_eq!(state.failure_count, 1);
    assert_eq!(
        state.next_retry_at,
        Some(115 + CORE_RECOVERY_FAILURE_WINDOW_SECS)
    );
    assert_eq!(
        state.last_error.as_deref(),
        Some("new failure after window")
    );
}
#[test]
fn core_recovery_persistence_is_versioned_and_resets_invalid_state() {
    let data_dir = recovery_test_dir("persistence");
    fs::create_dir_all(&data_dir).unwrap();
    let mut state = CoreRecoveryState::default();
    state.record_failure(100, "persisted failure");
    persist_core_recovery_state(&data_dir, &state).unwrap();
    let persisted = serde_json::from_slice::<PersistedCoreRecoveryState>(
        &fs::read(data_dir.join(CORE_RECOVERY_STATE_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(persisted.format_version, CORE_RECOVERY_STATE_FORMAT_VERSION);
    let (loaded, should_clear) = read_core_recovery_state(&data_dir, 100).unwrap();
    assert!(!should_clear);
    assert_eq!(loaded, state);
    let (expired, should_clear) =
        read_core_recovery_state(&data_dir, 100 + CORE_RECOVERY_FAILURE_WINDOW_SECS).unwrap();
    assert!(should_clear);
    assert_eq!(expired, CoreRecoveryState::default());
    persist_core_recovery_state(&data_dir, &CoreRecoveryState::default()).unwrap();
    assert!(!data_dir.join(CORE_RECOVERY_STATE_FILE).exists());
    fs::write(data_dir.join(CORE_RECOVERY_STATE_FILE), b"not json").unwrap();
    assert!(read_core_recovery_state(&data_dir, 100).is_err());
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn core_recovery_persistence_normalizes_future_and_oversized_fields() {
    let persisted = PersistedCoreRecoveryState {
        format_version: CORE_RECOVERY_STATE_FORMAT_VERSION,
        failure_count: 1,
        last_failure_at: Some(200),
        next_retry_at: Some(215),
        healthy_since: None,
        suspended: false,
        last_error: Some("x".repeat(CORE_RECOVERY_ERROR_MAX_CHARS + 1)),
    };
    let (state, should_clear) = CoreRecoveryState::from_persisted(persisted, 100);
    assert!(should_clear);
    assert_eq!(state, CoreRecoveryState::default());
    let persisted = PersistedCoreRecoveryState {
        format_version: CORE_RECOVERY_STATE_FORMAT_VERSION,
        failure_count: 1,
        last_failure_at: Some(100),
        next_retry_at: Some(115),
        healthy_since: None,
        suspended: false,
        last_error: Some("x".repeat(CORE_RECOVERY_ERROR_MAX_CHARS + 1)),
    };
    let (state, should_clear) = CoreRecoveryState::from_persisted(persisted, 100);
    assert!(!should_clear);
    assert_eq!(
        state.last_error.as_deref().unwrap().chars().count(),
        CORE_RECOVERY_ERROR_MAX_CHARS
    );
}
#[tokio::test]
async fn core_transition_serializes_recovery_attempts() {
    let data_dir = recovery_test_dir("transition");
    let runtime = std::sync::Arc::new(
        ServiceRuntime::new(data_dir.clone(), PathBuf::from("missing-mihomo.exe")).unwrap(),
    );
    let first = runtime.core_transition.lock().await;
    let waiting_runtime = std::sync::Arc::clone(&runtime);
    let mut waiter = tokio::spawn(async move {
        let _second = waiting_runtime.core_transition.lock().await;
    });
    assert!(tokio::time::timeout(Duration::from_millis(20), &mut waiter)
        .await
        .is_err());
    drop(first);
    tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .unwrap()
        .unwrap();
    drop(runtime);
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn missing_core_state_defaults_to_ready() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-service-core-state-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&data_dir).unwrap();
    assert!(read_desired_core_state(&data_dir).unwrap());
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn migrates_legacy_stopped_core_state_to_ready() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-service-core-state-migration-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(
        data_dir.join(CORE_STATE_FILE),
        r#"{"desiredRunning":false}"#,
    )
    .unwrap();
    assert!(read_desired_core_state(&data_dir).unwrap());
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn migrates_pre_shutdown_fix_stop_state_to_ready() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-service-core-state-v1-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(
        data_dir.join(CORE_STATE_FILE),
        r#"{"formatVersion":1,"desiredRunning":false}"#,
    )
    .unwrap();
    assert!(read_desired_core_state(&data_dir).unwrap());
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn keeps_versioned_advanced_stop_state() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-service-core-state-advanced-stop-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(
        data_dir.join(CORE_STATE_FILE),
        r#"{"formatVersion":2,"desiredRunning":false}"#,
    )
    .unwrap();
    assert!(!read_desired_core_state(&data_dir).unwrap());
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn service_core_owner_is_cleared_only_for_matching_pid() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-service-core-owner-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&data_dir).unwrap();
    persist_service_core_owner(&data_dir, 4242).unwrap();
    assert_eq!(read_persisted_service_core_pid_at(&data_dir), Some(4242));
    clear_service_core_owner_if_matches(&data_dir, 4343).unwrap();
    assert_eq!(read_persisted_service_core_pid_at(&data_dir), Some(4242));
    clear_service_core_owner_if_matches(&data_dir, 4242).unwrap();
    assert_eq!(read_persisted_service_core_pid_at(&data_dir), None);
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn ordinary_ipc_can_fall_back_when_service_transport_is_unavailable() {
    for error in [
        "MioProxy Service IPC 暂时不可用，等待重新连接",
        "MioProxy Service 正在启动，等待 Named Pipe 就绪",
        "MioProxy Service 已运行但 Named Pipe 尚未就绪",
    ] {
        assert!(is_optional_ipc_transport_error(error));
    }
    assert!(!is_optional_ipc_transport_error(
        "MioProxy Service 版本不匹配：GUI=0.9.2，Service=0.9.0"
    ));
    assert!(!is_optional_ipc_transport_error("Service 令牌无效"));
}
#[test]
fn scm_states_project_without_changing_service_state() {
    assert_eq!(project_scm_state(None), ServiceProjectionState::Stopped);
    assert_eq!(
        project_scm_state(Some(ServiceState::Stopped)),
        ServiceProjectionState::Stopped
    );
    assert_eq!(
        project_scm_state(Some(ServiceState::StopPending)),
        ServiceProjectionState::Reconnecting
    );
    assert_eq!(
        project_scm_state(Some(ServiceState::StartPending)),
        ServiceProjectionState::Starting
    );
    assert_eq!(
        project_scm_state(Some(ServiceState::ContinuePending)),
        ServiceProjectionState::Starting
    );
    assert_eq!(
        project_scm_state(Some(ServiceState::Running)),
        ServiceProjectionState::Running
    );
    assert_eq!(
        project_scm_state(Some(ServiceState::PausePending)),
        ServiceProjectionState::Error
    );
    assert_eq!(
        project_scm_state(Some(ServiceState::Paused)),
        ServiceProjectionState::Error
    );
}
#[test]
fn ipc_errors_distinguish_reconnects_from_terminal_errors() {
    assert_eq!(
        scm_connectivity(Some(ServiceState::StartPending)),
        ServiceConnectivity::ScmStarting
    );
    assert_eq!(
        scm_connectivity(Some(ServiceState::StopPending)),
        ServiceConnectivity::Transient
    );
    assert_eq!(
        scm_connectivity(Some(ServiceState::Running)),
        ServiceConnectivity::Ready
    );
    assert_eq!(
        response_error_connectivity("Service 令牌无效"),
        ServiceConnectivity::AuthenticationFailure
    );
    assert_eq!(
        response_error_connectivity("Service 协议版本不匹配"),
        ServiceConnectivity::ProtocolFailure
    );
    assert_eq!(
        response_error_connectivity("MioProxy Service TUN 命令失败"),
        ServiceConnectivity::CommandFailure
    );
}
#[test]
fn update_accepts_only_unwritten_authoritative_stopped_or_missing_service() {
    assert!(matches!(
        classify_update_service_error(classified_error(
            ServiceConnectivity::ServiceStopped,
            false,
            "MioProxy Service 已安装但当前处于 Stopped：os error 2",
        )),
        Ok(UpdateServiceStatus::Stopped)
    ));
    assert!(matches!(
        classify_update_service_error(classified_error(
            ServiceConnectivity::NotInstalled,
            false,
            "MioProxy Service 未安装",
        )),
        Ok(UpdateServiceStatus::NotInstalled)
    ));
}
#[test]
fn update_does_not_turn_running_scm_pipe_failure_into_stopped() {
    let error = classify_update_service_error(classified_error(
        ServiceConnectivity::PipeNotReady,
        false,
        "MioProxy Service 已运行但 Named Pipe 尚未就绪：os error 2",
    ))
    .expect_err("a running SCM pipe failure must remain an error");
    assert_eq!(error.connectivity, ServiceConnectivity::PipeNotReady);
}
#[test]
fn update_rejects_stop_pending_as_a_stable_stopped_snapshot() {
    assert_eq!(
        scm_connectivity(Some(ServiceState::StopPending)),
        ServiceConnectivity::Transient
    );
    let error = classify_update_service_error(classified_error(
        ServiceConnectivity::Transient,
        false,
        "MioProxy Service 正在停止，等待权威状态",
    ))
    .expect_err("StopPending must not become an update stopped snapshot");
    assert_eq!(error.connectivity, ServiceConnectivity::Transient);
}
#[test]
fn update_scm_snapshot_requires_a_stable_service_state() {
    assert!(matches!(
        update_scm_snapshot_status(None),
        Ok(Some(UpdateServiceStatus::NotInstalled))
    ));
    assert!(matches!(
        update_scm_snapshot_status(Some(ServiceState::Stopped)),
        Ok(Some(UpdateServiceStatus::Stopped))
    ));
    assert!(update_scm_snapshot_status(Some(ServiceState::Running))
        .expect("Running keeps the IPC status path")
        .is_none());
    assert!(update_scm_snapshot_status(Some(ServiceState::StopPending)).is_err());
    assert!(update_scm_snapshot_status(Some(ServiceState::StartPending)).is_err());
}
#[test]
fn update_blocks_external_controller_ownership_conflict() {
    assert!(ensure_update_ownership(true).is_err());
    assert!(ensure_update_ownership(false).is_ok());
}
#[test]
fn update_keeps_protocol_and_authentication_failures_blocking() {
    for connectivity in [
        ServiceConnectivity::ProtocolFailure,
        ServiceConnectivity::AuthenticationFailure,
    ] {
        let error = classify_update_service_error(classified_error(
            connectivity,
            false,
            "Service status failure",
        ))
        .expect_err("terminal IPC failures must remain errors");
        assert_eq!(error.connectivity, connectivity);
    }
}
#[test]
fn update_does_not_swallow_written_request_even_if_scm_is_stopped() {
    let error = classify_update_service_error(classified_error(
        ServiceConnectivity::ServiceStopped,
        true,
        "请求结果不明确",
    ))
    .expect_err("a written request remains ambiguous");
    assert!(error.request_written);
    assert_eq!(error.connectivity, ServiceConnectivity::ServiceStopped);
}
#[test]
fn service_projection_state_serializes_as_lowercase() {
    assert_eq!(
        serde_json::to_value(ServiceProjectionState::Reconnecting).unwrap(),
        "reconnecting"
    );
}
#[test]
fn legacy_service_tun_state_migrates_optional_recovery_fields() {
    let state = serde_json::from_str::<PersistedServiceTunState>(
        r#"{"previousOverride":"legacy override","profileId":"profile-1"}"#,
    )
    .unwrap();
    assert_eq!(state.previous_override.as_deref(), Some("legacy override"));
    assert_eq!(state.profile_id, "profile-1");
    assert!(state.snapshot.is_none());
    let current =
        serde_json::from_str::<PersistedServiceTunState>(r#"{"profileId":"profile-2"}"#).unwrap();
    assert!(current.previous_override.is_none());
    assert!(current.snapshot.is_none());
}
#[test]
fn empty_previous_override_marker_migrates_to_active_runtime() {
    for previous_override in ["", "  \r\n\t"] {
        let content = serde_json::json!({
            "previousOverride": previous_override,
            "profileId": "profile-1",
        });
        let state = serde_json::from_value::<PersistedServiceTunState>(content).unwrap();
        assert!(state.previous_override.is_none());
        assert_eq!(
            tun_runtime_restore_path(state.previous_override.as_deref()),
            TunRuntimeRestorePath::ActiveRuntime
        );
    }
}
#[test]
fn non_empty_previous_override_keeps_legacy_restore_path() {
    let previous_override = "rules:\n  - MATCH,DIRECT\n";
    let state = serde_json::from_value::<PersistedServiceTunState>(serde_json::json!({
        "previousOverride": previous_override,
        "profileId": "profile-1",
    }))
    .unwrap();
    assert_eq!(state.previous_override.as_deref(), Some(previous_override));
    assert_eq!(
        tun_runtime_restore_path(state.previous_override.as_deref()),
        TunRuntimeRestorePath::LegacyOverride(previous_override)
    );
}
#[test]
fn controller_reload_diagnostics_distinguish_rejection_from_communication() {
    assert_eq!(
        controller_reload_diagnostic_stage(
            "Mihomo Controller 拒绝请求（HTTP 400 Bad Request）：invalid config"
        ),
        "controller-reload"
    );
    for error in [
        "Mihomo Controller 请求构建失败：invalid URL",
        "Mihomo Controller 通信失败：connection refused",
        "读取 Mihomo Controller 响应失败：connection reset",
        "解析 Mihomo Controller 响应失败：invalid JSON",
    ] {
        assert_eq!(
            controller_reload_diagnostic_stage(error),
            "controller-communication"
        );
    }
}
#[test]
fn serializes_service_command_fields_in_camel_case() {
    let value = serde_json::to_value(ServiceCommand::TunSetEnabled {
        enabled: true,
        profile_id: Some("profile-1".to_string()),
        system_proxy_enabled: false,
    })
    .unwrap();
    assert_eq!(value["command"], "tunSetEnabled");
    assert_eq!(value["profileId"], "profile-1");
    assert_eq!(value["systemProxyEnabled"], false);
    assert!(value.get("profile_id").is_none());
    assert!(value.get("system_proxy_enabled").is_none());
}
#[test]
fn serializes_port_diagnostics_as_a_non_ui_service_command() {
    let value = serde_json::to_value(ServiceCommand::PortDiagnostics { port: 7890 }).unwrap();
    assert_eq!(value["command"], "portDiagnostics");
    assert_eq!(value["port"], 7890);
}
#[cfg(feature = "validation-fault-injection")]
#[test]
fn serializes_validation_fault_injection_command() {
    let value = serde_json::to_value(ServiceCommand::ValidationCrashManagedCore).unwrap();
    assert_eq!(value["command"], "validationCrashManagedCore");
}
#[tokio::test]
async fn named_pipe_status_round_trip() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-service-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(
        data_dir.join(CORE_STATE_FILE),
        format!(r#"{{"formatVersion":{CORE_STATE_FORMAT_VERSION},"desiredRunning":false}}"#),
    )
    .unwrap();
    let test_pipe = format!(
        r"\\.\pipe\MioProxyServiceTest-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    fs::create_dir_all(&data_dir).unwrap();
    let stopped_core = serde_json::to_vec(&PersistedCoreState {
        format_version: CORE_STATE_FORMAT_VERSION,
        desired_running: false,
    })
    .unwrap();
    fs::write(data_dir.join(CORE_STATE_FILE), stopped_core).unwrap();
    std::env::set_var("MIOPROXY_TEST_PIPE_NAME", &test_pipe);
    let (sender, receiver) = watch::channel(false);
    let daemon = tokio::spawn(run_service_daemon(
        data_dir.clone(),
        PathBuf::from("missing-mihomo.exe"),
        receiver,
    ));
    let token_path = token_path(&data_dir);
    let mut client = None;
    for _ in 0..50 {
        if let Ok(token) = fs::read_to_string(&token_path) {
            if let Ok(next) = ClientOptions::new().open(&test_pipe) {
                client = Some((next, token));
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if client.is_none() && daemon.is_finished() {
        panic!(
            "Service daemon exited before pipe readiness: {:?}",
            daemon.await
        );
    }
    let (mut client, token) = client.expect("Service named pipe did not become ready");
    let request = ServiceRequest {
        request_id: 1,
        protocol_version: SERVICE_PROTOCOL_VERSION,
        client_version: SERVICE_VERSION.to_string(),
        token: token.trim().to_string(),
        command: ServiceCommand::Status,
    };
    let line = serde_json::to_string(&request).unwrap() + "\n";
    client.write_all(line.as_bytes()).await.unwrap();
    client.flush().await.unwrap();
    let mut reader = BufReader::new(client);
    let mut response_line = String::new();
    reader.read_line(&mut response_line).await.unwrap();
    let response: ServiceResponse = serde_json::from_str(&response_line).unwrap();
    assert!(response.ok);
    assert_eq!(response.request_id, 1);
    assert_eq!(response.protocol_version, SERVICE_PROTOCOL_VERSION);
    let status: ServiceStatusData = serde_json::from_value(response.data.unwrap()).unwrap();
    assert!(!status.running);
    assert!(!status.owns_core);
    drop(reader);
    let mut mismatch_client = None;
    for _ in 0..50 {
        if let Ok(next) = ClientOptions::new().open(&test_pipe) {
            mismatch_client = Some(next);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut mismatch_client = mismatch_client.expect("Service did not accept a second client");
    let mismatch_request = ServiceRequest {
        request_id: 2,
        protocol_version: SERVICE_PROTOCOL_VERSION + 1,
        client_version: SERVICE_VERSION.to_string(),
        token: token.trim().to_string(),
        command: ServiceCommand::Status,
    };
    mismatch_client
        .write_all((serde_json::to_string(&mismatch_request).unwrap() + "\n").as_bytes())
        .await
        .unwrap();
    mismatch_client.flush().await.unwrap();
    let mut mismatch_reader = BufReader::new(mismatch_client);
    let mut mismatch_line = String::new();
    mismatch_reader.read_line(&mut mismatch_line).await.unwrap();
    let mismatch_response: ServiceResponse = serde_json::from_str(&mismatch_line).unwrap();
    assert!(!mismatch_response.ok);
    assert!(mismatch_response
        .error
        .as_deref()
        .is_some_and(|error| error.contains("协议版本不匹配")));
    let mut version_client = None;
    for _ in 0..50 {
        if let Ok(next) = ClientOptions::new().open(&test_pipe) {
            version_client = Some(next);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut version_client =
        version_client.expect("Service did not accept a version mismatch client");
    let version_request = ServiceRequest {
        request_id: 3,
        protocol_version: SERVICE_PROTOCOL_VERSION,
        client_version: "0.7.0".to_string(),
        token: token.trim().to_string(),
        command: ServiceCommand::Status,
    };
    version_client
        .write_all((serde_json::to_string(&version_request).unwrap() + "\n").as_bytes())
        .await
        .unwrap();
    version_client.flush().await.unwrap();
    let mut version_reader = BufReader::new(version_client);
    let mut version_line = String::new();
    version_reader.read_line(&mut version_line).await.unwrap();
    let version_response: ServiceResponse = serde_json::from_str(&version_line).unwrap();
    assert!(!version_response.ok);
    assert!(version_response
        .error
        .as_deref()
        .is_some_and(|error| error.contains("GUI 与 Service 版本不匹配")));
    let mut token_client = None;
    for _ in 0..50 {
        if let Ok(next) = ClientOptions::new().open(&test_pipe) {
            token_client = Some(next);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut token_client = token_client.expect("Service did not accept an invalid token client");
    let token_request = ServiceRequest {
        request_id: 4,
        protocol_version: SERVICE_PROTOCOL_VERSION,
        client_version: SERVICE_VERSION.to_string(),
        token: "invalid-service-token".to_string(),
        command: ServiceCommand::Status,
    };
    token_client
        .write_all((serde_json::to_string(&token_request).unwrap() + "\n").as_bytes())
        .await
        .unwrap();
    token_client.flush().await.unwrap();
    let mut token_reader = BufReader::new(token_client);
    let mut token_line = String::new();
    token_reader.read_line(&mut token_line).await.unwrap();
    let token_response: ServiceResponse = serde_json::from_str(&token_line).unwrap();
    assert!(!token_response.ok);
    assert!(token_response
        .error
        .as_deref()
        .is_some_and(|error| error.contains("Service 令牌无效")));
    let _ = sender.send(true);
    daemon.await.unwrap().unwrap();
    std::env::remove_var("MIOPROXY_TEST_PIPE_NAME");
    let _ = fs::remove_dir_all(data_dir);
}
