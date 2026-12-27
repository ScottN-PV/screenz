use std::collections::BTreeMap;

use crate::json::Value;

/// Current MCP specification revision (stateless per-request `_meta` + `server/discover`).
pub const PROTOCOL_VERSION_MODERN: &str = "2026-07-28";

/// Legacy initialize-handshake MCP protocol revisions accepted for backward compatibility.
pub const LEGACY_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// All MCP protocol revisions supported by this dual-era server, newest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[
    "2026-07-28",
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
    pub instructions: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolAnnotations {
    pub title: Option<String>,
    pub read_only_hint: Option<bool>,
    pub destructive_hint: Option<bool>,
    pub idempotent_hint: Option<bool>,
    pub open_world_hint: Option<bool>,
}

impl ToolAnnotations {
    pub fn to_value(&self) -> Value {
        let mut map = BTreeMap::new();
        if let Some(t) = &self.title {
            map.insert("title".into(), Value::Str(t.clone()));
        }
        if let Some(b) = self.read_only_hint {
            map.insert("readOnlyHint".into(), Value::Bool(b));
        }
        if let Some(b) = self.destructive_hint {
            map.insert("destructiveHint".into(), Value::Bool(b));
        }
        if let Some(b) = self.idempotent_hint {
            map.insert("idempotentHint".into(), Value::Bool(b));
        }
        if let Some(b) = self.open_world_hint {
            map.insert("openWorldHint".into(), Value::Bool(b));
        }
        Value::Object(map)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolDef {
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub input_schema: Value,
    pub annotations: Option<ToolAnnotations>,
}

impl ToolDef {
    pub fn to_value(&self) -> Value {
        self.to_value_for_version(None)
    }

    /// Serializes this tool definition, omitting fields not defined by older MCP protocol
    /// revisions (`2024-11-05` had neither `title` nor `annotations`; `2025-03-26` added
    /// `annotations` but not `Tool.title`).
    pub fn to_value_for_version(&self, version: Option<&str>) -> Value {
        let include_title = !matches!(version, Some("2024-11-05" | "2025-03-26"));
        let include_annotations = !matches!(version, Some("2024-11-05"));
        let mut map = BTreeMap::new();
        map.insert("name".into(), Value::Str(self.name.clone()));
        if include_title && let Some(t) = &self.title {
            map.insert("title".into(), Value::Str(t.clone()));
        }
        map.insert("description".into(), Value::Str(self.description.clone()));
        map.insert("inputSchema".into(), self.input_schema.clone());
        if include_annotations && let Some(ann) = &self.annotations {
            map.insert("annotations".into(), ann.to_value());
        }
        Value::Object(map)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentBlock {
    Text(String),
    Image {
        data_base64: String,
        mime_type: String,
    },
}

impl ContentBlock {
    pub fn to_value(&self) -> Value {
        match self {
            Self::Text(text) => Value::object([
                ("type", Value::Str("text".into())),
                ("text", Value::Str(text.clone())),
            ]),
            Self::Image {
                data_base64,
                mime_type,
            } => Value::object([
                ("type", Value::Str("image".into())),
                ("data", Value::Str(data_base64.clone())),
                ("mimeType", Value::Str(mime_type.clone())),
            ]),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolResult {
    pub content: Vec<ContentBlock>,
    pub is_error: bool,
}

impl ToolResult {
    pub fn ok(content: Vec<ContentBlock>) -> Self {
        Self {
            content,
            is_error: false,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![ContentBlock::Text(message.into())],
            is_error: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallOutcome {
    Result(ToolResult),
    UnknownTool,
}

pub trait ToolBackend {
    fn server_info(&self) -> ServerInfo;
    fn list_tools(&self) -> Vec<ToolDef>;
    fn call_tool(&mut self, name: &str, arguments: &BTreeMap<String, Value>) -> CallOutcome;
}
