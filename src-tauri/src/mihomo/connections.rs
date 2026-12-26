use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::AppHandle;

use super::{api_delete, api_get, controller::ensure_managed_core, encode_path_segment};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionMetadata {
    #[serde(default)]
    pub network: String,
    #[serde(default)]
    pub host: String,
    // Mihomo spells these `destinationIP`/`sourceIP`; without the aliases the
    // values fall into `extra` and the fields the UI reads stay empty.
    #[serde(default, alias = "destinationIP")]
    pub destination_ip: String,
    #[serde(default)]
    pub destination_port: String,
    #[serde(default, alias = "sourceIP")]
    pub source_ip: String,
    #[serde(default)]
    pub source_port: String,
    #[serde(default)]
    pub process: String,
    #[serde(default)]
    pub process_path: String,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    pub id: String,
    #[serde(default)]
    pub metadata: ConnectionMetadata,
    #[serde(default)]
    pub upload: u64,
    #[serde(default)]
    pub download: u64,
    #[serde(default)]
    pub start: String,
    #[serde(default)]
    pub chains: Vec<String>,
    #[serde(default)]
    pub rule: String,
    #[serde(default)]
    pub rule_payload: String,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionsResponse {
    #[serde(default)]
    pub download_total: u64,
    #[serde(default)]
    pub upload_total: u64,
    #[serde(default, deserialize_with = "deserialize_connections")]
    pub connections: Vec<Connection>,
    #[serde(default)]
    pub memory: Option<u64>,
}

fn deserialize_connections<'de, D>(deserializer: D) -> Result<Vec<Connection>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Vec<Connection>>::deserialize(deserializer)?.unwrap_or_default())
}

#[tauri::command]
pub async fn mihomo_connections() -> Result<ConnectionsResponse, crate::error::AppError> {
    let value = api_get("/connections").await?;
    serde_json::from_value(value)
        .map_err(|error| format!("解析 Mihomo connections 失败：{error}"))
        .map_err(crate::error::AppError::core)
}

#[tauri::command]
pub async fn mihomo_close_connection(
    app: AppHandle,
    id: String,
) -> Result<(), crate::error::AppError> {
    ensure_managed_core(&app).await?;
    api_delete(&format!("/connections/{}", encode_path_segment(&id)))
        .await
        .map(|_| ())
        .map_err(crate::error::AppError::core)
}

#[tauri::command]
pub async fn mihomo_close_all_connections(app: AppHandle) -> Result<(), crate::error::AppError> {
    ensure_managed_core(&app).await?;
    api_delete("/connections")
        .await
        .map(|_| ())
        .map_err(crate::error::AppError::core)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_controller_connection_shape() {
        let response: ConnectionsResponse = serde_json::from_value(serde_json::json!({
            "downloadTotal": 14200000,
            "uploadTotal": 1200,
            "memory": 25874432,
            "connections": [{
                "id": "connection-1",
                "metadata": {
                    "network": "tcp",
                    "host": "chatgpt.com",
                    "destinationIP": "104.18.0.1",
                    "destinationPort": "443",
                    "process": "chrome.exe",
                    "processPath": "C:/Program Files/Google/Chrome/chrome.exe"
                },
                "download": 14000000,
                "upload": 200000,
                "chains": ["HK-01"],
                "rule": "DOMAIN-SUFFIX",
                "rulePayload": "chatgpt.com"
            }]
        }))
        .expect("valid Mihomo connections payload");

        assert_eq!(response.connections.len(), 1);
        assert_eq!(
            response.connections[0].metadata.destination_ip,
            "104.18.0.1"
        );
        assert_eq!(response.connections[0].metadata.host, "chatgpt.com");
        assert_eq!(response.connections[0].metadata.process, "chrome.exe");
        assert_eq!(response.connections[0].chains, ["HK-01"]);
        assert_eq!(response.connections[0].rule_payload, "chatgpt.com");
        assert_eq!(response.memory, Some(25874432));
    }

    #[test]
    fn treats_null_connections_as_empty() {
        let response: ConnectionsResponse = serde_json::from_value(serde_json::json!({
            "downloadTotal": 0,
            "uploadTotal": 0,
            "connections": null
        }))
        .expect("valid empty Mihomo connections payload");

        assert!(response.connections.is_empty());
    }

    #[test]
    fn source_ip_alias_and_unknown_fields_are_preserved() {
        let connection: Connection = serde_json::from_value(serde_json::json!({
            "id": "connection-2",
            "metadata": {
                "sourceIP": "127.0.0.1",
                "sourcePort": "51234",
                "type": "HTTPS",
                "inboundName": "mixed"
            },
            "providerChains": ["provider-a"]
        }))
        .expect("valid connection payload");

        assert_eq!(connection.metadata.source_ip, "127.0.0.1");
        assert_eq!(connection.metadata.source_port, "51234");
        assert_eq!(connection.metadata.extra["type"], "HTTPS");
        assert_eq!(connection.metadata.extra["inboundName"], "mixed");
        assert_eq!(connection.extra["providerChains"][0], "provider-a");
        // Serialized names stay camelCase for the frontend.
        let serialized = serde_json::to_value(&connection).unwrap();
        assert_eq!(serialized["metadata"]["sourceIp"], "127.0.0.1");
        assert_eq!(serialized["metadata"]["destinationIp"], "");
    }

    #[test]
    fn missing_fields_default_but_id_is_required() {
        let response: ConnectionsResponse =
            serde_json::from_value(serde_json::json!({})).expect("empty payload defaults");
        assert_eq!(response.download_total, 0);
        assert_eq!(response.upload_total, 0);
        assert!(response.connections.is_empty());
        assert_eq!(response.memory, None);

        let missing_id: Result<Connection, _> =
            serde_json::from_value(serde_json::json!({"upload": 1}));
        assert!(missing_id.is_err());
    }
}
