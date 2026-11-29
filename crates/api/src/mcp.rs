//! `/mcp`: the MCP server over Streamable HTTP, behind the same token as
//! `/v1`. Each message is one POST answered with JSON (`202` for a
//! notification); no session and no server-sent stream is kept (`GET` and
//! `DELETE` are `405`). The tools call the `/v1` routes in-process with
//! the caller's own `Authorization`, so the rights, the rate limit and the
//! actor are exactly those of a REST request.

use axum::Extension;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tower::ServiceExt;

use nikgob_mcp::{ApiRequest, ApiResponse, Backend, McpServer, Unreachable};

use crate::auth::Caller;
use crate::error::JSON;

/// The `/v1` routes, for the tools.
#[derive(Clone)]
pub struct Inner(pub Router);

/// Answers larger than this are cut off (a library dump would be).
const ANSWER_LIMIT: usize = 16 * 1024 * 1024;

enum InProcessAuth {
    Header(HeaderValue),
    Trusted(Caller),
}

/// The API called in-process with one caller's `Authorization` or mesh-verified
/// [`crate::Trusted`] identity.
pub struct InProcess {
    router: Router,
    auth: InProcessAuth,
}

impl InProcess {
    pub fn new(router: Router, auth: HeaderValue) -> Self {
        Self { router, auth: InProcessAuth::Header(auth) }
    }

    pub fn trusted(router: Router, caller: Caller) -> Self {
        Self { router, auth: InProcessAuth::Trusted(caller) }
    }
}

impl Backend for InProcess {
    async fn call(&self, r: ApiRequest) -> Result<ApiResponse, Unreachable> {
        let body = match &r.body {
            Some(v) => Body::from(serde_json::to_vec(v).unwrap_or_default()),
            None => Body::empty(),
        };
        let mut builder = Request::builder()
            .method(r.method.as_str())
            .uri(r.path.as_str())
            .header(header::CONTENT_TYPE, JSON);
        if let InProcessAuth::Header(auth) = &self.auth {
            builder = builder.header(header::AUTHORIZATION, auth.clone());
        }
        let mut req = builder.body(body).map_err(|e| Unreachable::Other(e.to_string()))?;
        if let InProcessAuth::Trusted(caller) = &self.auth {
            req.extensions_mut().insert(crate::Trusted(caller.clone()));
        }
        let resp = match self.router.clone().oneshot(req).await {
            Ok(resp) => resp,
            Err(never) => match never {},
        };
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), ANSWER_LIMIT).await.map_err(|e| Unreachable::Other(e.to_string()))?;
        let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        Ok(ApiResponse { status, body })
    }
}

/// `POST /mcp`: one JSON-RPC message (or a batch) in, its answer out.
pub async fn post(
    Extension(caller): Extension<Caller>,
    Extension(inner): Extension<Inner>,
    paired: Option<Extension<crate::Paired>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    // Mesh-authenticated tunnel callers carry `Paired` (inserted by `auth::guard`
    // only for `Trusted(caller)`) and have no HTTP `Authorization` header.
    let backend = if paired.is_some() {
        InProcess::trusted(inner.0, caller.clone())
    } else if let Some(auth) = headers.get(header::AUTHORIZATION).cloned() {
        InProcess::new(inner.0, auth)
    } else {
        return crate::error::ApiError::unauthorized().into_response();
    };
    let server = McpServer::with_caller(backend, caller.preset, caller.actor);
    let text = String::from_utf8_lossy(&bytes);
    match server.handle_text(&text).await {
        Some(answer) => {
            let mut r = Response::new(Body::from(answer));
            r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(JSON));
            r
        }
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// `GET` and `DELETE /mcp`: no stream and no session to end.
pub async fn other() -> Response {
    let mut r = StatusCode::METHOD_NOT_ALLOWED.into_response();
    r.headers_mut().insert(header::ALLOW, HeaderValue::from_static("POST"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use serde_json::json;

    /// The in-process call sends the caller's header and reads the answer.
    #[tokio::test]
    async fn the_routes_are_called_with_the_callers_token() {
        let app = Router::new().route(
            "/v1/echo",
            get(|h: HeaderMap| async move {
                let auth = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
                crate::error::Json(json!({"auth": auth}))
            }),
        );
        let b = InProcess::new(app, HeaderValue::from_static("Bearer nk_test"));
        let r = b.call(ApiRequest::get("/v1/echo")).await.unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body["auth"], "Bearer nk_test");
        let r = b.call(ApiRequest::get("/v1/none")).await.unwrap();
        assert_eq!(r.status, 404);
    }

    #[tokio::test]
    async fn get_is_not_allowed() {
        let r = other().await;
        assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn trusted_tunnel_caller_works_without_authorization_header_and_filters_guest_tools() {
        use nikgob_view::{ApiActor, ApiPreset};

        let inner = Router::new().route(
            "/v1/outputs",
            get(|t: Option<Extension<crate::Trusted>>| async move {
                let id = t.map(|e| e.0.0.token_id).unwrap_or_default();
                crate::error::Json(json!({"caller": id}))
            }),
        );
        let owner = Caller {
            token_id: "mesh:pi0001".into(),
            name: "Pi".into(),
            preset: ApiPreset::Full,
            actor: ApiActor::Owner,
        };
        let call_body = Bytes::from(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"outputs_list","arguments":{}}}).to_string(),
        );
        let resp = post(
            Extension(owner.clone()),
            Extension(Inner(inner.clone())),
            Some(Extension(crate::Paired)),
            HeaderMap::new(),
            call_body,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let text = v["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(text).unwrap()["caller"], "mesh:pi0001");

        // Without Paired and without Authorization header -> 401.
        let unauth = post(
            Extension(owner),
            Extension(Inner(inner.clone())),
            None,
            HeaderMap::new(),
            Bytes::from_static(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#),
        )
        .await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Guest caller (even with Full preset) over tunnel never sees Library or Destructive tools.
        let guest = Caller {
            token_id: "mesh:guest01".into(),
            name: "TV".into(),
            preset: ApiPreset::Full,
            actor: ApiActor::Guest,
        };
        let resp = post(
            Extension(guest),
            Extension(Inner(inner)),
            Some(Extension(crate::Paired)),
            HeaderMap::new(),
            Bytes::from_static(br#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let names: Vec<&str> = v["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"status_get"));
        assert!(!names.contains(&"library_trash"));
        assert!(!names.contains(&"library_feedback"));
        assert!(!names.contains(&"mesh_pin_items"));
    }
}
