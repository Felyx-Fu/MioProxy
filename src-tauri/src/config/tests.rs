use super::{
    active_profile_id_at, active_runtime_value_at, actual_runtime_mixed_port_at,
    apply_auto_outbound_compatibility_with, build_value_at, clear_actual_runtime_mixed_port_at,
    commit_actual_runtime_mixed_port_at, commit_runtime_state_at, hex_encode, listener_owner,
    merge_values, mihomo_path_for_external_process, port_is_available,
    prepare_runtime_resources_at, preserve_failed_runtime_diagnostics_at,
    restore_active_runtime_config_at, runtime_mixed_port_at, scan_available_port,
    select_available_port, set_active_profile_id_at, set_tun_enabled_at, validate_config,
    write_atomic, ListenerOwner,
};
#[cfg(windows)]
use super::{windows_tcp_listener_diagnostics, windows_tcp_listener_uses_port};
use crate::{
    mihomo,
    outbound::{Confidence, InterfaceKind, OutboundCompatibility, OutboundInterface},
};
use serde_yaml::{Mapping, Value};
use std::{
    fs,
    net::TcpListener,
    path::Path,
    sync::{Mutex, MutexGuard, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};
fn network_test_guard() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(())).lock().unwrap()
}
fn foreign_compatibility(alias: &str) -> OutboundCompatibility {
    OutboundCompatibility {
        foreign_tun_detected: true,
        selected: Some(OutboundInterface {
            alias: alias.to_string(),
            if_index: 4,
            kind: InterfaceKind::Physical,
            confidence: Confidence::High,
            reason: "test".to_string(),
        }),
        reason: None,
    }
}
#[test]
fn leaves_runtime_unbound_without_a_foreign_tun() {
    let mut map = Mapping::new();
    apply_auto_outbound_compatibility_with(&mut map, &OutboundCompatibility::default());
    assert!(map.get("interface-name").is_none());
    assert!(map.get("dns").is_none());
}
#[test]
fn normalizes_windows_appdata_path_at_the_mihomo_boundary() {
    let extended = Path::new(r"\\?\C:\Users\fukan\AppData\Roaming\dev.MioProxy/GeoSite.dat");
    let normalized = mihomo_path_for_external_process(extended);
    #[cfg(windows)]
    {
        let normalized = normalized.to_string_lossy();
        assert_eq!(
            normalized,
            r"C:\Users\fukan\AppData\Roaming\dev.MioProxy\GeoSite.dat"
        );
        assert!(!normalized.starts_with(r"\\?\"));
        assert!(!normalized.contains('/'));
    }
    #[cfg(not(windows))]
    assert_eq!(normalized, extended);
}
#[test]
fn injects_owned_interface_and_system_node_dns_for_foreign_tun() {
    let mut map = Mapping::new();
    apply_auto_outbound_compatibility_with(&mut map, &foreign_compatibility("Ethernet"));
    assert_eq!(map["interface-name"].as_str(), Some("Ethernet"));
    assert_eq!(
        map["dns"]["proxy-server-nameserver"][0].as_str(),
        Some("system")
    );
}
#[test]
fn derives_node_dns_from_user_resolvers() {
    let mut map = serde_yaml::from_str::<Value>(
        "dns:\n  default-nameserver: [192.0.2.53]\n  nameserver: [system]\n",
    )
    .unwrap()
    .as_mapping()
    .unwrap()
    .clone();
    apply_auto_outbound_compatibility_with(&mut map, &foreign_compatibility("Ethernet"));
    assert_eq!(
        map["dns"]["proxy-server-nameserver"][0].as_str(),
        Some("192.0.2.53")
    );
}
#[test]
fn preserves_user_interface_and_node_dns_settings() {
    let mut map = serde_yaml::from_str::<Value>(
        "interface-name: UserAdapter\ndns:\n  proxy-server-nameserver: [https://user.example/dns-query]\n",
    )
    .unwrap()
    .as_mapping()
    .unwrap()
    .clone();
    apply_auto_outbound_compatibility_with(&mut map, &foreign_compatibility("Ethernet"));
    assert_eq!(map["interface-name"].as_str(), Some("UserAdapter"));
    assert_eq!(
        map["dns"]["proxy-server-nameserver"][0].as_str(),
        Some("https://user.example/dns-query")
    );
}
#[test]
fn persists_the_active_profile_id_without_touching_profile_source() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-active-profile-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&data_dir).unwrap();
    set_active_profile_id_at(&data_dir, "profile-1").unwrap();
    assert_eq!(
        active_profile_id_at(&data_dir).unwrap().as_deref(),
        Some("profile-1")
    );
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn merges_nested_override_without_mutating_unrelated_values() {
    let mut base = serde_yaml::from_str::<Value>(
        "dns:\n  enable: false\n  nameserver: [1.1.1.1]\nrules: ['MATCH,DIRECT']\n",
    )
    .unwrap();
    let override_value = serde_yaml::from_str::<Value>("dns:\n  enable: true\n").unwrap();
    merge_values(&mut base, override_value);
    assert_eq!(base["dns"]["enable"].as_bool(), Some(true));
    assert_eq!(base["dns"]["nameserver"][0].as_str(), Some("1.1.1.1"));
    assert_eq!(base["rules"][0].as_str(), Some("MATCH,DIRECT"));
}
#[test]
fn rejects_invalid_config_shape() {
    let value = serde_yaml::from_str::<Value>("dns: []\n").unwrap();
    assert!(validate_config(&value).is_err());
}
#[test]
fn rejects_invalid_dns_mode_and_list_items() {
    let value =
        serde_yaml::from_str::<Value>("dns:\n  enhanced-mode: hosts\n  nameserver: [8.8.8.8]\n")
            .unwrap();
    assert!(validate_config(&value).is_err());
    let value = serde_yaml::from_str::<Value>("dns:\n  nameserver: [8]\n").unwrap();
    assert!(validate_config(&value).is_err());
}
#[test]
fn treats_ipv6_listener_as_a_port_conflict() {
    let _guard = network_test_guard();
    let listener = TcpListener::bind(("::", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    #[cfg(windows)]
    {
        let listeners = windows_tcp_listener_diagnostics(port, None).unwrap();
        assert!(listeners.iter().any(|entry| {
            entry.address_family == "ipv6"
                && entry.local_port == port
                && entry.state == "listen"
                && entry.owning_pid == Some(std::process::id())
        }));
        assert!(windows_tcp_listener_uses_port(port).unwrap());
    }
    assert!(!port_is_available(port).unwrap());
}
#[test]
fn treats_ipv4_listener_as_a_port_conflict() {
    let _guard = network_test_guard();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    #[cfg(windows)]
    {
        let listeners = windows_tcp_listener_diagnostics(port, None).unwrap();
        assert!(listeners.iter().any(|entry| {
            entry.address_family == "ipv4"
                && entry.local_address == "127.0.0.1"
                && entry.local_port == port
                && entry.owning_pid == Some(std::process::id())
        }));
    }
    assert!(!port_is_available(port).unwrap());
}
#[test]
fn detects_a_listener_owned_by_the_managed_pid() {
    let _guard = network_test_guard();
    let listener = TcpListener::bind(("::1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    #[cfg(windows)]
    assert!(
        windows_tcp_listener_diagnostics(port, Some(std::process::id()))
            .unwrap()
            .iter()
            .any(|entry| entry.owner == ListenerOwner::MioProxyManaged)
    );
}
#[test]
fn unknown_listener_pid_is_occupied_and_never_managed() {
    assert_eq!(listener_owner(None, Some(42)), ListenerOwner::Unknown);
    assert_eq!(listener_owner(Some(43), Some(42)), ListenerOwner::External);
}
#[test]
fn skips_three_consecutive_occupied_ports() {
    let selected = scan_available_port(20_000, |port| Ok(port >= 20_003)).unwrap();
    assert_eq!(selected, Some(20_003));
}
#[test]
fn commits_actual_port_only_after_health() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-runtime-listener-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&data_dir).unwrap();
    assert_eq!(actual_runtime_mixed_port_at(&data_dir), None);
    commit_actual_runtime_mixed_port_at(&data_dir, 7893).unwrap();
    assert_eq!(actual_runtime_mixed_port_at(&data_dir), Some(7893));
    clear_actual_runtime_mixed_port_at(&data_dir).unwrap();
    assert_eq!(actual_runtime_mixed_port_at(&data_dir), None);
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn selects_a_different_port_when_ipv6_owns_the_preferred_port() {
    let _guard = network_test_guard();
    let listener = TcpListener::bind(("::", 0)).unwrap();
    let preferred = listener.local_addr().unwrap().port();
    let selected = select_available_port(preferred).unwrap();
    assert_ne!(selected, preferred);
}
#[test]
fn records_the_selected_runtime_mixed_port() {
    let _guard = network_test_guard();
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-runtime-port-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&data_dir).unwrap();
    let occupied = TcpListener::bind(("::", 0)).unwrap();
    let preferred = occupied.local_addr().unwrap().port();
    let controller_probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let controller_port = controller_probe.local_addr().unwrap().port();
    drop(controller_probe);
    fs::write(
        data_dir.join("config.yaml"),
        format!("mixed-port: {preferred}\nproxies: []\nproxy-groups: []\nrules: []\n"),
    )
    .unwrap();
    let selected = prepare_runtime_resources_at(
        &data_dir.join("config.yaml"),
        &format!("127.0.0.1:{controller_port}"),
        "test-secret",
    )
    .unwrap();
    assert_ne!(selected, preferred);
    assert_eq!(runtime_mixed_port_at(&data_dir), Some(selected));
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn runtime_tun_layer_preserves_source_and_local_override() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-config-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let profiles_dir = data_dir.join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    let source_path = profiles_dir.join("profile.yaml");
    let source = "mixed-port: 7890\ntun:\n  enable: true\nproxies: []\nproxy-groups: []\nrules: [MATCH,DIRECT]\n";
    fs::write(&source_path, source).unwrap();
    fs::write(
        data_dir.join("profiles.json"),
        serde_json::to_vec(&serde_json::json!([{
            "id": "profile-1",
            "name": "Layering",
            "url": "https://example.invalid/profile",
            "filePath": source_path,
        }]))
        .unwrap(),
    )
    .unwrap();
    let override_path = data_dir.join("local-override.yaml");
    let local_override = "dns:\n  enable: false\n  nameserver: [system]\n";
    fs::write(&override_path, local_override).unwrap();
    let off = build_value_at(&data_dir, "profile-1").unwrap();
    assert_eq!(off.value["tun"]["enable"].as_bool(), Some(false));
    set_tun_enabled_at(&data_dir, true).unwrap();
    let both = build_value_at(&data_dir, "profile-1").unwrap();
    assert_eq!(both.value["mixed-port"].as_i64(), Some(7890));
    assert_eq!(both.value["tun"]["enable"].as_bool(), Some(true));
    assert_eq!(both.value["tun"]["auto-route"].as_bool(), Some(true));
    set_tun_enabled_at(&data_dir, false).unwrap();
    let proxy_only = build_value_at(&data_dir, "profile-1").unwrap();
    assert_eq!(proxy_only.value["mixed-port"].as_i64(), Some(7890));
    assert_eq!(proxy_only.value["tun"]["enable"].as_bool(), Some(false));
    assert_eq!(fs::read_to_string(&override_path).unwrap(), local_override);
    assert_eq!(fs::read_to_string(&source_path).unwrap(), source);
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn preserves_failed_runtime_artifacts_without_leaking_summary_secrets() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-runtime-diagnostics-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(data_dir.join("profiles")).unwrap();
    let source_path = data_dir.join("profiles/profile.yaml");
    let source = "mixed-port: 7890\nrules: [MATCH,DIRECT]\n";
    let override_path = data_dir.join("local-override.yaml");
    let local_override = "dns:\n  nameserver: [system]\n";
    fs::write(&source_path, source).unwrap();
    fs::write(&override_path, local_override).unwrap();
    let last_known_good = r#"mixed-port: 7890
external-controller: 127.0.0.1:19090
secret: controller-secret-value
tun:
  enable: true
dns:
  enable: true
  nameserver: [system]
rules: [MATCH,DIRECT]
proxies:
  - name: node
    type: vless
    server: node.example.invalid
    port: 443
    uuid: 11111111-2222-3333-4444-555555555555
    password: proxy-password-value
proxy-groups:
  - name: PROXY
    type: select
    proxies: [node]
proxy-providers:
  airport:
    type: http
    url: https://subscription.example.invalid/private?token=subscription-token-value
listeners: []
"#;
    let candidate = last_known_good.replacen("enable: true", "enable: false", 1);
    fs::write(data_dir.join("config.yaml"), last_known_good).unwrap();
    let error = serde_json::json!({
        "message": "reload rejected for https://controller.example.invalid/private",
        "token": "body-token-value",
        "nested": {
            "uuid": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "password": "body-password-value",
            "secret": "body-secret-value"
        }
    })
    .to_string();
    preserve_failed_runtime_diagnostics_at(&data_dir, &candidate, "controller-reload", &error)
        .unwrap();
    let diagnostics_dir = data_dir.join("diagnostics");
    let artifact_dir = diagnostics_dir.join("last-runtime-reload-failure");
    assert_eq!(
        fs::read_to_string(data_dir.join("config.yaml")).unwrap(),
        last_known_good
    );
    assert_eq!(fs::read_to_string(&source_path).unwrap(), source);
    assert_eq!(fs::read_to_string(&override_path).unwrap(), local_override);
    assert_eq!(
        fs::read_to_string(artifact_dir.join("candidate.yaml")).unwrap(),
        candidate
    );
    assert_eq!(
        fs::read_to_string(artifact_dir.join("last-known-good.yaml")).unwrap(),
        last_known_good
    );
    assert!(artifact_dir.starts_with(data_dir.join("diagnostics")));
    let summary_text = fs::read_to_string(artifact_dir.join("summary.json")).unwrap();
    for sensitive in [
        "controller-secret-value",
        "proxy-password-value",
        "subscription-token-value",
        "https://subscription.example.invalid/private",
        "body-token-value",
        "body-password-value",
        "body-secret-value",
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        "https://controller.example.invalid/private",
    ] {
        assert!(!summary_text.contains(sensitive), "leaked {sensitive}");
    }
    let summary: serde_json::Value = serde_json::from_str(&summary_text).unwrap();
    assert_eq!(summary["stage"], "controller-reload");
    assert!(summary["error"]
        .as_str()
        .unwrap()
        .contains("reload rejected for ***"));
    assert_eq!(summary["tunEnable"]["lastKnownGood"], true);
    assert_eq!(summary["tunEnable"]["candidate"], false);
    for unchanged in [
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
        assert_eq!(summary["sections"][unchanged]["unchanged"], true);
    }
    assert_eq!(summary["secret"]["lastKnownGoodPresent"], true);
    assert_eq!(summary["secret"]["candidatePresent"], true);
    assert_eq!(summary["secret"]["unchanged"], true);
    let second_last_known_good = last_known_good
        .replace("controller-secret-value", "second-controller-secret")
        .replace("proxy-password-value", "second-proxy-password");
    let second_candidate = second_last_known_good.replacen("enable: true", "enable: false", 1);
    fs::write(data_dir.join("config.yaml"), &second_last_known_good).unwrap();
    preserve_failed_runtime_diagnostics_at(
        &data_dir,
        &second_candidate,
        "read-back-verification",
        "second rejection",
    )
    .unwrap();
    assert_eq!(fs::read_dir(&diagnostics_dir).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(artifact_dir.join("candidate.yaml")).unwrap(),
        second_candidate
    );
    assert_eq!(
        fs::read_to_string(artifact_dir.join("last-known-good.yaml")).unwrap(),
        second_last_known_good
    );
    let second_summary = fs::read_to_string(artifact_dir.join("summary.json")).unwrap();
    assert!(!second_summary.contains("controller-secret-value"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&second_summary).unwrap()["stage"],
        "read-back-verification"
    );
    let _ = fs::remove_dir_all(data_dir);
}
#[cfg(windows)]
#[test]
fn rejects_a_reparse_diagnostics_root_before_writing_artifacts() {
    let base = std::env::temp_dir().join(format!(
        "mioproxy-runtime-diagnostics-reparse-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let data_dir = base.join("data");
    let target = base.join("outside");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&target).unwrap();
    if std::os::windows::fs::symlink_dir(&target, data_dir.join("diagnostics")).is_err() {
        let _ = fs::remove_dir_all(base);
        return;
    }
    let error = preserve_failed_runtime_diagnostics_at(
        &data_dir,
        "tun:\n  enable: false\n",
        "controller-reload",
        "rejected",
    )
    .unwrap_err();
    assert!(error.contains("Reparse Point"));
    assert!(!target.join("last-runtime-reload-failure").exists());
    let _ = fs::remove_dir(data_dir.join("diagnostics"));
    let _ = fs::remove_dir_all(base);
}
#[test]
fn tun_off_candidate_uses_committed_active_base_not_updated_source() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-active-generation-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let profiles_dir = data_dir.join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    let source_path = profiles_dir.join("profile.yaml");
    let source = r#"mixed-port: 7890
tun:
  enable: false
dns:
  enable: true
  nameserver: [system]
proxies:
  - { name: node, type: socks5, server: 127.0.0.1, port: 1080 }
proxy-groups:
  - { name: PROXY, type: select, proxies: [node] }
rules: ['DOMAIN,old.example,PROXY', 'MATCH,DIRECT']
"#;
    fs::write(&source_path, source).unwrap();
    let registry_path = data_dir.join("profiles.json");
    let registry = serde_json::to_vec(&serde_json::json!([{
        "id": "profile-1",
        "name": "Pinned",
        "url": "https://example.invalid/profile",
        "filePath": source_path,
    }]))
    .unwrap();
    fs::write(&registry_path, &registry).unwrap();
    let override_path = data_dir.join("local-override.yaml");
    let local_override = "dns:\n  nameserver: [system]\n";
    fs::write(&override_path, local_override).unwrap();
    set_tun_enabled_at(&data_dir, true).unwrap();
    let built = build_value_at(&data_dir, "profile-1").unwrap();
    let starting_runtime = built.value.clone();
    assert_eq!(starting_runtime["tun"]["enable"].as_bool(), Some(true));
    let yaml = serde_yaml::to_string(&built.value).unwrap();
    commit_runtime_state_at(&data_dir, "profile-1", &built.base_value, &yaml).unwrap();
    let stable_before_off = fs::read(data_dir.join("config.yaml")).unwrap();
    let active_pointer_before_off = fs::read(data_dir.join("active-profile.json")).unwrap();
    let downloaded_source = source.replace("old.example", "new.example");
    fs::write(&source_path, &downloaded_source).unwrap();
    set_tun_enabled_at(&data_dir, false).unwrap();
    let candidate = active_runtime_value_at(&data_dir).unwrap().unwrap();
    assert_eq!(candidate["tun"]["enable"].as_bool(), Some(false));
    for key in [
        "dns",
        "proxies",
        "proxy-groups",
        "rules",
        "proxy-providers",
        "interface-name",
        "routing-mark",
        "listeners",
        "mixed-port",
        "external-controller",
    ] {
        assert_eq!(candidate[key], starting_runtime[key], "changed {key}");
    }
    assert_eq!(candidate["secret"].as_str(), Some(mihomo::secret()));
    assert!(candidate["rules"].as_sequence().unwrap()[0]
        .as_str()
        .unwrap()
        .contains("old.example"));
    validate_config(&candidate).unwrap();
    assert_eq!(fs::read_to_string(&source_path).unwrap(), downloaded_source);
    assert_eq!(fs::read_to_string(&override_path).unwrap(), local_override);
    assert_eq!(fs::read(&registry_path).unwrap(), registry);
    assert_eq!(
        fs::read(data_dir.join("config.yaml")).unwrap(),
        stable_before_off
    );
    assert_eq!(
        fs::read(data_dir.join("active-profile.json")).unwrap(),
        active_pointer_before_off
    );
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn restores_stable_config_without_tun_after_core_exit() {
    let data_dir = std::env::temp_dir().join(format!(
        "mioproxy-config-recovery-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(
        data_dir.join("config.yaml"),
        "mixed-port: 7890\ntun:\n  enable: true\nproxies: []\nproxy-groups: []\nrules: [MATCH,DIRECT]\n",
    )
    .unwrap();
    restore_active_runtime_config_at(&data_dir).unwrap();
    let restored = fs::read_to_string(data_dir.join("config.yaml")).unwrap();
    let value = serde_yaml::from_str::<Value>(&restored).unwrap();
    assert_eq!(value["tun"]["enable"].as_bool(), Some(false));
    assert_eq!(
        value["external-controller"].as_str(),
        Some(mihomo::CONTROLLER)
    );
    let _ = fs::remove_dir_all(data_dir);
}
#[test]
fn hex_encode_matches_lowercase_zero_padded_format() {
    assert_eq!(hex_encode(&[]), "");
    assert_eq!(hex_encode(&[0x00, 0x0f, 0x10, 0xab, 0xff]), "000f10abff");
    let bytes: Vec<u8> = (0u8..=255).collect();
    let expected: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(hex_encode(&bytes), expected);
}
#[test]
fn write_atomic_creates_parents_overwrites_and_leaves_no_temp_file() {
    let root = std::env::temp_dir().join(format!(
        "mioproxy-write-atomic-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let path = root.join("nested").join("state.json");
    write_atomic(&path, b"first").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"first");
    write_atomic(&path, b"second-longer").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"second-longer");
    write_atomic(&path, b"x").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"x");
    let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
    let _ = fs::remove_dir_all(root);
}
