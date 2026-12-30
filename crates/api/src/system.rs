//! Owner access to this device's updater.

use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use nikgob_view::{ApiActor, ApiPreset, Command, MeshPeerUpdateStatus};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::error::{ApiError, Json, body};
use crate::{Caller, Shared};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SystemUpdateAnswer {
    /// Version currently running on this device.
    pub version: String,
    /// Whether this device supports remote installation.
    pub can_update: bool,
    pub auto_update: bool,
    /// The same update state this device advertises to mesh peers.
    #[schema(value_type = Object)]
    pub status: MeshPeerUpdateStatus,
}

#[derive(Clone, Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SystemUpdateBody {
    /// `check` or `install`. May be omitted when setting `auto_update`.
    pub action: Option<String>,
    /// Change the automatic update setting before performing the action.
    pub auto_update: Option<bool>,
}

impl SystemUpdateBody {
    fn commands(self, remote_updatable: bool) -> Result<Vec<Command>, ApiError> {
        let action = self.action.map(|s| s.trim().to_ascii_lowercase());
        let command = match action.as_deref() {
            None if self.auto_update.is_none() => return Err(ApiError::bad_request("Give an action or auto_update")),
            None => None,
            Some("check") => Some(Command::CheckForUpdates { manual: true }),
            Some("install") if remote_updatable => Some(Command::InstallUpdateNow),
            Some("install") => {
                return Err(ApiError::of(
                    StatusCode::CONFLICT,
                    "update_unsupported",
                    "Self-update is not supported on this device",
                ));
            }
            Some(_) => return Err(ApiError::bad_request("action must be check or install")),
        };
        let mut cmds = Vec::with_capacity(2);
        if let Some(enabled) = self.auto_update {
            if enabled && !remote_updatable {
                return Err(ApiError::of(
                    StatusCode::CONFLICT,
                    "update_unsupported",
                    "Automatic updates are not supported on this device",
                ));
            }
            cmds.push(Command::SetAutoUpdate(enabled));
        }
        cmds.extend(command);
        Ok(cmds)
    }
}

fn require_owner_full(caller: &Caller) -> Result<(), ApiError> {
    if caller.actor == ApiActor::Owner && caller.preset == ApiPreset::Full {
        Ok(())
    } else {
        Err(ApiError::of(StatusCode::FORBIDDEN, "forbidden", "System updates require an owner with full access"))
    }
}

fn snapshot(sh: &Shared) -> SystemUpdateAnswer {
    let (version, peer) = {
        let st = sh.rt.state();
        (st.update.current_version.clone(), st.update.peer_update())
    };
    SystemUpdateAnswer { version, can_update: peer.can_update, auto_update: peer.auto_update, status: peer.status }
}

/// Read this device's version and update status. Requires an owner with full access.
#[utoipa::path(
    get,
    path = "/v1/system/update",
    tag = "system",
    responses(
        (status = 200, body = SystemUpdateAnswer),
        (status = 403, body = crate::error::ErrorBody),
    ),
    security(("bearer" = []))
)]
pub async fn update_status(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
) -> Result<Json<SystemUpdateAnswer>, ApiError> {
    require_owner_full(&caller)?;
    Ok(Json(snapshot(&sh)))
}

/// Check for updates, install now or change automatic updates. Requires an owner with full access.
#[utoipa::path(
    post,
    path = "/v1/system/update",
    tag = "system",
    request_body(content = SystemUpdateBody, content_type = "application/json"),
    responses(
        (status = 200, body = SystemUpdateAnswer),
        (status = 400, body = crate::error::ErrorBody),
        (status = 403, body = crate::error::ErrorBody),
        (status = 409, body = crate::error::ErrorBody),
        (status = 504, body = crate::error::ErrorBody),
    ),
    security(("bearer" = []))
)]
pub async fn update_action(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    bytes: Bytes,
) -> Result<Json<SystemUpdateAnswer>, ApiError> {
    require_owner_full(&caller)?;
    let b: SystemUpdateBody = body(&bytes)?;
    let remote_updatable = {
        let st = sh.rt.state();
        st.update.remote_updatable
    };
    let cmds = b.commands(remote_updatable)?;
    sh.run_by(Some(caller.actor), cmds).await?;
    Ok(Json(snapshot(&sh)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, header};
    use axum::response::Response;
    use nikgob_library::Library;
    use nikgob_runtime::{NullPlayback, Runtime, RuntimeConfig, RuntimeOptions};
    use nikgob_view::{ApiNewToken, Prefs};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::{ApiContext, LocalApi, Wake};

    const PATH: &str = "/v1/system/update";

    struct Fixture {
        rt: Runtime,
        sh: Arc<Shared>,
        local: LocalApi,
        _tmp: tempfile::TempDir,
    }

    async fn fixture(headless_daemon: bool) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::open_in_memory().unwrap();
        let wake = Wake::new();
        let w = wake.clone();
        let rt = Runtime::start_with(
            RuntimeConfig {
                library: library.clone(),
                library_dir: tmp.path().to_owned(),
                prefs: Prefs { library_dir: tmp.path().to_owned(), offline_mode: true, ..Default::default() },
                prefs_path: None,
                settings_path: Some(tmp.path().join("settings.toml")),
                import: None,
                streams: Vec::new(),
            },
            Box::new(NullPlayback),
            Arc::new(move || w.wake()),
            Default::default(),
            RuntimeOptions {
                headless_daemon,
                initial_network_offline: true,
                background_compute: false,
                userdata_export: false,
                ..Default::default()
            },
        );
        let ctx = ApiContext { runtime: rt.handle(), library, wake, media_roots: Vec::new() };
        let sh = Arc::new(Shared::new(ctx));
        // The worker publishes the updater's capabilities during startup.
        sh.run(Vec::new()).await.unwrap();
        let local = LocalApi::new(sh.clone());
        Fixture { rt, sh, local, _tmp: tmp }
    }

    fn owner() -> Caller {
        Caller { token_id: "mesh:abcdef0123".into(), name: "Pi".into(), actor: ApiActor::Owner, preset: ApiPreset::Full }
    }

    fn get() -> Request<Body> {
        Request::get(PATH).body(Body::empty()).unwrap()
    }

    fn post(text: &'static str) -> Request<Body> {
        Request::post(PATH).header(header::CONTENT_TYPE, "application/json").body(Body::from(text)).unwrap()
    }

    async fn read_json(r: Response, expected: StatusCode) -> Value {
        let status = r.status();
        let bytes = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status, expected, "{value}");
        value
    }

    impl Fixture {
        async fn as_owner(&self, req: Request<Body>, expected: StatusCode) -> Value {
            read_json(self.local.call(owner(), req).await, expected).await
        }

        async fn token(&self, actor: ApiActor, preset: ApiPreset) -> String {
            let (secret, token) = ApiNewToken::make("Test", preset, actor).unwrap();
            self.sh.run(vec![Command::ApiCreateToken(token)]).await.unwrap();
            secret
        }

        async fn with_token(&self, secret: &str, mut req: Request<Body>) -> Response {
            req.headers_mut().insert(header::AUTHORIZATION, format!("Bearer {secret}").parse().unwrap());
            self.local.router.clone().oneshot(req).await.unwrap()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_full_owners_can_read_or_change_updates() {
        let f = fixture(false).await;
        for req in [get(), post("{")] {
            let r = f.local.router.clone().oneshot(req).await.unwrap();
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        }
        for (actor, preset) in [
            (ApiActor::Guest, ApiPreset::Full),
            (ApiActor::Guest, ApiPreset::Control),
            (ApiActor::Owner, ApiPreset::Read),
            (ApiActor::Owner, ApiPreset::Control),
            (ApiActor::Agent, ApiPreset::Full),
            (ApiActor::Assistant, ApiPreset::Full),
        ] {
            let caller = Caller { actor, preset, ..owner() };
            let secret = f.token(actor, preset).await;
            let requests = || [get(), post(r#"{"action":"check"}"#), post("{")];
            for req in requests() {
                let r = f.local.call(caller.clone(), req).await;
                assert_eq!(r.status(), StatusCode::FORBIDDEN, "mesh {actor:?} {preset:?}");
            }
            for req in requests() {
                let r = f.with_token(&secret, req).await;
                assert_eq!(r.status(), StatusCode::FORBIDDEN, "token {actor:?} {preset:?}");
            }
        }
        let version = f.rt.state().update.current_version.clone();
        let expected = json!({
            "version": version, "can_update": false, "auto_update": false, "status": {"state": "idle"}
        });
        assert_eq!(f.as_owner(get(), StatusCode::OK).await, expected);
        let secret = f.token(ApiActor::Owner, ApiPreset::Full).await;
        let r = f.with_token(&secret, get()).await;
        assert_eq!(read_json(r, StatusCode::OK).await, expected);
        let r = f.with_token(&secret, post(r#"{"auto_update":false}"#)).await;
        assert_eq!(read_json(r, StatusCode::OK).await, expected);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn invalid_and_unsupported_requests_send_no_commands() {
        let f = fixture(false).await;
        let before = f.rt.state().api.synced;
        for text in [
            "",
            "   ",
            "{",
            "{}",
            r#"{"action":"reboot"}"#,
            r#"{"evil":1}"#,
            r#"{"action":null,"auto_update":null}"#,
            r#"{"action":" "}"#,
            r#"{"action":"download","auto_update":true}"#,
            r#"{"action":"check","extra":false}"#,
            r#"{"action":42}"#,
            r#"{"auto_update":"true"}"#,
        ] {
            let v = f.as_owner(post(text), StatusCode::BAD_REQUEST).await;
            assert_eq!(v["error"], "bad_request", "{text}");
        }
        for (text, message) in [
            (r#"{"action":"install"}"#, "Self-update is not supported on this device"),
            (r#"{"action":" INSTALL ","auto_update":false}"#, "Self-update is not supported on this device"),
            (r#"{"auto_update":true}"#, "Automatic updates are not supported on this device"),
            (r#"{"action":"check","auto_update":true}"#, "Automatic updates are not supported on this device"),
        ] {
            let v = f.as_owner(post(text), StatusCode::CONFLICT).await;
            assert_eq!(v, json!({"error": "update_unsupported", "message": message}), "{text}");
        }
        let after = f.rt.state().api.synced;
        assert_eq!(after, before);

        for text in [r#"{"action":"check"}"#, r#"{"auto_update":false}"#, r#"{"action":" ChEcK ","auto_update":false}"#] {
            let v = f.as_owner(post(text), StatusCode::OK).await;
            assert_eq!(v["can_update"], false);
            assert_eq!(v["auto_update"], false);
            assert_eq!(v, f.as_owner(get(), StatusCode::OK).await);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_reports_the_new_setting_and_offline_status() {
        let f = fixture(true).await;
        let supported = { f.rt.state().update.remote_updatable };
        if !supported {
            f.as_owner(post(r#"{"auto_update":true}"#), StatusCode::CONFLICT).await;
            return;
        }
        let v = f.as_owner(post(r#"{"auto_update":true}"#), StatusCode::OK).await;
        assert_eq!(v["can_update"], true);
        assert_eq!(v["auto_update"], true);
        assert_eq!(v, f.as_owner(get(), StatusCode::OK).await);
        let error = f.as_owner(post(r#"{"action":"invalid","auto_update":false}"#), StatusCode::BAD_REQUEST).await;
        assert_eq!(error["error"], "bad_request");
        assert_eq!(v, f.as_owner(get(), StatusCode::OK).await);
        let v = f.as_owner(post(r#"{"action":" ChEcK ","auto_update":false}"#), StatusCode::OK).await;
        assert_eq!(v["auto_update"], false);
        assert_eq!(v["status"]["state"], "error");
        assert_eq!(v, f.as_owner(get(), StatusCode::OK).await);
    }

    #[test]
    fn the_setting_precedes_the_requested_action() {
        for (action, command) in [
            (" cHeCk ", Command::CheckForUpdates { manual: true }),
            (" InStAlL ", Command::InstallUpdateNow),
        ] {
            let b = SystemUpdateBody { action: Some(action.into()), auto_update: Some(true) };
            assert_eq!(b.commands(true).unwrap(), vec![Command::SetAutoUpdate(true), command]);
        }
    }
}
