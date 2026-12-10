//! ACP (Agent Client Protocol) JSON-RPC 2.0 harness and OpenCode-compatible SSE mapper.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::{Child, Command};

/// JSON-RPC 2.0 protocol version string.
pub const JSONRPC_VERSION: &str = "2.0";

/// Errors produced by ACP configuration, framing, or event mapping.
#[derive(Debug, Error)]
pub enum AcpError {
    /// Underlying I/O failure when spawning or communicating with the ACP process.
    #[error("ACP I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization failure.
    #[error("ACP JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Malformed or unsupported JSON-RPC 2.0 envelope.
    #[error("invalid ACP JSON-RPC message: {0}")]
    InvalidMessage(String),

    /// JSON-RPC 2.0 error returned by the ACP agent.
    #[error("ACP RPC error ({code}): {message}")]
    RpcError {
        code: i64,
        message: String,
        data: Option<Value>,
    },
}

/// Configuration for spawning an ACP-compatible agent subprocess.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpConfig {
    /// Path or executable name of the ACP agent binary.
    pub binary_path: PathBuf,
    /// CLI arguments passed to the ACP agent binary.
    #[serde(default)]
    pub args: Vec<String>,
    /// Environment variables injected into the subprocess.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional working directory for the subprocess.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
}

impl AcpConfig {
    /// Creates a new [`AcpConfig`] for the given binary path.
    pub fn new(binary_path: impl Into<PathBuf>) -> Self {
        Self {
            binary_path: binary_path.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
        }
    }

    /// Appends CLI arguments to the configuration.
    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Inserts an environment variable for the ACP subprocess.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Sets the working directory for the ACP subprocess.
    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Builds a `tokio::process::Command` configured with piped stdin/stdout.
    pub fn to_command(&self) -> Command {
        let mut cmd = Command::new(&self.binary_path);
        cmd.args(&self.args)
            .envs(&self.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }

        cmd
    }

    /// Spawns the configured ACP subprocess.
    pub fn spawn(&self) -> Result<Child, AcpError> {
        Ok(self.to_command().spawn()?)
    }
}

/// JSON-RPC 2.0 request/response identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JsonRpcId {
    Number(i64),
    String(String),
}

impl From<i64> for JsonRpcId {
    fn from(value: i64) -> Self {
        Self::Number(value)
    }
}

impl From<String> for JsonRpcId {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for JsonRpcId {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// JSON-RPC 2.0 request message (expects a response with matching `id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRequest {
    pub jsonrpc: String,
    pub id: JsonRpcId,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// JSON-RPC 2.0 response message (either `result` or `error` is set).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpResponse {
    pub jsonrpc: String,
    pub id: JsonRpcId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

/// JSON-RPC 2.0 notification message (no `id`, no response expected).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpNotification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// A JSON-RPC 2.0 message exchanged over the ACP stdio transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpMessage {
    Request(AcpRequest),
    Response(AcpResponse),
    Notification(AcpNotification),
}

impl AcpMessage {
    /// Constructs a JSON-RPC 2.0 request.
    pub fn request(
        id: impl Into<JsonRpcId>,
        method: impl Into<String>,
        params: Option<Value>,
    ) -> Self {
        Self::Request(AcpRequest {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: id.into(),
            method: method.into(),
            params,
        })
    }

    /// Constructs a successful JSON-RPC 2.0 response.
    pub fn response_ok(id: impl Into<JsonRpcId>, result: Value) -> Self {
        Self::Response(AcpResponse {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: id.into(),
            result: Some(result),
            error: None,
        })
    }

    /// Constructs an error JSON-RPC 2.0 response.
    pub fn response_err(
        id: impl Into<JsonRpcId>,
        code: i64,
        message: impl Into<String>,
        data: Option<Value>,
    ) -> Self {
        Self::Response(AcpResponse {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: id.into(),
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data,
            }),
        })
    }

    /// Constructs a JSON-RPC 2.0 notification.
    pub fn notification(method: impl Into<String>, params: Option<Value>) -> Self {
        Self::Notification(AcpNotification {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: method.into(),
            params,
        })
    }

    /// Parses a single newline-delimited JSON-RPC 2.0 message.
    pub fn from_json_str(raw: &str) -> Result<Self, AcpError> {
        let value: Value = serde_json::from_str(raw.trim())?;
        Self::from_value(value)
    }

    /// Converts a [`serde_json::Value`] into a validated [`AcpMessage`].
    pub fn from_value(value: Value) -> Result<Self, AcpError> {
        let obj = value
            .as_object()
            .ok_or_else(|| AcpError::InvalidMessage("expected JSON object".to_owned()))?;

        let version = obj
            .get("jsonrpc")
            .and_then(Value::as_str)
            .ok_or_else(|| AcpError::InvalidMessage("missing 'jsonrpc' field".to_owned()))?;
        if version != JSONRPC_VERSION {
            return Err(AcpError::InvalidMessage(format!(
                "unsupported jsonrpc version '{version}'"
            )));
        }

        let has_id = obj.get("id").is_some_and(|v| !v.is_null());
        let has_method = obj.contains_key("method");

        match (has_id, has_method) {
            (true, true) => Ok(Self::Request(serde_json::from_value(value)?)),
            (false, true) => Ok(Self::Notification(serde_json::from_value(value)?)),
            (true, false) => {
                let resp: AcpResponse = serde_json::from_value(value)?;
                if resp.result.is_none() && resp.error.is_none() {
                    return Err(AcpError::InvalidMessage(
                        "response must contain 'result' or 'error'".to_owned(),
                    ));
                }
                Ok(Self::Response(resp))
            }
            (false, false) => Err(AcpError::InvalidMessage(
                "message must contain 'method' or 'id'".to_owned(),
            )),
        }
    }

    /// Serializes the message as a single-line JSON string (without trailing newline).
    pub fn to_json_string(&self) -> Result<String, AcpError> {
        Ok(serde_json::to_string(self)?)
    }
}

impl Serialize for AcpMessage {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Request(req) => req.serialize(serializer),
            Self::Response(resp) => resp.serialize(serializer),
            Self::Notification(notif) => notif.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for AcpMessage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        Self::from_value(value).map_err(serde::de::Error::custom)
    }
}

/// Writes an [`AcpMessage`] as a newline-delimited JSON-RPC 2.0 frame.
pub async fn write_acp_message<W>(writer: &mut W, msg: &AcpMessage) -> Result<(), AcpError>
where
    W: AsyncWrite + Unpin,
{
    let mut line = msg.to_json_string()?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads the next non-empty newline-delimited [`AcpMessage`] from an async reader.
/// Returns `Ok(None)` on clean EOF.
pub async fn read_acp_message<R>(reader: &mut R) -> Result<Option<AcpMessage>, AcpError>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = reader.read_line(&mut line).await?;
        if bytes == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        return AcpMessage::from_json_str(trimmed).map(Some);
    }
}

/// An OpenCode-compatible Server-Sent Event payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SseEvent {
    /// SSE event name (e.g. `"message.part.updated"`, `"session.status"`, `"session.idle"`).
    pub event: String,
    /// JSON payload for the SSE `data:` line.
    pub data: Value,
}

impl SseEvent {
    /// Creates a new [`SseEvent`].
    pub fn new(event: impl Into<String>, data: Value) -> Self {
        Self {
            event: event.into(),
            data,
        }
    }

    /// Formats the event as a standard SSE wire frame (`event: ...\ndata: ...\n\n`).
    pub fn to_sse_frame(&self) -> Result<String, AcpError> {
        let json_data = serde_json::to_string(&self.data)?;
        Ok(format!("event: {}\ndata: {}\n\n", self.event, json_data))
    }
}

/// Stateful translator from ACP JSON-RPC 2.0 messages/updates to OpenCode-compatible SSE events.
#[derive(Debug, Clone)]
pub struct AcpToSseMapper {
    session_id: String,
    message_id: String,
    text_part_id: String,
    reasoning_part_id: String,
    accumulated_text: String,
    accumulated_reasoning: String,
    next_part_seq: u64,
}

impl AcpToSseMapper {
    /// Creates a new mapper bound to a `session_id` and `message_id`.
    pub fn new(session_id: impl Into<String>, message_id: impl Into<String>) -> Self {
        let session_id = session_id.into();
        let message_id = message_id.into();
        let text_part_id = format!("{message_id}-text-0");
        let reasoning_part_id = format!("{message_id}-reasoning-0");
        Self {
            session_id,
            message_id,
            text_part_id,
            reasoning_part_id,
            accumulated_text: String::new(),
            accumulated_reasoning: String::new(),
            next_part_seq: 1,
        }
    }

    /// Starts a new assistant message turn, resetting accumulated text/reasoning buffers.
    pub fn start_turn(&mut self, message_id: impl Into<String>) {
        self.message_id = message_id.into();
        self.text_part_id = format!("{}-text-0", self.message_id);
        self.reasoning_part_id = format!("{}-reasoning-0", self.message_id);
        self.accumulated_text.clear();
        self.accumulated_reasoning.clear();
    }

    /// Translates an [`AcpMessage`] into zero or more OpenCode-compatible [`SseEvent`]s.
    pub fn map_message(&mut self, msg: &AcpMessage) -> Vec<SseEvent> {
        match msg {
            AcpMessage::Notification(notif) => self.map_notification(notif),
            AcpMessage::Request(req) => self.map_request(req),
            AcpMessage::Response(resp) => self.map_response(resp),
        }
    }

    /// Translates a standalone ACP `session/update` payload object into [`SseEvent`]s.
    pub fn map_update(&mut self, update: &Value) -> Vec<SseEvent> {
        let kind = update
            .get("sessionUpdate")
            .or_else(|| update.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");

        match kind {
            "agent_message_chunk" => self.map_text_chunk(update, false),
            "agent_thought_chunk" => self.map_text_chunk(update, true),
            "tool_call" => vec![self.map_tool_call(update, false)],
            "tool_call_update" => vec![self.map_tool_call(update, true)],
            "plan" => vec![self.map_plan(update)],
            "turn_complete" => self.map_idle_events(),
            _ => Vec::new(),
        }
    }

    fn map_notification(&mut self, notif: &AcpNotification) -> Vec<SseEvent> {
        let Some(params) = &notif.params else {
            return Vec::new();
        };

        match notif.method.as_str() {
            "session/update" => {
                let update = params.get("update").unwrap_or(params);
                self.map_update(update)
            }
            "session/error" => {
                let message = params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown ACP session error");
                vec![self.error_event(None, message)]
            }
            _ => Vec::new(),
        }
    }

    fn map_request(&mut self, req: &AcpRequest) -> Vec<SseEvent> {
        if req.method != "session/request_permission" {
            return Vec::new();
        }

        let params = req.params.as_ref();
        let tool_call = params.and_then(|p| p.get("toolCall"));
        let call_id = tool_call
            .and_then(|t| t.get("toolCallId"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let title = tool_call
            .and_then(|t| t.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("Permission requested");
        let options = params
            .and_then(|p| p.get("options"))
            .cloned()
            .unwrap_or_else(|| json!([]));

        vec![SseEvent::new(
            "permission.updated",
            json!({
                "properties": {
                    "id": format!("perm-{}", self.next_seq()),
                    "requestID": req.id,
                    "sessionID": self.session_id,
                    "messageID": self.message_id,
                    "callID": call_id,
                    "title": title,
                    "options": options,
                }
            }),
        )]
    }

    fn map_response(&mut self, resp: &AcpResponse) -> Vec<SseEvent> {
        if let Some(err) = &resp.error {
            return vec![self.error_event(Some(err.code), &err.message)];
        }

        if let Some(result) = &resp.result {
            if result.get("stopReason").is_some() {
                return self.map_idle_events();
            }
        }

        Vec::new()
    }

    fn map_text_chunk(&mut self, update: &Value, is_reasoning: bool) -> Vec<SseEvent> {
        let delta = extract_chunk_text(update);
        if delta.is_empty() {
            return Vec::new();
        }

        let (part_id, part_type, full_text) = if is_reasoning {
            self.accumulated_reasoning.push_str(&delta);
            (
                self.reasoning_part_id.clone(),
                "reasoning",
                self.accumulated_reasoning.clone(),
            )
        } else {
            self.accumulated_text.push_str(&delta);
            (
                self.text_part_id.clone(),
                "text",
                self.accumulated_text.clone(),
            )
        };

        vec![SseEvent::new(
            "message.part.updated",
            json!({
                "properties": {
                    "part": {
                        "id": part_id,
                        "sessionID": self.session_id,
                        "messageID": self.message_id,
                        "type": part_type,
                        "text": full_text,
                    },
                    "delta": delta,
                }
            }),
        )]
    }

    fn map_tool_call(&mut self, update: &Value, is_update: bool) -> SseEvent {
        let call_id = update
            .get("toolCallId")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("call-{}", self.next_seq()));

        let part_id = format!("{}-tool-{call_id}", self.message_id);
        let tool_name = update
            .get("kind")
            .or_else(|| update.get("toolName"))
            .and_then(Value::as_str)
            .unwrap_or("tool");
        let title = update
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(tool_name);

        let raw_status = update
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or(if is_update { "completed" } else { "in_progress" });
        let status = normalize_tool_status(raw_status);

        let input = update
            .get("rawInput")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let output = extract_tool_output(update);

        let mut state = json!({
            "status": status,
            "input": input,
            "title": title,
        });

        if let Some(obj) = state.as_object_mut() {
            if let Some(out) = output {
                if status == "error" {
                    obj.insert("error".to_owned(), Value::String(out));
                } else {
                    obj.insert("output".to_owned(), Value::String(out));
                }
            }
        }

        SseEvent::new(
            "message.part.updated",
            json!({
                "properties": {
                    "part": {
                        "id": part_id,
                        "sessionID": self.session_id,
                        "messageID": self.message_id,
                        "type": "tool",
                        "callID": call_id,
                        "tool": tool_name,
                        "state": state,
                    }
                }
            }),
        )
    }

    fn map_plan(&mut self, update: &Value) -> SseEvent {
        let entries = update
            .get("entries")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let seq = self.next_seq();
        let part_id = format!("{}-plan-{seq}", self.message_id);

        SseEvent::new(
            "message.part.updated",
            json!({
                "properties": {
                    "part": {
                        "id": part_id,
                        "sessionID": self.session_id,
                        "messageID": self.message_id,
                        "type": "step-start",
                        "entries": entries,
                    }
                }
            }),
        )
    }

    fn map_idle_events(&self) -> Vec<SseEvent> {
        vec![
            SseEvent::new(
                "session.status",
                json!({
                    "properties": {
                        "sessionID": self.session_id,
                        "status": { "type": "idle" },
                    }
                }),
            ),
            SseEvent::new(
                "session.idle",
                json!({
                    "properties": {
                        "sessionID": self.session_id,
                    }
                }),
            ),
        ]
    }

    fn error_event(&self, code: Option<i64>, message: &str) -> SseEvent {
        SseEvent::new(
            "session.error",
            json!({
                "properties": {
                    "sessionID": self.session_id,
                    "error": {
                        "name": "AcpError",
                        "data": {
                            "code": code,
                            "message": message,
                        }
                    }
                }
            }),
        )
    }

    fn next_seq(&mut self) -> u64 {
        let current = self.next_part_seq;
        self.next_part_seq += 1;
        current
    }
}

fn extract_chunk_text(update: &Value) -> String {
    if let Some(text) = update
        .get("content")
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str)
    {
        return text.to_owned();
    }
    if let Some(text) = update.get("text").and_then(Value::as_str) {
        return text.to_owned();
    }
    String::new()
}

fn extract_tool_output(update: &Value) -> Option<String> {
    if let Some(raw_out) = update.get("rawOutput") {
        return match raw_out {
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        };
    }

    let content = update.get("content")?.as_array()?;
    let mut parts = Vec::new();
    for item in content {
        if let Some(text) = item
            .get("content")
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .or_else(|| item.get("text").and_then(Value::as_str))
        {
            parts.push(text.to_owned());
        }
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn normalize_tool_status(raw: &str) -> &'static str {
    match raw {
        "pending" => "pending",
        "in_progress" | "running" => "running",
        "completed" | "success" => "completed",
        "failed" | "error" => "error",
        _ => "running",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[test]
    fn acp_config_builder_and_serde_roundtrip() {
        let cfg = AcpConfig::new("/usr/local/bin/opencode")
            .with_args(["acp", "--stdio"])
            .with_env("RUST_LOG", "info")
            .with_cwd("/workspace/project");

        assert_eq!(cfg.binary_path, PathBuf::from("/usr/local/bin/opencode"));
        assert_eq!(cfg.args, vec!["acp", "--stdio"]);
        assert_eq!(cfg.env.get("RUST_LOG").map(String::as_str), Some("info"));
        assert_eq!(cfg.cwd, Some(PathBuf::from("/workspace/project")));

        let encoded = serde_json::to_string(&cfg).expect("serialize AcpConfig");
        let decoded: AcpConfig = serde_json::from_str(&encoded).expect("deserialize AcpConfig");
        assert_eq!(cfg, decoded);
    }

    #[test]
    fn acp_message_jsonrpc_variants_roundtrip() {
        let req = AcpMessage::request(1_i64, "session/prompt", Some(json!({ "prompt": [] })));
        let req_json = req.to_json_string().expect("serialize request");
        assert_eq!(AcpMessage::from_json_str(&req_json).unwrap(), req);

        let resp = AcpMessage::response_ok("req-2", json!({ "stopReason": "end_turn" }));
        let resp_json = resp.to_json_string().expect("serialize response");
        assert_eq!(AcpMessage::from_json_str(&resp_json).unwrap(), resp);

        let err_resp = AcpMessage::response_err(3_i64, -32601, "Method not found", None);
        let err_json = err_resp.to_json_string().expect("serialize error response");
        assert_eq!(AcpMessage::from_json_str(&err_json).unwrap(), err_resp);

        let notif = AcpMessage::notification("session/update", Some(json!({ "update": {} })));
        let notif_json = notif.to_json_string().expect("serialize notification");
        assert_eq!(AcpMessage::from_json_str(&notif_json).unwrap(), notif);
    }

    #[test]
    fn acp_message_rejects_invalid_envelopes() {
        let bad_version = r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#;
        assert!(matches!(
            AcpMessage::from_json_str(bad_version),
            Err(AcpError::InvalidMessage(_))
        ));

        let empty_response = r#"{"jsonrpc":"2.0","id":1}"#;
        assert!(matches!(
            AcpMessage::from_json_str(empty_response),
            Err(AcpError::InvalidMessage(_))
        ));
    }

    #[tokio::test]
    async fn async_stdio_framing_roundtrip() {
        let (mut writer, reader) = tokio::io::duplex(4096);
        let mut buf_reader = BufReader::new(reader);

        let m1 = AcpMessage::request(1_i64, "initialize", Some(json!({ "protocolVersion": 1 })));
        let m2 = AcpMessage::notification("session/update", Some(json!({ "ok": true })));

        write_acp_message(&mut writer, &m1).await.unwrap();
        write_acp_message(&mut writer, &m2).await.unwrap();
        drop(writer);

        assert_eq!(read_acp_message(&mut buf_reader).await.unwrap(), Some(m1));
        assert_eq!(read_acp_message(&mut buf_reader).await.unwrap(), Some(m2));
        assert_eq!(read_acp_message(&mut buf_reader).await.unwrap(), None);
    }

    #[test]
    fn mapper_translates_text_and_thought_chunks_into_opencode_sse() {
        let mut mapper = AcpToSseMapper::new("sess-1", "msg-1");

        let chunk1 = AcpMessage::notification(
            "session/update",
            Some(json!({
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "Hello " }
                }
            })),
        );
        let chunk2 = AcpMessage::notification(
            "session/update",
            Some(json!({
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "world!" }
                }
            })),
        );
        let thought = AcpMessage::notification(
            "session/update",
            Some(json!({
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": { "type": "text", "text": "Thinking..." }
                }
            })),
        );

        let e1 = mapper.map_message(&chunk1);
        assert_eq!(e1.len(), 1);
        assert_eq!(e1[0].event, "message.part.updated");
        assert_eq!(e1[0].data["properties"]["delta"], "Hello ");
        assert_eq!(e1[0].data["properties"]["part"]["text"], "Hello ");
        assert_eq!(e1[0].data["properties"]["part"]["type"], "text");

        let e2 = mapper.map_message(&chunk2);
        assert_eq!(e2[0].data["properties"]["delta"], "world!");
        assert_eq!(e2[0].data["properties"]["part"]["text"], "Hello world!");

        let e3 = mapper.map_message(&thought);
        assert_eq!(e3[0].data["properties"]["part"]["type"], "reasoning");
        assert_eq!(e3[0].data["properties"]["part"]["text"], "Thinking...");

        let frame = e2[0].to_sse_frame().unwrap();
        assert!(frame.starts_with("event: message.part.updated\ndata: "));
        assert!(frame.ends_with("\n\n"));
    }

    #[test]
    fn mapper_translates_tool_calls_permissions_and_completion() {
        let mut mapper = AcpToSseMapper::new("sess-9", "msg-42");

        let tool_start = AcpMessage::notification(
            "session/update",
            Some(json!({
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc-1",
                    "title": "Read Cargo.toml",
                    "kind": "read",
                    "status": "in_progress",
                    "rawInput": { "path": "Cargo.toml" }
                }
            })),
        );
        let start_events = mapper.map_message(&tool_start);
        assert_eq!(start_events.len(), 1);
        assert_eq!(start_events[0].event, "message.part.updated");
        assert_eq!(start_events[0].data["properties"]["part"]["type"], "tool");
        assert_eq!(
            start_events[0].data["properties"]["part"]["state"]["status"],
            "running"
        );

        let tool_done = AcpMessage::notification(
            "session/update",
            Some(json!({
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc-1",
                    "kind": "read",
                    "status": "completed",
                    "rawOutput": "[package]\nname = \"harness-acp\""
                }
            })),
        );
        let done_events = mapper.map_message(&tool_done);
        assert_eq!(
            done_events[0].data["properties"]["part"]["state"]["status"],
            "completed"
        );
        assert_eq!(
            done_events[0].data["properties"]["part"]["state"]["output"],
            "[package]\nname = \"harness-acp\""
        );

        let perm_req = AcpMessage::request(
            7_i64,
            "session/request_permission",
            Some(json!({
                "toolCall": { "toolCallId": "tc-2", "title": "Run tests" },
                "options": [{ "optionId": "allow_once", "name": "Allow" }]
            })),
        );
        let perm_events = mapper.map_message(&perm_req);
        assert_eq!(perm_events.len(), 1);
        assert_eq!(perm_events[0].event, "permission.updated");
        assert_eq!(perm_events[0].data["properties"]["callID"], "tc-2");

        let prompt_done = AcpMessage::response_ok(1_i64, json!({ "stopReason": "end_turn" }));
        let idle_events = mapper.map_message(&prompt_done);
        assert_eq!(idle_events.len(), 2);
        assert_eq!(idle_events[0].event, "session.status");
        assert_eq!(idle_events[0].data["properties"]["status"]["type"], "idle");
        assert_eq!(idle_events[1].event, "session.idle");
    }

    #[test]
    fn mapper_translates_rpc_error_to_session_error() {
        let mut mapper = AcpToSseMapper::new("sess-err", "msg-1");
        let err = AcpMessage::response_err(4_i64, -32000, "Agent crashed", None);
        let events = mapper.map_message(&err);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event, "session.error");
        assert_eq!(
            events[0].data["properties"]["error"]["data"]["message"],
            "Agent crashed"
        );
        assert_eq!(
            events[0].data["properties"]["error"]["data"]["code"],
            -32000
        );
    }
}
