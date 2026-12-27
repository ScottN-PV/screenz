use std::collections::BTreeMap;

use crate::{
    json::{self, Value},
    types::{
        CallOutcome, LEGACY_PROTOCOL_VERSIONS, PROTOCOL_VERSION_MODERN,
        SUPPORTED_PROTOCOL_VERSIONS, ServerInfo, ToolBackend, ToolResult,
    },
};

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
pub const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

const CACHE_TTL_MS: i64 = 300_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Era {
    Modern,
    Legacy,
}

pub struct Server<B: ToolBackend> {
    backend: B,
    legacy_version: Option<String>,
    initialized_notified: bool,
}

impl<B: ToolBackend> Server<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            legacy_version: None,
            initialized_notified: false,
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    pub fn legacy_version(&self) -> Option<&str> {
        self.legacy_version.as_deref()
    }

    pub fn initialized_notified(&self) -> bool {
        self.initialized_notified
    }

    pub(crate) fn unreadable_error_id(&self) -> Option<Value> {
        // MCP 2025-11-25 and 2026-07-28 omit `id` when unreadable; older JSON-RPC 2.0 /
        // pre-2025-11-25 revisions expect `"id": null`.
        if matches!(
            self.legacy_version.as_deref(),
            Some("2024-11-05" | "2025-03-26" | "2025-06-18")
        ) {
            Some(Value::Null)
        } else {
            None
        }
    }

    /// Processes one newline-delimited JSON-RPC 2.0 message.
    /// Returns `None` for blank lines or JSON-RPC notifications (no reply MUST be sent),
    /// and `Some(single_line_json)` for requests and protocol errors.
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let trimmed = line.trim_matches([' ', '\t', '\r', '\n']);
        if trimmed.is_empty() {
            return None;
        }
        let parsed = match json::parse(trimmed) {
            Ok(v) => v,
            Err(e) => {
                return Some(error_json(
                    self.unreadable_error_id(),
                    PARSE_ERROR,
                    &format!("Parse error: {e}"),
                    None,
                ));
            }
        };
        self.handle_value(parsed).map(|v| v.to_json())
    }

    pub fn handle_value(&mut self, msg: Value) -> Option<Value> {
        let Some(obj) = msg.as_object() else {
            let reason = if matches!(msg, Value::Array(_)) {
                "Invalid Request: JSON-RPC batch arrays are not supported"
            } else {
                "Invalid Request: expected a JSON object"
            };
            return Some(error_value(
                self.unreadable_error_id(),
                INVALID_REQUEST,
                reason,
                None,
            ));
        };

        let id = match obj.get("id") {
            None => None,
            Some(v @ (Value::Str(_) | Value::Int(_))) => Some(v.clone()),
            Some(_) => {
                return Some(error_value(
                    self.unreadable_error_id(),
                    INVALID_REQUEST,
                    "Invalid Request: 'id' must be a string or integer",
                    None,
                ));
            }
        };

        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(error_value(
                id.or_else(|| self.unreadable_error_id()),
                INVALID_REQUEST,
                "Invalid Request: 'jsonrpc' must be \"2.0\"",
                None,
            ));
        }

        let Some(method) = obj
            .get("method")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
        else {
            return Some(error_value(
                id.or_else(|| self.unreadable_error_id()),
                INVALID_REQUEST,
                "Invalid Request: 'method' must be a non-empty string",
                None,
            ));
        };

        let empty_params = BTreeMap::new();
        let params = match obj.get("params") {
            None | Some(Value::Null) => &empty_params,
            Some(Value::Object(map)) => map,
            Some(_) => {
                id.as_ref()?;
                return Some(error_value(
                    id,
                    INVALID_PARAMS,
                    "Invalid params: expected a JSON object",
                    None,
                ));
            }
        };

        // JSON-RPC notifications have no `id` and MUST NOT receive a response.
        let Some(req_id) = id else {
            self.handle_notification(method);
            return None;
        };

        Some(self.handle_request(req_id, method, params))
    }

    fn handle_notification(&mut self, method: &str) {
        if method == "notifications/initialized" {
            self.initialized_notified = true;
        }
        // All other notifications (notifications/cancelled, notifications/progress,
        // notifications/roots/list_changed, etc.) are tolerated without a response.
    }

    fn handle_request(
        &mut self,
        id: Value,
        method: &str,
        params: &BTreeMap<String, Value>,
    ) -> Value {
        match method {
            "initialize" => self.handle_initialize(id, params),
            "server/discover" => self.handle_discover(id, params),
            "ping" => self.handle_ping(id, params),
            "tools/list" => self.handle_tools_list(id, params),
            "tools/call" => self.handle_tools_call(id, params),
            other => {
                if has_modern_meta(params)
                    && let Err(err) = validate_modern_meta(params, &id)
                {
                    return err;
                }
                error_value(
                    Some(id),
                    METHOD_NOT_FOUND,
                    &format!("Method not found: {other}"),
                    None,
                )
            }
        }
    }

    fn handle_initialize(&mut self, id: Value, params: &BTreeMap<String, Value>) -> Value {
        let Some(requested) = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        else {
            return error_value(
                Some(id),
                INVALID_PARAMS,
                "Invalid params: 'protocolVersion' must be a non-empty string",
                None,
            );
        };

        let negotiated = if LEGACY_PROTOCOL_VERSIONS.contains(&requested) {
            requested
        } else {
            LEGACY_PROTOCOL_VERSIONS[0]
        };
        self.legacy_version = Some(negotiated.to_string());

        let info = self.backend.server_info();
        let result = Value::object([
            ("protocolVersion", Value::Str(negotiated.to_string())),
            ("capabilities", capabilities_value()),
            ("serverInfo", server_info_value(&info)),
            ("instructions", Value::Str(info.instructions)),
        ]);
        result_value(id, result)
    }

    fn handle_discover(&mut self, id: Value, params: &BTreeMap<String, Value>) -> Value {
        if let Err(err) = validate_modern_meta(params, &id) {
            return err;
        }
        let info = self.backend.server_info();
        let supported = SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .map(|&v| Value::Str(v.to_string()))
            .collect();
        let result = Value::object([
            ("resultType", Value::Str("complete".into())),
            ("supportedVersions", Value::Array(supported)),
            ("capabilities", capabilities_value()),
            ("_meta", response_meta_value(&info)),
            ("instructions", Value::Str(info.instructions)),
            ("ttlMs", Value::Int(CACHE_TTL_MS)),
            ("cacheScope", Value::Str("private".into())),
        ]);
        result_value(id, result)
    }

    fn handle_ping(&self, id: Value, params: &BTreeMap<String, Value>) -> Value {
        // MCP 2026-07-28 removed `ping`; legacy revisions (2025-11-25 and earlier) support it.
        if has_modern_meta(params) {
            if let Err(err) = validate_modern_meta(params, &id) {
                return err;
            }
            return error_value(
                Some(id),
                METHOD_NOT_FOUND,
                "Method not found: ping was removed in protocol revision 2026-07-28",
                None,
            );
        }
        result_value(id, Value::Object(BTreeMap::new()))
    }

    fn select_era(&self, id: &Value, params: &BTreeMap<String, Value>) -> Result<Era, Value> {
        if has_modern_meta(params) {
            validate_modern_meta(params, id)?;
            return Ok(Era::Modern);
        }
        if self.legacy_version.is_some() {
            return Ok(Era::Legacy);
        }
        Err(error_value(
            Some(id.clone()),
            INVALID_PARAMS,
            "Missing required _meta fields (io.modelcontextprotocol/protocolVersion, io.modelcontextprotocol/clientCapabilities) or prior initialize handshake",
            None,
        ))
    }

    fn handle_tools_list(&self, id: Value, params: &BTreeMap<String, Value>) -> Value {
        let era = match self.select_era(&id, params) {
            Ok(era) => era,
            Err(err) => return err,
        };
        if let Some(cursor) = params.get("cursor")
            && !matches!(cursor, Value::Null)
        {
            return error_value(Some(id), INVALID_PARAMS, "Invalid cursor", None);
        }
        let tool_ver = match era {
            Era::Modern => None,
            Era::Legacy => self.legacy_version.as_deref(),
        };
        let tools: Vec<Value> = self
            .backend
            .list_tools()
            .into_iter()
            .map(|t| t.to_value_for_version(tool_ver))
            .collect();
        let result = match era {
            Era::Modern => {
                let info = self.backend.server_info();
                Value::object([
                    ("resultType", Value::Str("complete".into())),
                    ("tools", Value::Array(tools)),
                    ("ttlMs", Value::Int(CACHE_TTL_MS)),
                    ("cacheScope", Value::Str("private".into())),
                    ("_meta", response_meta_value(&info)),
                ])
            }
            Era::Legacy => Value::object([("tools", Value::Array(tools))]),
        };
        result_value(id, result)
    }

    fn handle_tools_call(&mut self, id: Value, params: &BTreeMap<String, Value>) -> Value {
        let era = match self.select_era(&id, params) {
            Ok(era) => era,
            Err(err) => return err,
        };
        let Some(name) = params
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
        else {
            return error_value(
                Some(id),
                INVALID_PARAMS,
                "Invalid params for tools/call: 'name' must be a non-empty string",
                None,
            );
        };
        let empty_args = BTreeMap::new();
        let args = match params.get("arguments") {
            None | Some(Value::Null) => &empty_args,
            Some(Value::Object(map)) => map,
            Some(_) => {
                return error_value(
                    Some(id),
                    INVALID_PARAMS,
                    "Invalid params for tools/call: 'arguments' must be an object",
                    None,
                );
            }
        };

        match self.backend.call_tool(name, args) {
            CallOutcome::UnknownTool => error_value(
                Some(id),
                INVALID_PARAMS,
                &format!("Unknown tool: {name}"),
                None,
            ),
            CallOutcome::Result(res) => {
                let result = tool_result_value(res, era, &self.backend.server_info());
                result_value(id, result)
            }
        }
    }
}

fn has_modern_meta(params: &BTreeMap<String, Value>) -> bool {
    let Some(Value::Object(meta)) = params.get("_meta") else {
        return false;
    };
    meta.contains_key(META_PROTOCOL_VERSION)
        || meta.contains_key(META_CLIENT_CAPABILITIES)
        || meta.contains_key(META_CLIENT_INFO)
}

fn validate_modern_meta(params: &BTreeMap<String, Value>, id: &Value) -> Result<(), Value> {
    let Some(Value::Object(meta)) = params.get("_meta") else {
        return Err(error_value(
            Some(id.clone()),
            INVALID_PARAMS,
            "Missing required '_meta' object with protocol metadata",
            None,
        ));
    };

    let Some(version) = meta
        .get(META_PROTOCOL_VERSION)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
    else {
        return Err(error_value(
            Some(id.clone()),
            INVALID_PARAMS,
            "Missing or invalid '_meta[\"io.modelcontextprotocol/protocolVersion\"]'",
            None,
        ));
    };

    if version != PROTOCOL_VERSION_MODERN {
        let data = Value::object([
            (
                "supported",
                Value::Array(
                    SUPPORTED_PROTOCOL_VERSIONS
                        .iter()
                        .map(|&v| Value::Str(v.to_string()))
                        .collect(),
                ),
            ),
            ("requested", Value::Str(version.to_string())),
        ]);
        return Err(error_value(
            Some(id.clone()),
            UNSUPPORTED_PROTOCOL_VERSION,
            "Unsupported protocol version",
            Some(data),
        ));
    }

    if !matches!(meta.get(META_CLIENT_CAPABILITIES), Some(Value::Object(_))) {
        return Err(error_value(
            Some(id.clone()),
            INVALID_PARAMS,
            "Missing or invalid '_meta[\"io.modelcontextprotocol/clientCapabilities\"]'",
            None,
        ));
    }

    Ok(())
}

fn capabilities_value() -> Value {
    Value::object([("tools", Value::Object(BTreeMap::new()))])
}

fn server_info_value(info: &ServerInfo) -> Value {
    Value::object([
        ("name", Value::Str(info.name.clone())),
        ("version", Value::Str(info.version.clone())),
    ])
}

fn response_meta_value(info: &ServerInfo) -> Value {
    Value::object([(META_SERVER_INFO, server_info_value(info))])
}

fn tool_result_value(res: ToolResult, era: Era, info: &ServerInfo) -> Value {
    let content = Value::Array(res.content.iter().map(|b| b.to_value()).collect());
    match era {
        Era::Modern => Value::object([
            ("resultType", Value::Str("complete".into())),
            ("content", content),
            ("isError", Value::Bool(res.is_error)),
            ("_meta", response_meta_value(info)),
        ]),
        Era::Legacy => {
            Value::object([("content", content), ("isError", Value::Bool(res.is_error))])
        }
    }
}

fn result_value(id: Value, result: Value) -> Value {
    Value::object([
        ("jsonrpc", Value::Str("2.0".into())),
        ("id", id),
        ("result", result),
    ])
}

pub(crate) fn error_value(
    id: Option<Value>,
    code: i64,
    message: &str,
    data: Option<Value>,
) -> Value {
    let mut err = BTreeMap::new();
    err.insert("code".into(), Value::Int(code));
    err.insert("message".into(), Value::Str(message.to_string()));
    if let Some(d) = data {
        err.insert("data".into(), d);
    }
    let mut resp = BTreeMap::new();
    resp.insert("jsonrpc".into(), Value::Str("2.0".into()));
    if let Some(id_val) = id {
        resp.insert("id".into(), id_val);
    }
    resp.insert("error".into(), Value::Object(err));
    Value::Object(resp)
}

pub(crate) fn error_json(
    id: Option<Value>,
    code: i64,
    message: &str,
    data: Option<Value>,
) -> String {
    error_value(id, code, message, data).to_json()
}
