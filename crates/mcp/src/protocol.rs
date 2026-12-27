//! The Model Context Protocol's JSON-RPC: `initialize`, `ping`, the tools,
//! the resources and the prompts. Messages come one at a time (a line of
//! stdio, or the body of a POST to `/mcp`); the transports only move the
//! text. Nothing here keeps a session beyond the token's preset: every
//! call is a request to the API with the same token.

use std::sync::Mutex;

use nikgob_core::settings::{ApiActor, ApiPreset};
use serde_json::{Value, json};

use crate::backend::{ApiRequest, Backend, Unreachable};
use crate::resources::ReadError;
use crate::{prompts, resources, tools};

/// The protocol versions understood, newest first. A client asking for
/// another one gets the newest.
pub const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Maximum number of JSON-RPC requests accepted in a single batch (`SEC-11`).
pub const MAX_BATCH: usize = 32;

/// What the server tells the client about itself.
const INSTRUCTIONS: &str = "Controls the music.nikgob player on the user's computer and reads its library. \
Start with status_get or the music://now-playing resource. Use library_search for the user's own music and discover_search for anything else. \
Destructive tools (playlist_remove, library_retag, library_trash, and oversized mesh_pin_items) require confirmation: \
on interactive players they return status=\"awaiting_user_approval\" with an approval_id and show a prompt in the player UI (wait for the user to approve in the player, then repeat the exact call with approval_id); \
on headless servers they return status=\"needs_confirmation\" with a confirm_token (show the plan and repeat with confirm_token only after the user agrees). \
If the answer is plan_changed, show the new plan it carries and ask again. \
Messages from the player are in Russian.";

/// A JSON-RPC error.
#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    pub const PARSE: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL: i64 = -32603;
    /// The MCP's code of a resource that is not there.
    pub const RESOURCE_NOT_FOUND: i64 = -32002;

    fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

fn reply(id: Value, r: Result<Value, RpcError>) -> Value {
    match r {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": e.code, "message": e.message}}),
    }
}

/// `-32600 Invalid Request` for `id`.
fn invalid(id: Value, why: &str) -> Value {
    reply(id, Err(RpcError::new(RpcError::INVALID_REQUEST, format!("Invalid Request: {why}"))))
}

/// A message that passed [`check`].
struct Envelope {
    /// `None`: a notification (no `id` at all).
    id: Option<Value>,
    /// `None`: an answer from the client.
    method: Option<String>,
    params: Value,
}

/// The JSON-RPC 2.0 envelope of `msg`: an object with `"jsonrpc": "2.0"`,
/// an `id` that is a string or a number when present (never null), a
/// string `method` (or, for an answer, `result` or `error` with an id), and
/// `params` an object or an array when present. Else the error to send.
fn check(msg: &Value) -> Result<Envelope, Value> {
    let Some(m) = msg.as_object() else {
        return Err(invalid(Value::Null, "not an object"));
    };
    let id = match m.get("id") {
        None => None,
        Some(i @ (Value::String(_) | Value::Number(_))) => Some(i.clone()),
        Some(Value::Null) => return Err(invalid(Value::Null, "id must not be null")),
        Some(_) => return Err(invalid(Value::Null, "id must be a string or a number")),
    };
    let echo = || id.clone().unwrap_or(Value::Null);
    if m.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(invalid(echo(), "jsonrpc must be \"2.0\""));
    }
    let method = match m.get("method") {
        None if (m.contains_key("result") || m.contains_key("error")) && id.is_some() => None,
        None => return Err(invalid(echo(), "no method")),
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(invalid(echo(), "method must be a string")),
    };
    let params = match m.get("params") {
        None => json!({}),
        Some(p @ (Value::Object(_) | Value::Array(_))) => p.clone(),
        Some(_) => return Err(invalid(echo(), "params must be an object or an array")),
    };
    Ok(Envelope { id, method, params })
}

/// A tool's answer as the protocol carries it.
pub fn tool_result(value: &Value, is_error: bool) -> Value {
    let text = serde_json::to_string(value).unwrap_or_default();
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

/// Returns `true` when `text` is a JSON-RPC `"initialize"` request (or a batch
/// containing one), so stdio can record `clientInfo.name` before dispatching
/// subsequent pipelined requests.
pub fn is_initialize_message(text: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    let is_init = |m: &Value| m.get("method").and_then(Value::as_str) == Some("initialize");
    match &v {
        Value::Object(_) => is_init(&v),
        Value::Array(batch) => batch.iter().any(is_init),
        _ => false,
    }
}

/// Where the preset and actor of the session's token come from.
enum CallerScope {
    /// The API server knows them (`/mcp`).
    Known(ApiPreset, ApiActor),
    /// Asked of the API once it answers (stdio), keyed by backend auth generation.
    Asked(Mutex<Option<(u64, ApiPreset, ApiActor)>>),
}

enum ScopeOutcome {
    Known(ApiPreset, ApiActor),
    /// The player is not running / not listening: `tools/list` still shows the
    /// static catalog while `tools/call` reports unreachable.
    NotRunning,
    /// Terminal authentication or pairing failure (denied, expired, 401/403,
    /// headless refusal): never fall back to Owner or re-trigger pairing.
    Error(tools::ToolError),
}

/// An MCP server over the API that `backend` reaches.
pub struct McpServer<B> {
    backend: B,
    scope: CallerScope,
}

impl<B: Backend> McpServer<B> {
    /// A server that asks the API which preset and actor its token has.
    pub fn new(backend: B) -> Self {
        Self { backend, scope: CallerScope::Asked(Mutex::new(None)) }
    }

    /// A server whose token's preset is known (defaults to `ApiActor::Owner`).
    pub fn with_preset(backend: B, preset: ApiPreset) -> Self {
        Self { backend, scope: CallerScope::Known(preset, ApiActor::Owner) }
    }

    /// A server whose token's preset and actor are both known.
    pub fn with_caller(backend: B, preset: ApiPreset, actor: ApiActor) -> Self {
        Self { backend, scope: CallerScope::Known(preset, actor) }
    }

    /// Resolves the token's `(preset, actor)`, propagating terminal auth or
    /// pairing failures instead of falling back to Owner.
    async fn scope(&self) -> ScopeOutcome {
        let cell = match &self.scope {
            CallerScope::Known(p, a) => return ScopeOutcome::Known(*p, *a),
            CallerScope::Asked(cell) => cell,
        };
        let auth_gen = self.backend.auth_generation();
        if let Some((saved_gen, p, a)) = *cell.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            && saved_gen == auth_gen
        {
            return ScopeOutcome::Known(p, a);
        }
        match self.backend.call(ApiRequest::get("/v1/token")).await {
            Ok(r) if r.ok() => {
                let new_gen = self.backend.auth_generation();
                let Some(p) = r
                    .body
                    .get("preset")
                    .and_then(|v| serde_json::from_value::<ApiPreset>(v.clone()).ok())
                else {
                    return ScopeOutcome::Error(tools::ToolError::Api {
                        status: r.status,
                        body: json!({"error": "invalid_token_info", "message": "Player returned invalid token scope"}),
                    });
                };
                let Some(a) = r
                    .body
                    .get("actor")
                    .and_then(|v| serde_json::from_value::<ApiActor>(v.clone()).ok())
                else {
                    return ScopeOutcome::Error(tools::ToolError::Api {
                        status: r.status,
                        body: json!({"error": "invalid_token_info", "message": "Player returned invalid token actor"}),
                    });
                };
                *cell.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((new_gen, p, a));
                ScopeOutcome::Known(p, a)
            }
            Ok(r) => ScopeOutcome::Error(tools::ToolError::Api { status: r.status, body: r.body }),
            Err(Unreachable::NotRunning) => ScopeOutcome::NotRunning,
            Err(e) => ScopeOutcome::Error(tools::ToolError::Unreachable(e)),
        }
    }

    /// One message as text (or a batch of them); the answer to send back,
    /// if any (notifications get none).
    pub async fn handle_text(&self, text: &str) -> Option<String> {
        let msg: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => return Some(reply(Value::Null, Err(RpcError::new(RpcError::PARSE, format!("Parse error: {e}")))).to_string()),
        };
        match msg {
            Value::Array(batch) if batch.is_empty() => Some(invalid(Value::Null, "Empty batch").to_string()),
            Value::Array(batch) if batch.len() > MAX_BATCH => {
                Some(invalid(Value::Null, "Batch too large").to_string())
            }
            Value::Array(batch) => {
                let mut out = Vec::new();
                for m in batch {
                    if let Some(r) = self.handle(m).await {
                        out.push(r);
                    }
                }
                (!out.is_empty()).then(|| Value::Array(out).to_string())
            }
            m => self.handle(m).await.map(|r| r.to_string()),
        }
    }

    /// One message; the answer, if it is a request (or not a valid
    /// message: `-32600` with the id when it had a usable one, else null).
    pub async fn handle(&self, msg: Value) -> Option<Value> {
        let envelope = match check(&msg) {
            Ok(e) => e,
            Err(e) => return Some(e),
        };
        let Envelope { id, method, params } = envelope;
        let Some(method) = method else {
            // A client's answer to a request of ours (none are sent).
            return None;
        };
        let Some(id) = id else {
            // Notifications: initialized, cancelled, progress… nothing to do.
            log::debug!("mcp: notification {method}");
            return None;
        };
        Some(reply(id, self.request(&method, &params).await))
    }

    async fn request(&self, method: &str, params: &Value) -> Result<Value, RpcError> {
        match method {
            "initialize" => {
                if let Some(name) = params
                    .get("clientInfo")
                    .and_then(|c| c.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.backend.note_client(name);
                }
                let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
                let version = PROTOCOL_VERSIONS.iter().find(|v| **v == asked).copied().unwrap_or(PROTOCOL_VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": {"listChanged": false},
                        "resources": {"subscribe": false, "listChanged": false},
                        "prompts": {"listChanged": false}
                    },
                    "serverInfo": {"name": "music.nikgob", "title": "music.nikgob", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": INSTRUCTIONS
                }))
            }
            "ping" | "logging/setLevel" => Ok(json!({})),
            "tools/list" => match self.scope().await {
                ScopeOutcome::Known(p, a) => Ok(json!({"tools": tools::list_for(Some(p), Some(a))})),
                ScopeOutcome::NotRunning => Ok(json!({"tools": tools::list_for(None, None)})),
                ScopeOutcome::Error(e) => Err(RpcError::new(RpcError::INTERNAL, e.to_value().to_string())),
            },
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).ok_or_else(|| RpcError::new(RpcError::INVALID_PARAMS, "No tool name"))?;
                let Some(tool) = tools::find(name) else {
                    return Err(RpcError::new(RpcError::INVALID_PARAMS, format!("Unknown tool: {name}")));
                };
                let (preset, actor) = match self.scope().await {
                    ScopeOutcome::Known(p, a) => (p, a),
                    ScopeOutcome::NotRunning => {
                        return Ok(tool_result(&tools::ToolError::Unreachable(Unreachable::NotRunning).to_value(), true));
                    }
                    ScopeOutcome::Error(e) => {
                        return Ok(tool_result(&e.to_value(), true));
                    }
                };
                if !tools::visible_for(tool, Some(preset), Some(actor)) {
                    let e = json!({"error": "forbidden", "message": "The token lacks the right"});
                    return Ok(tool_result(&e, true));
                }
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                Ok(match tools::call(&self.backend, name, &args).await {
                    Ok(v) => tool_result(&v, false),
                    Err(e) => tool_result(&e.to_value(), true),
                })
            }
            "resources/list" => {
                let actor = match self.scope().await {
                    ScopeOutcome::Known(_, a) => Some(a),
                    ScopeOutcome::NotRunning => None,
                    ScopeOutcome::Error(e) => return Err(RpcError::new(RpcError::INTERNAL, e.to_value().to_string())),
                };
                Ok(json!({"resources": resources::list_for(actor)}))
            }
            "resources/templates/list" => {
                let actor = match self.scope().await {
                    ScopeOutcome::Known(_, a) => Some(a),
                    ScopeOutcome::NotRunning => None,
                    ScopeOutcome::Error(e) => return Err(RpcError::new(RpcError::INTERNAL, e.to_value().to_string())),
                };
                Ok(json!({"resourceTemplates": resources::templates_for(actor)}))
            }
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).ok_or_else(|| RpcError::new(RpcError::INVALID_PARAMS, "No uri"))?;
                let actor = match self.scope().await {
                    ScopeOutcome::Known(_, a) => Some(a),
                    ScopeOutcome::NotRunning => None,
                    ScopeOutcome::Error(e) => return Err(RpcError::new(RpcError::INTERNAL, e.to_value().to_string())),
                };
                if !resources::allowed_for(uri, actor) {
                    return Err(RpcError::new(RpcError::RESOURCE_NOT_FOUND, format!("Resource not found: {uri}")));
                }
                resources::read(&self.backend, uri).await.map_err(|e| match e {
                    ReadError::Unknown(u) => RpcError::new(RpcError::RESOURCE_NOT_FOUND, format!("Resource not found: {u}")),
                    ReadError::Tool(t) => RpcError::new(RpcError::INTERNAL, t.to_value().to_string()),
                })
            }
            "prompts/list" => {
                let actor = match self.scope().await {
                    ScopeOutcome::Known(_, a) => Some(a),
                    ScopeOutcome::NotRunning => None,
                    ScopeOutcome::Error(e) => return Err(RpcError::new(RpcError::INTERNAL, e.to_value().to_string())),
                };
                Ok(json!({"prompts": prompts::list_for(actor)}))
            }
            "prompts/get" => {
                let name = params.get("name").and_then(Value::as_str).ok_or_else(|| RpcError::new(RpcError::INVALID_PARAMS, "No prompt name"))?;
                let actor = match self.scope().await {
                    ScopeOutcome::Known(_, a) => Some(a),
                    ScopeOutcome::NotRunning => None,
                    ScopeOutcome::Error(e) => return Err(RpcError::new(RpcError::INTERNAL, e.to_value().to_string())),
                };
                if actor == Some(ApiActor::Guest) {
                    return Err(RpcError::new(RpcError::INVALID_PARAMS, format!("Prompt `{name}` is not available in guest mode")));
                }
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                prompts::get(name, &args).map_err(|m| RpcError::new(RpcError::INVALID_PARAMS, m))
            }
            other => Err(RpcError::new(RpcError::METHOD_NOT_FOUND, format!("Method not found: {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::ApiResponse;

    /// An API whose token has `preset`; every other route answers `{}`.
    struct Api(&'static str);

    impl Backend for Api {
        async fn call(&self, r: ApiRequest) -> Result<ApiResponse, Unreachable> {
            if r.path == "/v1/token" {
                return Ok(ApiResponse { status: 200, body: json!({"id": "x", "preset": self.0, "actor": "owner"}) });
            }
            Ok(ApiResponse { status: 200, body: json!({"path": r.path}) })
        }
    }

    struct Down;

    impl Backend for Down {
        async fn call(&self, _: ApiRequest) -> Result<ApiResponse, Unreachable> {
            Err(Unreachable::NotRunning)
        }
    }

    async fn ask<B: Backend>(s: &McpServer<B>, method: &str, params: Value) -> Value {
        s.handle(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})).await.expect("an answer")
    }

    #[tokio::test]
    async fn initialize_answers_a_known_version_or_the_newest() {
        let s = McpServer::new(Api("full"));
        let r = ask(&s, "initialize", json!({"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})).await;
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        assert_eq!(r["result"]["serverInfo"]["name"], "music.nikgob");
        let r = ask(&s, "initialize", json!({"protocolVersion": "1999-01-01"})).await;
        assert_eq!(r["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
        assert!(s.handle(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await.is_none());
        assert_eq!(ask(&s, "ping", json!({})).await["result"], json!({}));
        assert_eq!(ask(&s, "nope", json!({})).await["error"]["code"], RpcError::METHOD_NOT_FOUND);
    }

    #[tokio::test]
    async fn the_tools_listed_follow_the_token() {
        let n = |v: Value| v["result"]["tools"].as_array().unwrap().len();
        assert_eq!(n(ask(&McpServer::new(Api("read")), "tools/list", json!({})).await), 10);
        assert_eq!(n(ask(&McpServer::new(Api("control")), "tools/list", json!({})).await), 15);
        assert_eq!(n(ask(&McpServer::with_preset(Down, ApiPreset::Full), "tools/list", json!({})).await), 22);
        // A Guest token (even with Full preset) never sees Library, Destructive, or owner-only tools.
        let guest = McpServer::with_caller(Down, ApiPreset::Full, ApiActor::Guest);
        let guest_list = ask(&guest, "tools/list", json!({})).await;
        assert_eq!(n(guest_list.clone()), 7);
        let guest_names: Vec<&str> = guest_list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for blocked in [
            "library_trash",
            "library_feedback",
            "mesh_pin_items",
            "stats_query",
            "downloads_inspect",
            "mesh_status",
            "outputs_list",
            "discover_search",
            "discover_identify_by_clue",
            "output_select",
            "target_switch",
        ] {
            assert!(!guest_names.contains(&blocked), "guest must not see {blocked}");
        }
        let denied = ask(&guest, "tools/call", json!({"name": "library_feedback", "arguments": {"action": "like", "kind": "track", "id": "t"}})).await;
        assert_eq!(denied["result"]["isError"], true);
        // The player is not running: everything is listed, each call says why it fails.
        let down = McpServer::new(Down);
        assert_eq!(n(ask(&down, "tools/list", json!({})).await), 22);
        let r = ask(&down, "tools/call", json!({"name": "status_get", "arguments": {}})).await;
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("The player is not running"));
    }

    #[tokio::test]
    async fn a_tool_the_token_cannot_use_is_refused() {
        let s = McpServer::new(Api("read"));
        let r = ask(&s, "tools/call", json!({"name": "library_trash", "arguments": {"track_ids": ["a"]}})).await;
        assert_eq!(r["result"]["isError"], true);
        let r = ask(&s, "tools/call", json!({"name": "outputs_list"})).await;
        assert_eq!(r["result"]["isError"], false);
        let text = r["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap()["path"], "/v1/outputs");
        assert_eq!(ask(&s, "tools/call", json!({"name": "zzz"})).await["error"]["code"], RpcError::INVALID_PARAMS);
    }

    #[tokio::test]
    async fn initialize_notes_client_name_and_scope_refreshes_on_auth_generation_change() {
        use std::sync::atomic::{AtomicU64, Ordering};

        struct Dynamic {
            client: Mutex<Option<String>>,
            generation: AtomicU64,
        }

        impl Backend for Dynamic {
            async fn call(&self, r: ApiRequest) -> Result<ApiResponse, Unreachable> {
                if r.path == "/v1/token" {
                    let g = self.generation.load(Ordering::Acquire);
                    let (preset, actor) = if g == 0 { ("full", "agent") } else { ("control", "guest") };
                    return Ok(ApiResponse { status: 200, body: json!({"id": "x", "preset": preset, "actor": actor}) });
                }
                Ok(ApiResponse { status: 200, body: json!({}) })
            }

            fn note_client(&self, name: &str) {
                *self.client.lock().unwrap() = Some(name.to_owned());
            }

            fn auth_generation(&self) -> u64 {
                self.generation.load(Ordering::Acquire)
            }
        }

        let s = McpServer::new(Dynamic { client: Mutex::new(None), generation: AtomicU64::new(0) });
        let _ = ask(&s, "initialize", json!({"protocolVersion": "2025-03-26", "clientInfo": {"name": "Claude Desktop", "version": "1"}})).await;
        assert_eq!(s.backend.client.lock().unwrap().as_deref(), Some("Claude Desktop"));

        let owner_tools = ask(&s, "tools/list", json!({})).await["result"]["tools"].as_array().unwrap().len();
        assert_eq!(owner_tools, 22);

        // Simulate token revocation + re-pairing as Guest (generation advances).
        s.backend.generation.store(1, Ordering::Release);
        let guest_tools = ask(&s, "tools/list", json!({})).await["result"]["tools"].as_array().unwrap().len();
        assert_eq!(guest_tools, 7);
    }

    #[tokio::test]
    async fn resources_and_prompts() {
        let s = McpServer::new(Api("read"));
        assert_eq!(ask(&s, "resources/list", json!({})).await["result"]["resources"].as_array().unwrap().len(), 4);
        assert_eq!(ask(&s, "resources/templates/list", json!({})).await["result"]["resourceTemplates"].as_array().unwrap().len(), 1);
        let r = ask(&s, "resources/read", json!({"uri": "music://playlist/liked"})).await;
        let text = r["result"]["contents"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap()["path"], "/v1/playlists/liked");
        assert_eq!(ask(&s, "resources/read", json!({"uri": "music://zzz"})).await["error"]["code"], RpcError::RESOURCE_NOT_FOUND);
        assert_eq!(ask(&s, "prompts/list", json!({})).await["result"]["prompts"].as_array().unwrap().len(), 3);
        assert!(ask(&s, "prompts/get", json!({"name": "library-audit"})).await["result"]["messages"].is_array());
    }

    #[tokio::test]
    async fn text_messages_batches_and_junk() {
        let s = McpServer::new(Api("full"));
        let r = s.handle_text("{nope").await.unwrap();
        assert_eq!(serde_json::from_str::<Value>(&r).unwrap()["error"]["code"], RpcError::PARSE);
        let r = s.handle_text(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"}]"#).await.unwrap();
        assert_eq!(serde_json::from_str::<Value>(&r).unwrap().as_array().unwrap().len(), 1);
        assert!(s.handle_text(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{}}"#).await.is_none());
        assert!(s.handle_text(r#"{"jsonrpc":"2.0","id":5,"result":{}}"#).await.is_none(), "a client's answer");
    }

    async fn err(text: &str) -> Value {
        let r = McpServer::new(Api("full")).handle_text(text).await.expect("an answer");
        serde_json::from_str::<Value>(&r).unwrap()
    }

    #[tokio::test]
    async fn invalid_requests_are_answered_never_run() {
        let s = McpServer::new(Api("full"));
        let r = err("[]").await;
        assert_eq!((r["error"]["code"].as_i64(), r["id"].clone()), (Some(RpcError::INVALID_REQUEST), Value::Null), "an empty batch");
        let r = err(r#"{"id":1,"method":"ping"}"#).await;
        assert_eq!((r["error"]["code"].as_i64(), r["id"].clone()), (Some(RpcError::INVALID_REQUEST), json!(1)), "no jsonrpc");
        let r = err(r#"{"jsonrpc":"1.0","id":"a","method":"ping"}"#).await;
        assert_eq!(r["id"], "a");
        assert_eq!(r["error"]["code"], RpcError::INVALID_REQUEST);
        let r = err(r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#).await;
        assert_eq!((r["error"]["code"].as_i64(), r["id"].clone()), (Some(RpcError::INVALID_REQUEST), Value::Null), "a null id");
        assert_eq!(err(r#"{"jsonrpc":"2.0","id":{"x":1},"method":"ping"}"#).await["error"]["code"], RpcError::INVALID_REQUEST);
        assert_eq!(err(r#"{"jsonrpc":"2.0","id":2,"method":7}"#).await["error"]["code"], RpcError::INVALID_REQUEST);
        assert_eq!(err(r#"{"jsonrpc":"2.0","id":3,"method":"ping","params":"x"}"#).await["error"]["code"], RpcError::INVALID_REQUEST);
        assert_eq!(err(r#"{"jsonrpc":"2.0","method":7}"#).await["error"]["code"], RpcError::INVALID_REQUEST, "a broken notification");
        assert_eq!(err("[1]").await[0]["error"]["code"], RpcError::INVALID_REQUEST, "a batch of junk");
        assert_eq!(err("3").await["error"]["code"], RpcError::INVALID_REQUEST);
        // A valid one still runs.
        assert_eq!(ask(&s, "ping", json!({})).await["result"], json!({}));
    }

    #[tokio::test]
    async fn pairing_denial_and_expiration_propagate_without_owner_fallback_or_second_prompt() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct AuthFail {
            err: Result<ApiResponse, Unreachable>,
            calls: AtomicUsize,
        }

        impl Backend for AuthFail {
            async fn call(&self, _: ApiRequest) -> Result<ApiResponse, Unreachable> {
                self.calls.fetch_add(1, Ordering::AcqRel);
                self.err.clone()
            }
        }

        // Denied pairing: `tools/list` errors instead of exposing Owner tools.
        let denied_list = McpServer::new(AuthFail {
            err: Err(Unreachable::Other(crate::http::ERR_PAIR_DENIED.to_owned())),
            calls: AtomicUsize::new(0),
        });
        let list_res = ask(&denied_list, "tools/list", json!({})).await;
        assert!(list_res.get("result").is_none(), "must not return Owner tool list on denial: {list_res}");
        assert_eq!(list_res["error"]["code"], RpcError::INTERNAL);
        assert!(list_res["error"]["message"].as_str().unwrap().contains("pair_denied"));
        assert_eq!(denied_list.backend.calls.load(Ordering::Acquire), 1);

        // Denied pairing: `tools/call` fails cleanly in ONE backend call (no second prompt).
        let denied_call = McpServer::new(AuthFail {
            err: Err(Unreachable::Other(crate::http::ERR_PAIR_DENIED.to_owned())),
            calls: AtomicUsize::new(0),
        });
        let call_res = ask(&denied_call, "tools/call", json!({"name": "status_get", "arguments": {}})).await;
        assert_eq!(call_res["result"]["isError"], true);
        let payload: Value = serde_json::from_str(call_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["error"], "pair_denied");
        assert_eq!(denied_call.backend.calls.load(Ordering::Acquire), 1, "must not re-trigger pairing after denial");

        // Expired pairing: also propagates terminally in ONE backend call.
        let expired_call = McpServer::new(AuthFail {
            err: Err(Unreachable::Other(crate::http::ERR_PAIR_EXPIRED.to_owned())),
            calls: AtomicUsize::new(0),
        });
        let exp_res = ask(&expired_call, "tools/call", json!({"name": "status_get", "arguments": {}})).await;
        assert_eq!(exp_res["result"]["isError"], true);
        let payload: Value = serde_json::from_str(exp_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["error"], "pair_expired");
        assert_eq!(expired_call.backend.calls.load(Ordering::Acquire), 1);

        // HTTP 401 from `/v1/token` propagates as terminal error too.
        let unauth_list = McpServer::new(AuthFail {
            err: Ok(ApiResponse { status: 401, body: json!({"error": "unauthorized", "message": "bad token"}) }),
            calls: AtomicUsize::new(0),
        });
        let r = ask(&unauth_list, "tools/list", json!({})).await;
        assert!(r.get("result").is_none());
        assert_eq!(unauth_list.backend.calls.load(Ordering::Acquire), 1);

        assert!(is_initialize_message(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#));
        assert!(!is_initialize_message(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#));
    }

    #[tokio::test]
    async fn scope_fails_closed_on_missing_or_unknown_actor_and_filters_guest_resources_and_batches() {
        struct BadActor(Value);
        impl Backend for BadActor {
            async fn call(&self, r: ApiRequest) -> Result<ApiResponse, Unreachable> {
                if r.path == "/v1/token" {
                    return Ok(ApiResponse { status: 200, body: self.0.clone() });
                }
                Ok(ApiResponse { status: 200, body: json!({}) })
            }
        }

        // Missing or unrecognized actor MUST fail closed (never fall back to Owner).
        for body in [
            json!({"id": "x", "preset": "full"}),
            json!({"id": "x", "preset": "full", "actor": "superuser"}),
        ] {
            let s = McpServer::new(BadActor(body));
            let r = ask(&s, "tools/list", json!({})).await;
            assert!(r.get("result").is_none(), "must fail closed: {r}");
            assert_eq!(r["error"]["code"], RpcError::INTERNAL);
            assert!(r["error"]["message"].as_str().unwrap().contains("invalid_token_info"));
        }

        // Guest resources & prompts are filtered (no summary, no liked playlist, no owner prompts).
        let guest = McpServer::with_caller(Api("control"), ApiPreset::Control, ApiActor::Guest);
        let res_list = ask(&guest, "resources/list", json!({})).await;
        let uris: Vec<&str> = res_list["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["uri"].as_str())
            .collect();
        assert!(!uris.contains(&resources::SUMMARY));
        assert!(uris.contains(&resources::NOW_PLAYING));
        assert_eq!(
            ask(&guest, "resources/read", json!({"uri": resources::SUMMARY})).await["error"]["code"],
            RpcError::RESOURCE_NOT_FOUND
        );
        assert_eq!(
            ask(&guest, "resources/read", json!({"uri": "music://playlist/liked"})).await["error"]["code"],
            RpcError::RESOURCE_NOT_FOUND
        );
        assert!(ask(&guest, "prompts/list", json!({})).await["result"]["prompts"].as_array().unwrap().is_empty());
        assert_eq!(
            ask(&guest, "prompts/get", json!({"name": "library-audit"})).await["error"]["code"],
            RpcError::INVALID_PARAMS
        );

        // Oversized JSON-RPC batch (> MAX_BATCH) is rejected with -32600.
        let big_batch = Value::Array(
            (0..=MAX_BATCH)
                .map(|i| json!({"jsonrpc": "2.0", "id": i, "method": "ping"}))
                .collect(),
        );
        let r = err(&big_batch.to_string()).await;
        assert_eq!(r["error"]["code"], RpcError::INVALID_REQUEST);
    }
}
