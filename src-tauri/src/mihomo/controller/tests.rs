use super::{
    add_strategy_group_order_metadata, all_ready_signals, api_get_with_timeout_at,
    api_get_with_timeout_classified_at, classify_user_state, controller_failure_kind_for_status,
    controller_failure_readiness, controller_listener_conflict, delay_request_path,
    effective_delay_timeout_ms, effective_delay_url, encode_path_segment, expected_status_string,
    gui_status_is_authoritative, is_actual_proxy_provider, listener_readiness,
    merge_runtime_proxy_group_context, merge_runtime_proxy_group_context_from_config,
    normalize_mode, required_listener_ready, runtime_proxy_member_context,
    selected_node_from_snapshot, strategy_group_order, ControllerFailureKind, CoreReadiness,
    CoreStatus, CoreUserState, ProxyDelayRequest, ProxyEntryKind, RuntimeProxyGroupConfig,
    DEFAULT_DELAY_URL, DELAY_OUTER_TIMEOUT_BUFFER_MS, DELAY_TIMEOUT_MAX_MS, DELAY_TIMEOUT_MIN_MS,
    DELAY_TIMEOUT_MS,
};
use crate::config::{ListenerOwner, TcpListenerDiagnostic};
use reqwest::StatusCode;
use serde_json::Value;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
fn listener(
    address_family: &str,
    local_address: &str,
    local_port: u16,
    owning_pid: Option<u32>,
    owner: ListenerOwner,
) -> TcpListenerDiagnostic {
    TcpListenerDiagnostic {
        address_family: address_family.to_string(),
        local_address: local_address.to_string(),
        local_port,
        state: "listen".to_string(),
        owning_pid,
        owner,
    }
}
fn delay_request(
    proxy: &str,
    provider: Option<&str>,
    test_url: Option<&str>,
    kind: Option<ProxyEntryKind>,
) -> ProxyDelayRequest {
    ProxyDelayRequest {
        group: "PROXY".to_string(),
        proxy: proxy.to_string(),
        provider: provider.map(ToOwned::to_owned),
        test_url: test_url.map(ToOwned::to_owned),
        timeout_ms: None,
        expected_status: None,
        kind,
    }
}
#[test]
fn user_state_requires_every_ready_signal() {
    assert_eq!(
        classify_user_state(Some(42), true, None),
        CoreUserState::Ready
    );
    assert_eq!(
        classify_user_state(Some(42), false, None),
        CoreUserState::Starting
    );
    assert_eq!(
        classify_user_state(None, true, None),
        CoreUserState::Stopped
    );
    assert_eq!(
        classify_user_state(None, false, None),
        CoreUserState::Stopped
    );
    assert_eq!(
        classify_user_state(Some(42), false, Some("health failed")),
        CoreUserState::Error
    );
    assert_eq!(
        classify_user_state(None, false, Some("start failed")),
        CoreUserState::Error
    );
}
#[test]
fn ready_requires_pid_both_authenticated_endpoints_and_listener() {
    assert!(all_ready_signals(true, true, true, true));
    assert!(!all_ready_signals(false, true, true, true));
    assert!(!all_ready_signals(true, false, true, true));
    assert!(!all_ready_signals(true, true, false, true));
    assert!(!all_ready_signals(true, true, true, false));
}
#[test]
fn gui_child_status_wins_over_a_recovered_non_owner_service() {
    assert!(gui_status_is_authoritative(CoreUserState::Ready, false));
    assert!(gui_status_is_authoritative(CoreUserState::Starting, false));
    assert!(gui_status_is_authoritative(CoreUserState::Error, true));
    assert!(!gui_status_is_authoritative(CoreUserState::Stopped, false));
    assert!(!gui_status_is_authoritative(CoreUserState::Error, false));
}
#[test]
fn ready_listener_must_be_owned_ipv4_loopback_or_wildcard() {
    let loopback = listener(
        "ipv4",
        "127.0.0.1",
        7890,
        Some(42),
        ListenerOwner::MioProxyManaged,
    );
    let wildcard = listener(
        "ipv4",
        "0.0.0.0",
        7890,
        Some(42),
        ListenerOwner::MioProxyManaged,
    );
    assert!(required_listener_ready(&[loopback], 7890, 42));
    assert!(required_listener_ready(&[wildcard], 7890, 42));
}
#[test]
fn ipv6_only_external_or_wrong_listener_never_counts_as_ready() {
    let listeners = [
        listener(
            "ipv6",
            "::1",
            7890,
            Some(42),
            ListenerOwner::MioProxyManaged,
        ),
        listener("ipv4", "127.0.0.1", 7890, Some(43), ListenerOwner::External),
        listener(
            "ipv4",
            "192.0.2.1",
            7890,
            Some(42),
            ListenerOwner::MioProxyManaged,
        ),
        listener(
            "ipv4",
            "127.0.0.1",
            7891,
            Some(42),
            ListenerOwner::MioProxyManaged,
        ),
    ];
    assert!(!required_listener_ready(&listeners, 7890, 42));
}
#[test]
fn readiness_classifies_listener_ownership_before_controller_grace() {
    let managed = listener(
        "ipv4",
        "127.0.0.1",
        7890,
        Some(42),
        ListenerOwner::MioProxyManaged,
    );
    let external = listener("ipv4", "127.0.0.1", 7890, Some(43), ListenerOwner::External);
    let unknown = listener("ipv4", "127.0.0.1", 7890, None, ListenerOwner::Unknown);
    assert_eq!(
        listener_readiness(&[managed], 7890, 42),
        CoreReadiness::Ready
    );
    assert_eq!(
        listener_readiness(std::slice::from_ref(&external), 7890, 42),
        CoreReadiness::ListenerExternal
    );
    assert_eq!(
        listener_readiness(
            &[
                listener(
                    "ipv4",
                    "127.0.0.1",
                    7890,
                    Some(42),
                    ListenerOwner::MioProxyManaged,
                ),
                external.clone(),
            ],
            7890,
            42,
        ),
        CoreReadiness::ListenerExternal
    );
    assert_eq!(
        listener_readiness(std::slice::from_ref(&unknown), 7890, 42),
        CoreReadiness::ListenerUnknown
    );
    assert_eq!(
        listener_readiness(&[], 7890, 42),
        CoreReadiness::ListenerMissing
    );
    assert_eq!(
        controller_listener_conflict(std::slice::from_ref(&external)),
        Some(CoreReadiness::ControllerExternal)
    );
    assert_eq!(
        controller_listener_conflict(std::slice::from_ref(&unknown)),
        Some(CoreReadiness::ControllerUnknown)
    );
    assert_eq!(
        controller_listener_conflict(&[
            listener(
                "ipv4",
                "127.0.0.1",
                19090,
                Some(42),
                ListenerOwner::MioProxyManaged,
            ),
            listener(
                "ipv4",
                "127.0.0.1",
                19090,
                Some(43),
                ListenerOwner::External,
            ),
        ]),
        Some(CoreReadiness::ControllerExternal)
    );
}
#[test]
fn only_controller_communication_failures_are_graceable() {
    assert_eq!(
        controller_failure_readiness(&[ControllerFailureKind::Unavailable]),
        CoreReadiness::ControllerUnavailable
    );
    assert_eq!(
        controller_failure_readiness(&[
            ControllerFailureKind::Unavailable,
            ControllerFailureKind::Invalid,
        ]),
        CoreReadiness::ControllerInvalid
    );
    assert_eq!(
        controller_failure_readiness(&[
            ControllerFailureKind::Unavailable,
            ControllerFailureKind::Rejected,
        ]),
        CoreReadiness::ControllerRejected
    );
}
#[test]
fn controller_http_statuses_separate_auth_from_transient_failures() {
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        assert_eq!(
            controller_failure_kind_for_status(status),
            ControllerFailureKind::Rejected,
            "authentication status {status} must fail closed"
        );
    }
    for status in [
        StatusCode::REQUEST_TIMEOUT,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::GATEWAY_TIMEOUT,
    ] {
        assert_eq!(
            controller_failure_kind_for_status(status),
            ControllerFailureKind::Unavailable,
            "transient Controller status {status} must be graceable"
        );
    }
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::NOT_FOUND,
        StatusCode::METHOD_NOT_ALLOWED,
    ] {
        assert_eq!(
            controller_failure_kind_for_status(status),
            ControllerFailureKind::Invalid,
            "unexpected client status {status} must be invalid"
        );
    }
}
#[tokio::test]
async fn controller_authentication_rejection_is_not_unavailable() {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock controller");
    let address = listener.local_addr().expect("mock controller address");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept mock request");
        let mut buffer = [0_u8; 1024];
        let _ = stream.read(&mut buffer).await.expect("read mock request");
        stream
            .write_all(
                b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .expect("write mock rejection");
    });
    let result = api_get_with_timeout_classified_at(
        &format!("http://{address}"),
        "/version",
        Duration::from_secs(1),
        "wrong-token",
    )
    .await;
    assert_eq!(
        result.expect_err("authentication must be rejected").kind,
        ControllerFailureKind::Rejected
    );
    server.await.expect("mock controller task");
}
#[test]
fn core_status_serializes_the_four_lowercase_states() {
    for (state, expected) in [
        (CoreUserState::Stopped, "stopped"),
        (CoreUserState::Starting, "starting"),
        (CoreUserState::Ready, "ready"),
        (CoreUserState::Error, "error"),
    ] {
        let status = CoreStatus {
            state,
            running: state == CoreUserState::Ready,
            controller: "127.0.0.1:19090".to_string(),
            config_path: "config.yaml".to_string(),
            mixed_port: 7890,
            mode: "rule".to_string(),
            recovery_message: None,
        };
        let value = serde_json::to_value(status).unwrap();
        assert_eq!(value["state"], expected);
        assert_eq!(value["running"], state == CoreUserState::Ready);
    }
}
#[test]
fn mode_validation_accepts_supported_modes_and_rejects_unknown_values() {
    assert_eq!(normalize_mode(" RULE ").unwrap(), "rule");
    assert_eq!(normalize_mode("global").unwrap(), "global");
    assert_eq!(normalize_mode("direct").unwrap(), "direct");
    assert!(normalize_mode("script").is_err());
}
#[test]
fn selected_node_prefers_proxy_group() {
    let snapshot = serde_json::json!({
        "proxies": {
            "AUTO": { "now": "auto-node" },
            "PROXY": { "now": "selected-node" }
        }
    });
    assert_eq!(
        selected_node_from_snapshot(&snapshot).as_deref(),
        Some("selected-node")
    );
}
#[test]
fn selected_node_falls_back_to_first_group_with_now() {
    let nested = serde_json::json!({
        "proxies": {
            "DIRECT": { "type": "Direct" },
            "PROXY": { "type": "Selector" },
            "PRIMARY": { "now": "profile-node" }
        }
    });
    let legacy_root = serde_json::json!({
        "PRIMARY": { "now": "legacy-node" }
    });
    assert_eq!(
        selected_node_from_snapshot(&nested).as_deref(),
        Some("profile-node")
    );
    assert_eq!(
        selected_node_from_snapshot(&legacy_root).as_deref(),
        Some("legacy-node")
    );
}
#[test]
fn ordinary_delay_path_uses_proxy_endpoint_and_keeps_mihomo_timeout() {
    let mut request = delay_request(
        "ordinary node",
        None,
        Some("https://example.test/ping?a=b&c=d"),
        Some(ProxyEntryKind::Ordinary),
    );
    request.expected_status = Some("204".to_string());
    let path = delay_request_path(&request).expect("ordinary delay path");
    assert!(path.starts_with("/proxies/ordinary%20node/delay?"));
    assert!(path.contains("url=https%3A%2F%2Fexample.test%2Fping%3Fa%3Db%26c%3Dd"));
    assert!(path.contains("timeout=5000"));
    assert!(path.ends_with("&expected=204"));
}
#[test]
fn provider_delay_path_encodes_provider_and_proxy_as_independent_segments() {
    let provider = "提供 者/alpha?beta";
    let proxy = "节点 /alpha?beta";
    let path = delay_request_path(&delay_request(
        proxy,
        Some(provider),
        None,
        Some(ProxyEntryKind::Provider),
    ))
    .expect("provider delay path");
    let expected_prefix = format!(
        "/providers/proxies/{}/{}/healthcheck?",
        encode_path_segment(provider),
        encode_path_segment(proxy),
    );
    assert!(path.starts_with(&expected_prefix));
    assert!(!path.contains("/alpha?beta"));
    assert!(path.contains("timeout=5000"));
}
#[test]
fn group_and_builtin_entries_do_not_use_provider_healthcheck_even_with_stale_metadata() {
    for kind in [ProxyEntryKind::Group, ProxyEntryKind::Builtin] {
        let path = delay_request_path(&delay_request(
            "nested entry",
            Some("provider-that-must-not-be-used"),
            None,
            Some(kind),
        ))
        .expect("ordinary nested/builtin delay path");
        assert!(path.starts_with("/proxies/nested%20entry/delay?"));
    }
}
#[test]
fn delay_url_falls_back_to_https_gstatic() {
    assert_eq!(effective_delay_url(None), DEFAULT_DELAY_URL);
    assert_eq!(effective_delay_url(Some("")), DEFAULT_DELAY_URL);
    assert_eq!(effective_delay_url(Some("  ")), DEFAULT_DELAY_URL);
    assert_eq!(
        effective_delay_url(Some(" https://delay.example.test/204 ")),
        "https://delay.example.test/204"
    );
}
#[test]
fn delay_timeout_defaults_and_clamps_to_supported_range() {
    assert_eq!(effective_delay_timeout_ms(None), DELAY_TIMEOUT_MS);
    assert_eq!(effective_delay_timeout_ms(Some(0)), DELAY_TIMEOUT_MIN_MS);
    assert_eq!(effective_delay_timeout_ms(Some(999)), DELAY_TIMEOUT_MIN_MS);
    assert_eq!(effective_delay_timeout_ms(Some(3_500)), 3_500);
    assert_eq!(
        effective_delay_timeout_ms(Some(u64::MAX)),
        DELAY_TIMEOUT_MAX_MS
    );
    for (timeout_ms, expected) in [
        (Some(10), "timeout=1000"),
        (Some(8_000), "timeout=8000"),
        (Some(60_000), "timeout=10000"),
    ] {
        let mut request = delay_request("node", None, None, Some(ProxyEntryKind::Ordinary));
        request.timeout_ms = timeout_ms;
        let path = delay_request_path(&request).expect("delay path with timeout");
        assert!(path.contains(expected), "{path}");
    }
}
#[test]
fn delay_request_accepts_camel_case_timeout_ms() {
    let request: ProxyDelayRequest = serde_json::from_value(serde_json::json!({
        "group": "PROXY",
        "proxy": "node",
        "testUrl": "https://delay.example.test/204",
        "timeoutMs": 2500,
        "kind": "ordinary"
    }))
    .expect("camelCase delay request");
    assert_eq!(request.timeout_ms, Some(2_500));
    assert!(delay_request_path(&request)
        .expect("delay path")
        .contains("timeout=2500"));
    let legacy: ProxyDelayRequest = serde_json::from_value(serde_json::json!({
        "group": "PROXY",
        "proxy": "node"
    }))
    .expect("delay request without timeout");
    assert_eq!(legacy.timeout_ms, None);
}
#[test]
fn runtime_proxy_group_config_is_exposed_as_latency_context() {
    let mut proxies = serde_json::json!({
        "proxies": {
            "AUTO": { "type": "URLTest", "history": [] },
            "PROXY": { "type": "Selector", "history": [] }
        }
    });
    merge_runtime_proxy_group_context(
        &mut proxies,
        r#"
proxy-groups:
  - name: AUTO
    type: url-test
    url: https://group.example.test/204
    expected-status: 204
  - name: PROXY
    type: select
"#,
    );
    assert_eq!(
        proxies["proxies"]["AUTO"]["testUrl"],
        "https://group.example.test/204"
    );
    assert_eq!(proxies["proxies"]["AUTO"]["expectedStatus"], "204");
    assert!(proxies["proxies"]["PROXY"].get("testUrl").is_none());
    assert_eq!(
        expected_status_string(&serde_yaml::Value::Number(204.into())),
        Some("204".to_string())
    );
}
#[test]
fn strategy_group_order_preserves_runtime_config_order() {
    let proxies = serde_json::json!({
        "proxies": {
            "A": { "type": "Selector" },
            "B": { "type": "Selector" }
        }
    });
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(
        r#"
proxy-groups:
  - name: B
    type: select
  - name: A
    type: select
"#,
    )
    .expect("strategy group config");
    assert_eq!(
        strategy_group_order(&proxies, Some(&config)),
        vec!["B".to_string(), "A".to_string()]
    );
}
#[test]
fn strategy_group_order_appends_runtime_only_groups_after_configured_groups() {
    let proxies = serde_json::json!({
        "proxies": {
            "GLOBAL": { "type": "Selector" },
            "PROXY": { "type": "Selector" }
        }
    });
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(
        r#"
proxy-groups:
  - name: PROXY
    type: select
"#,
    )
    .expect("strategy group config");
    assert_eq!(
        strategy_group_order(&proxies, Some(&config)),
        vec!["PROXY".to_string(), "GLOBAL".to_string()]
    );
}
#[test]
fn strategy_group_order_sorts_multiple_runtime_only_groups_deterministically() {
    let proxies = serde_json::json!({
        "proxies": {
            "Zeta": { "type": "Fallback" },
            "Alpha": { "type": "URLTest" },
            "Middle": { "type": "LoadBalance" }
        }
    });
    assert_eq!(
        strategy_group_order(&proxies, None),
        vec![
            "Alpha".to_string(),
            "Middle".to_string(),
            "Zeta".to_string()
        ]
    );
}
#[test]
fn strategy_group_order_excludes_builtins_and_unsupported_runtime_entries() {
    let proxies = serde_json::json!({
        "proxies": {
            "DIRECT": { "type": "Direct" },
            "REJECT": { "type": "Reject" },
            "PASS": { "type": "Pass" },
            "COMPATIBLE": { "type": "Compatible" },
            "REAL": { "type": "Selector" },
            "SCRIPT": { "type": "Script" }
        }
    });
    assert_eq!(
        strategy_group_order(&proxies, None),
        vec!["REAL".to_string()]
    );
}
#[test]
fn strategy_group_order_does_not_fabricate_missing_configured_groups() {
    let proxies = serde_json::json!({
        "proxies": {
            "A": { "type": "Selector" }
        }
    });
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(
        r#"
proxy-groups:
  - name: MISSING
    type: select
  - name: A
    type: select
"#,
    )
    .expect("strategy group config");
    assert_eq!(
        strategy_group_order(&proxies, Some(&config)),
        vec!["A".to_string()]
    );
}
#[test]
fn strategy_group_order_falls_back_when_runtime_config_is_invalid() {
    let proxies = serde_json::json!({
        "proxies": {
            "Zeta": { "type": "Selector" },
            "Alpha": { "type": "Selector" }
        }
    });
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>("proxy-groups: [").ok();
    assert!(config.is_none());
    assert_eq!(
        strategy_group_order(&proxies, config.as_ref()),
        vec!["Alpha".to_string(), "Zeta".to_string()]
    );
}
#[test]
fn strategy_group_order_is_exposed_as_response_metadata() {
    let mut proxies = serde_json::json!({
        "proxies": {
            "GLOBAL": { "type": "Selector" },
            "PROXY": { "type": "Selector" }
        }
    });
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(
        r#"
proxy-groups:
  - name: PROXY
    type: select
"#,
    )
    .expect("strategy group config");
    add_strategy_group_order_metadata(&mut proxies, Some(&config));
    assert_eq!(
        proxies["groupOrder"],
        serde_json::json!(["PROXY", "GLOBAL"])
    );
    assert!(proxies["proxies"].get("GLOBAL").is_some());
}
fn provider_group_fixture() -> (Value, RuntimeProxyGroupConfig, Value) {
    let proxies = serde_json::json!({
        "proxies": {
            "PROXY": {
                "type": "Selector",
                "all": ["HK-1", "DIRECT"],
                "history": []
            },
            "HK-1": {"type": "Vless", "provider-name": ""},
            "DIRECT": {"type": "Direct"}
        }
    });
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(
        r#"
proxy-providers:
  PROXY:
    type: http
proxy-groups:
  - name: PROXY
    type: select
    use: [PROXY]
    proxies: [DIRECT]
"#,
    )
    .expect("provider group config");
    let providers = serde_json::json!({
        "providers": {
            "PROXY": {
                "vehicleType": "HTTP",
                "proxies": [{"name": "HK-1"}]
            },
            "default": {
                "vehicleType": "Compatible",
                "proxies": [{"name": "HK-1"}]
            }
        }
    });
    (proxies, config, providers)
}
#[test]
fn actual_proxy_provider_vehicle_types_are_whitelisted() {
    for vehicle_type in ["HTTP", "File", "Inline"] {
        let provider = serde_json::json!({"vehicleType": vehicle_type});
        assert!(is_actual_proxy_provider(&provider), "{vehicle_type}");
    }
}
#[test]
fn synthetic_missing_and_unknown_vehicle_types_are_not_actual_providers() {
    for provider in [
        serde_json::json!({"vehicleType": "Compatible"}),
        serde_json::json!({}),
        serde_json::json!({"vehicleType": "Other"}),
    ] {
        assert!(!is_actual_proxy_provider(&provider));
    }
}
#[test]
fn empty_provider_name_resolves_from_group_use_source() {
    let (mut proxies, config, providers) = provider_group_fixture();
    merge_runtime_proxy_group_context_from_config(&mut proxies, &config, Some(&providers));
    assert_eq!(
        proxies["proxies"]["PROXY"]["memberContexts"]["HK-1"]["kind"],
        "provider"
    );
    assert_eq!(
        proxies["proxies"]["PROXY"]["memberContexts"]["HK-1"]["provider"],
        "PROXY"
    );
    assert_eq!(
        proxies["proxies"]["PROXY"]["memberContexts"]["HK-1"]["providerResolution"],
        "resolved"
    );
}
#[test]
fn duplicate_provider_membership_does_not_override_group_use_source() {
    let (mut proxies, config, providers) = provider_group_fixture();
    merge_runtime_proxy_group_context_from_config(&mut proxies, &config, Some(&providers));
    let context = &proxies["proxies"]["PROXY"]["memberContexts"]["HK-1"];
    assert_eq!(context["provider"], "PROXY");
    assert_ne!(context["provider"], "default");
    assert_eq!(context["providerCandidates"], Value::Null);
}
#[test]
fn explicit_provider_hints_require_an_actual_provider_vehicle_type() {
    let compatible_providers = serde_json::json!({
        "providers": {
            "default": {
                "vehicleType": "Compatible",
                "proxies": [{"name": "same node"}]
            }
        }
    });
    let compatible_node = serde_json::json!({
        "type": "Vless",
        "provider-name": "default"
    });
    let compatible_context = runtime_proxy_member_context(
        None,
        None,
        Some(&compatible_providers),
        "same node",
        Some(&compatible_node),
    );
    assert_eq!(compatible_context.kind, ProxyEntryKind::Ordinary);
    assert_eq!(compatible_context.provider, None);
    let actual_providers = serde_json::json!({
        "providers": {
            "provider-a": {
                "vehicleType": "HTTP",
                "proxies": [{"name": "same node"}]
            }
        }
    });
    let actual_node = serde_json::json!({
        "type": "Vless",
        "providerName": "provider-a"
    });
    let actual_context = runtime_proxy_member_context(
        None,
        None,
        Some(&actual_providers),
        "same node",
        Some(&actual_node),
    );
    assert_eq!(actual_context.kind, ProxyEntryKind::Provider);
    assert_eq!(actual_context.provider.as_deref(), Some("provider-a"));
}
#[test]
fn compatible_only_node_uses_the_ordinary_delay_endpoint() {
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(
        r#"
proxy-groups:
  - name: AUTO
    type: select
    use: [default]
"#,
    )
    .expect("compatible-only group config");
    let providers = serde_json::json!({
        "providers": {
            "default": {
                "vehicleType": "Compatible",
                "proxies": [{"name": "same node"}]
            }
        }
    });
    let node = serde_json::json!({"type": "Vless", "provider-name": ""});
    let context = runtime_proxy_member_context(
        config.proxy_groups.first(),
        Some(&config),
        Some(&providers),
        "same node",
        Some(&node),
    );
    assert_eq!(context.kind, ProxyEntryKind::Ordinary);
    assert_eq!(context.provider, None);
    let path = delay_request_path(&delay_request(
        "same node",
        context.provider.as_deref(),
        None,
        Some(context.kind),
    ))
    .expect("ordinary delay path");
    assert!(path.starts_with("/proxies/same%20node/delay?"));
}
#[test]
fn live_style_compatible_providers_do_not_create_artificial_ambiguity() {
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(
        r#"
proxy-providers:
  PROXY:
    type: http
proxy-groups:
  - name: AUTO
    type: select
    use: [PROXY]
"#,
    )
    .expect("live-style group config");
    let providers = serde_json::json!({
        "providers": {
            "PROXY": {
                "vehicleType": "Compatible",
                "proxies": [{"name": "HK-1"}, {"name": "SG-1"}]
            },
            "default": {
                "vehicleType": "Compatible",
                "proxies": [{"name": "HK-1"}, {"name": "SG-1"}]
            }
        }
    });
    for node_name in ["HK-1", "SG-1"] {
        let node = serde_json::json!({"type": "Vless", "provider-name": ""});
        let context = runtime_proxy_member_context(
            config.proxy_groups.first(),
            Some(&config),
            Some(&providers),
            node_name,
            Some(&node),
        );
        assert_eq!(context.kind, ProxyEntryKind::Ordinary);
        assert_eq!(context.provider, None);
        assert_eq!(context.provider_candidates, None);
        assert_ne!(context.provider_resolution, Some("ambiguous"));
    }
}
#[test]
fn group_generated_compatible_provider_named_proxy_is_ordinary() {
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(
        r#"
proxy-groups:
  - name: PROXY
    type: select
    proxies: [HK-1]
"#,
    )
    .expect("group-generated provider config");
    let providers = serde_json::json!({
        "providers": {
            "PROXY": {
                "vehicleType": "Compatible",
                "proxies": [{"name": "HK-1"}]
            },
            "default": {
                "vehicleType": "Compatible",
                "proxies": [{"name": "HK-1"}]
            }
        }
    });
    let node = serde_json::json!({"type": "Vless", "provider-name": ""});
    let context = runtime_proxy_member_context(
        config.proxy_groups.first(),
        Some(&config),
        Some(&providers),
        "HK-1",
        Some(&node),
    );
    assert_eq!(context.kind, ProxyEntryKind::Ordinary);
    assert_eq!(context.provider, None);
}
#[test]
fn multiple_eligible_providers_remain_ambiguous() {
    let mut proxies = serde_json::json!({
        "proxies": {
            "AUTO": {"type": "Selector", "all": ["same node"]},
            "same node": {"type": "Vless", "provider-name": ""}
        }
    });
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(
        r#"
proxy-providers:
  provider-a: {type: http}
  provider-b: {type: file}
proxy-groups:
  - name: AUTO
    type: select
    use: [provider-a, provider-b]
"#,
    )
    .expect("ambiguous provider config");
    let providers = serde_json::json!({
        "providers": {
            "provider-a": {
                "vehicleType": "HTTP",
                "proxies": [{"name": "same node"}]
            },
            "provider-b": {
                "vehicleType": "File",
                "proxies": [{"name": "same node"}]
            }
        }
    });
    merge_runtime_proxy_group_context_from_config(&mut proxies, &config, Some(&providers));
    let context = &proxies["proxies"]["AUTO"]["memberContexts"]["same node"];
    assert_eq!(context["kind"], "ordinary");
    assert_eq!(context["provider"], Value::Null);
    assert_eq!(context["providerResolution"], "ambiguous");
    assert_eq!(
        context["providerCandidates"],
        serde_json::json!(["provider-a", "provider-b"])
    );
}
#[test]
fn include_all_provider_sources_ignore_compatible_entries() {
    for include_key in ["include-all", "include-all-providers"] {
        let mut proxies = serde_json::json!({
            "proxies": {
                "AUTO": {"type": "Selector", "all": ["same node"]},
                "same node": {"type": "Vless", "provider-name": ""}
            }
        });
        let yaml = format!(
            r#"
proxy-providers:
  PROXY: {{type: http}}
proxy-groups:
  - name: AUTO
    type: select
    {include_key}: true
"#
        );
        let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(&yaml)
            .expect("include-all provider config");
        let providers = serde_json::json!({
            "providers": {
                "PROXY": {
                    "vehicleType": "HTTP",
                    "proxies": [{"name": "same node"}]
                },
                "default": {
                    "vehicleType": "Compatible",
                    "proxies": [{"name": "same node"}]
                }
            }
        });
        merge_runtime_proxy_group_context_from_config(&mut proxies, &config, Some(&providers));
        let context = &proxies["proxies"]["AUTO"]["memberContexts"]["same node"];
        assert_eq!(context["kind"], "provider");
        assert_eq!(context["provider"], "PROXY");
        assert_eq!(context["providerResolution"], "resolved");
        assert_eq!(context["providerCandidates"], Value::Null);
    }
}
#[test]
fn group_source_context_separates_provider_and_ordinary_same_name() {
    let mut proxies = serde_json::json!({
        "proxies": {
            "PROVIDER-GROUP": {"type": "Selector", "all": ["same node"]},
            "ORDINARY-GROUP": {"type": "Selector", "all": ["same node"]},
            "same node": {"type": "Vless", "provider-name": ""}
        }
    });
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(
        r#"
proxy-providers:
  provider-a: {type: http}
proxy-groups:
  - name: PROVIDER-GROUP
    type: select
    use: [provider-a]
  - name: ORDINARY-GROUP
    type: select
    proxies: [same node]
"#,
    )
    .expect("same-name config");
    let providers = serde_json::json!({
        "providers": {
            "provider-a": {
                "vehicleType": "HTTP",
                "proxies": [{"name": "same node"}]
            }
        }
    });
    merge_runtime_proxy_group_context_from_config(&mut proxies, &config, Some(&providers));
    assert_eq!(
        proxies["proxies"]["PROVIDER-GROUP"]["memberContexts"]["same node"]["provider"],
        "provider-a"
    );
    assert_eq!(
        proxies["proxies"]["ORDINARY-GROUP"]["memberContexts"]["same node"]["kind"],
        "ordinary"
    );
    assert_eq!(
        proxies["proxies"]["ORDINARY-GROUP"]["memberContexts"]["same node"]["provider"],
        Value::Null
    );
}
#[test]
fn nested_group_and_builtin_members_keep_their_kinds() {
    let mut proxies = serde_json::json!({
        "proxies": {
            "OUTER": {
                "type": "Selector",
                "all": ["NESTED", "DIRECT"]
            },
            "NESTED": {"type": "URLTest", "all": ["node"]},
            "DIRECT": {"type": "Direct"},
            "node": {"type": "Vless", "provider-name": ""}
        }
    });
    let config = serde_yaml::from_str::<RuntimeProxyGroupConfig>(
        r#"
proxy-groups:
  - name: OUTER
    type: select
    proxies: [NESTED, DIRECT]
  - name: NESTED
    type: url-test
    proxies: [node]
"#,
    )
    .expect("nested group config");
    merge_runtime_proxy_group_context_from_config(&mut proxies, &config, None);
    assert_eq!(
        proxies["proxies"]["OUTER"]["memberContexts"]["NESTED"]["kind"],
        "group"
    );
    assert_eq!(
        proxies["proxies"]["OUTER"]["memberContexts"]["DIRECT"]["kind"],
        "builtin"
    );
}
#[test]
fn unavailable_or_stale_runtime_config_does_not_fabricate_provider_identity() {
    let (mut proxies, _config, providers) = provider_group_fixture();
    let before = proxies.clone();
    merge_runtime_proxy_group_context(&mut proxies, "proxy-groups: [");
    assert_eq!(proxies, before);
    let empty_config = RuntimeProxyGroupConfig::default();
    merge_runtime_proxy_group_context_from_config(&mut proxies, &empty_config, Some(&providers));
    assert_eq!(
        proxies["proxies"]["PROXY"]["memberContexts"]["HK-1"]["kind"],
        "ordinary"
    );
    assert_eq!(
        proxies["proxies"]["PROXY"]["memberContexts"]["HK-1"]["provider"],
        Value::Null
    );
}
#[test]
fn controller_timeout_is_above_mihomo_delay_timeout() {
    const { assert!(DELAY_OUTER_TIMEOUT_BUFFER_MS > 0) };
    assert!(
        effective_delay_timeout_ms(Some(DELAY_TIMEOUT_MAX_MS)) + DELAY_OUTER_TIMEOUT_BUFFER_MS
            > DELAY_TIMEOUT_MAX_MS
    );
}
#[tokio::test]
async fn mocked_504_is_reported_for_normal_endpoint_but_provider_healthcheck_can_succeed() {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock controller");
    let address = listener.local_addr().expect("mock controller address");
    let server = tokio::spawn(async move {
        let mut paths = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().await.expect("accept mock request");
            let mut buffer = vec![0_u8; 4_096];
            let length = stream.read(&mut buffer).await.expect("read mock request");
            let request = String::from_utf8_lossy(&buffer[..length]);
            let path = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or_default()
                .to_string();
            paths.push(path.clone());
            if path.starts_with("/providers/proxies/") {
                let body = r#"{"delay":321}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                );
                stream
                    .write_all(response.as_bytes())
                    .await
                    .expect("write provider response");
            } else {
                stream
                    .write_all(b"HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await
                    .expect("write normal timeout response");
            }
        }
        paths
    });
    let base_url = format!("http://{address}");
    let normal_request = delay_request("ordinary", None, None, Some(ProxyEntryKind::Ordinary));
    let normal_path = delay_request_path(&normal_request).expect("normal path");
    let normal_result = api_get_with_timeout_at(
        &base_url,
        &normal_path,
        Duration::from_secs(1),
        "test-token",
    )
    .await;
    assert!(normal_result
        .expect_err("normal endpoint must surface 504")
        .contains("504"));
    let provider_request = delay_request(
        "provider node",
        Some("provider"),
        None,
        Some(ProxyEntryKind::Provider),
    );
    let provider_path = delay_request_path(&provider_request).expect("provider path");
    let provider_result = api_get_with_timeout_at(
        &base_url,
        &provider_path,
        Duration::from_secs(1),
        "test-token",
    )
    .await
    .expect("provider healthcheck response");
    assert_eq!(provider_result["delay"].as_u64(), Some(321));
    let paths = server.await.expect("mock controller task");
    assert_eq!(paths.len(), 2);
    assert!(paths[0].starts_with("/proxies/ordinary/delay?"));
    assert!(paths[1].starts_with("/providers/proxies/provider/provider%20node/healthcheck?"));
}
#[tokio::test]
async fn mocked_controller_timeout_is_reported_as_an_error() {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock controller");
    let address = listener.local_addr().expect("mock controller address");
    let server = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await.expect("accept mock request");
        tokio::time::sleep(Duration::from_millis(100)).await;
    });
    let result = api_get_with_timeout_classified_at(
        &format!("http://{address}"),
        "/proxies/node/delay?url=https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204&timeout=5000",
        Duration::from_millis(20),
        "test-token",
    )
    .await;
    assert_eq!(
        result.expect_err("controller request must time out").kind,
        ControllerFailureKind::Unavailable
    );
    server.await.expect("mock controller task");
}
