use std::fmt;

use serde::{Deserialize, Serialize};

pub const API_VERSION: &str = "v1";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthResponse {
    pub api_version: String,
    pub request_id: String,
    pub status: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MeResponse {
    pub api_version: String,
    pub request_id: String,
    pub identity: Identity,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Identity {
    pub id: String,
    pub role: String,
    pub timezone: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GameReflectionAdviceRequest {
    pub boss: String,
    pub floor_number: u32,
    pub avoidance: u8,
    pub vulnerability: u8,
    pub avoidance_label: String,
    pub vulnerability_label: String,
}

impl fmt::Debug for GameReflectionAdviceRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GameReflectionAdviceRequest")
            .field("boss", &self.boss)
            .field("floor_number", &self.floor_number)
            .field("avoidance", &self.avoidance)
            .field("vulnerability", &self.vulnerability)
            .field("choice_labels", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameReflectionAdviceResponse {
    pub api_version: String,
    pub request_id: String,
    pub choice: String,
    pub reason: String,
}

impl fmt::Debug for GameReflectionAdviceResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GameReflectionAdviceResponse")
            .field("api_version", &self.api_version)
            .field("request_id", &self.request_id)
            .field("choice", &self.choice)
            .field("reason", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserDataRestoreResponse {
    pub api_version: String,
    pub request_id: String,
    /// How many records each archive section restored, in restore order.
    pub counts: Vec<RestoredSection>,
}

/// One of something named in the plural: "memories" becomes "memory", "todos" becomes "todo".
fn singular(plural: &str) -> String {
    if let Some(stem) = plural.strip_suffix("ies") {
        format!("{stem}y")
    } else {
        plural.strip_suffix('s').unwrap_or(plural).to_owned()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoredSection {
    pub section: String,
    pub count: usize,
}

impl UserDataRestoreResponse {
    /// One line for people: the sections that held anything, e.g. "Restored 2 conversations and
    /// 3 todos."
    pub fn describe(&self) -> String {
        let parts = self
            .counts
            .iter()
            .filter(|restored| restored.count > 0)
            .map(|restored| {
                let name = restored.section.replace('_', " ");
                let name = match restored.count {
                    1 => singular(&name),
                    _ => name,
                };
                format!("{} {name}", restored.count)
            })
            .collect::<Vec<_>>();
        match parts.as_slice() {
            [] => "Restored an empty archive.".to_owned(),
            [only] => format!("Restored {only}."),
            [rest @ .., last] => format!("Restored {} and {last}.", rest.join(", ")),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeleteAccountRequest {
    pub confirmation: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandsResponse {
    pub api_version: String,
    pub request_id: String,
    pub commands: Vec<Command>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Command {
    pub name: String,
    pub usage: String,
    pub argument_policy: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExecuteRequest {
    pub input: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_transport: Option<String>,
}

impl fmt::Debug for ExecuteRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExecuteRequest")
            .field("input", &"[REDACTED]")
            .field("delivery_transport", &self.delivery_transport)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecuteResponse {
    pub api_version: String,
    pub request_id: String,
    pub outcome: String,
    pub approvals: Vec<Approval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<Artifact>,
}

impl fmt::Debug for ExecuteResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExecuteResponse")
            .field("api_version", &self.api_version)
            .field("request_id", &self.request_id)
            .field("outcome", &"[REDACTED]")
            .field("approvals", &"[REDACTED]")
            .field("artifact", &self.artifact)
            .finish()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Approval {
    pub id: String,
    pub display: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Artifact {
    pub file_name: String,
    pub media_type: String,
    pub size_bytes: usize,
    pub data_base64: String,
}

impl fmt::Debug for Artifact {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Artifact")
            .field("file_name", &self.file_name)
            .field("media_type", &self.media_type)
            .field("size_bytes", &self.size_bytes)
            .field("data_base64", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorResponse {
    pub api_version: String,
    pub request_id: String,
    pub error: Error,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Error {
    pub code: String,
    pub class: String,
    pub message: String,
}
