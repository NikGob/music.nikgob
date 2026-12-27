//! `nikgob mcp`: the MCP server on stdin/stdout for a client on this
//! computer (Claude Code, Claude Desktop). It talks to the running player
//! over its API with `NIKGOB_TOKEN`, or automatically pairs with the
//! running player via `POST /v1/mcp/pair` when no token is configured (or
//! when `--pair` is passed); the API is at `NIKGOB_API_URL`, else where
//! settings.toml says it listens (127.0.0.1 and port 47210 by default).
//! stdout carries only the protocol (one JSON message a line); logs and
//! pairing hints go to stderr.

use std::sync::Arc;

use nikgob_core::settings::{API_PORT, ApiSettings, Settings};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::http::{AutoPair, HttpBackend};
use crate::pair;
use crate::protocol::McpServer;

/// Where the server finds the player and with which static token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub url: String,
    pub token: String,
}

/// CLI flags for `nikgob mcp` / `nikgob-mcp`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CliOptions {
    pub pair: bool,
    pub client: Option<String>,
    pub scope: Option<String>,
    pub url: Option<String>,
}

/// How the stdio server authenticates to the player API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthMode {
    Static(String),
    AutoPair {
        force_pair: bool,
        client_name: Option<String>,
        requested_scope: String,
    },
}

/// Resolved stdio server configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StdioConfig {
    pub url: String,
    pub auth: AuthMode,
}

/// The API's address on this computer as `[api]` of settings.toml has it:
/// the explicit address, or 127.0.0.1 for one that listens everywhere.
pub fn local_url(api: &ApiSettings) -> String {
    let ip = api.bind_ip();
    let host = match ip.as_str() {
        "0.0.0.0" | "" => "127.0.0.1".to_owned(),
        "::" => "[::1]".to_owned(),
        ip if ip.contains(':') && !ip.starts_with('[') => format!("[{ip}]"),
        ip => ip.to_owned(),
    };
    let port = if api.port == 0 { API_PORT } else { api.port };
    format!("http://{host}:{port}")
}

/// Parses flags after the program name (skipping a leading `"mcp"` subcommand
/// when invoked as `nikgob mcp ...`).
pub fn parse_args(args: &[String]) -> Result<CliOptions, String> {
    let mut opts = CliOptions::default();
    let mut i = usize::from(args.first().is_some_and(|a| a == "mcp"));
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--pair" {
            opts.pair = true;
            i += 1;
        } else if let Some(v) = arg.strip_prefix("--client=") {
            opts.client = Some(v.to_owned());
            i += 1;
        } else if arg == "--client" {
            let v = args.get(i + 1).ok_or_else(|| "--client requires a value".to_owned())?;
            opts.client = Some(v.clone());
            i += 2;
        } else if let Some(v) = arg.strip_prefix("--scope=") {
            opts.scope = Some(v.to_owned());
            i += 1;
        } else if arg == "--scope" {
            let v = args.get(i + 1).ok_or_else(|| "--scope requires owner, control or guest".to_owned())?;
            opts.scope = Some(v.clone());
            i += 2;
        } else if let Some(v) = arg.strip_prefix("--url=") {
            opts.url = Some(v.to_owned());
            i += 1;
        } else if arg == "--url" {
            let v = args.get(i + 1).ok_or_else(|| "--url requires a value".to_owned())?;
            opts.url = Some(v.clone());
            i += 2;
        } else {
            return Err(format!("unknown argument for mcp: {arg}"));
        }
    }
    Ok(opts)
}

fn resolve_url(url: Option<String>, api: Option<&ApiSettings>) -> Result<String, String> {
    match url.map(|u| u.trim().trim_end_matches('/').to_owned()).filter(|u| !u.is_empty()) {
        Some(u) if u.starts_with("http://") || u.starts_with("https://") => Ok(u),
        Some(u) => Err(format!("NIKGOB_API_URL must start with http://: {u}")),
        None => Ok(api.map_or_else(|| format!("http://127.0.0.1:{API_PORT}"), local_url)),
    }
}

/// The static-token config from the environment's `NIKGOB_TOKEN` and
/// `NIKGOB_API_URL` and settings.toml's `[api]` (`None`: not readable, the defaults).
pub fn config(token: Option<String>, url: Option<String>, api: Option<&ApiSettings>) -> Result<Config, String> {
    let token = token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).ok_or_else(|| {
        "NIKGOB_TOKEN is not set: create a token in the player (Settings → System → Detailed → API & MCP → “New token”) and pass it in the environment".to_owned()
    })?;
    let url = resolve_url(url, api)?;
    Ok(Config { url, token })
}

/// Resolves stdio config with automatic interactive pairing fallback when
/// `NIKGOB_TOKEN` is absent or `--pair` is set.
pub fn resolve_config(
    opts: &CliOptions,
    token: Option<String>,
    url_env: Option<String>,
    client_env: Option<String>,
    scope_env: Option<String>,
    api: Option<&ApiSettings>,
) -> Result<StdioConfig, String> {
    let url = resolve_url(opts.url.clone().or(url_env), api)?;
    let static_token = if opts.pair {
        None
    } else {
        token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty())
    };
    let auth = if let Some(tok) = static_token {
        AuthMode::Static(tok)
    } else {
        let client_name = opts
            .client
            .clone()
            .or(client_env)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let requested_scope = match opts
            .scope
            .as_deref()
            .or(scope_env.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => "guest".to_owned(),
            Some(raw) => pair::parse_scope(raw)
                .ok_or_else(|| format!("MCP scope must be owner, control or guest, got: {raw}"))?
                .to_owned(),
        };
        AuthMode::AutoPair { force_pair: opts.pair, client_name, requested_scope }
    };
    Ok(StdioConfig { url, auth })
}

/// The static-token config of this process: the environment and the player's
/// settings.toml.
pub fn config_from_env() -> Result<Config, String> {
    let settings = load_settings();
    config(std::env::var("NIKGOB_TOKEN").ok(), std::env::var("NIKGOB_API_URL").ok(), settings.as_ref().map(|s| &s.api))
}

fn load_settings() -> Option<Settings> {
    Settings::default_path().ok().and_then(|p| match Settings::load(&p) {
        Ok(s) => Some(s),
        Err(e) => {
            log::warn!("mcp: settings.toml not read ({e}), the API is looked for on its default port");
            None
        }
    })
}

/// Resolves this process's stdio config from CLI flags, environment, and
/// `settings.toml`.
pub fn stdio_config_from_env() -> Result<StdioConfig, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opts = parse_args(&args)?;
    let settings = load_settings();
    resolve_config(
        &opts,
        std::env::var("NIKGOB_TOKEN").ok(),
        std::env::var("NIKGOB_API_URL").ok(),
        std::env::var("NIKGOB_MCP_CLIENT").ok(),
        std::env::var("NIKGOB_MCP_SCOPE").ok(),
        settings.as_ref().map(|s| &s.api),
    )
}

/// Serves MCP on stdin/stdout until stdin closes. Returns the process's
/// exit code.
pub fn main() -> i32 {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let config = match stdio_config_from_env() {
        Ok(c) => c,
        Err(e) => {
            log::error!("mcp: {e}");
            eprintln!("{e}");
            return 2;
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("mcp: no runtime: {e}");
            return 1;
        }
    };
    match rt.block_on(serve_with(config)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("mcp: {e}");
            1
        }
    }
}

/// One request at most: the longest tool makes a few calls to the API,
/// each bounded by the client's own timeout.
const REQUEST_WAIT: std::time::Duration = std::time::Duration::from_secs(200);
/// The answers left are written within this once every request is done.
const FLUSH_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Serves MCP on stdin/stdout using a static token [`Config`].
pub async fn serve(config: Config) -> Result<(), String> {
    serve_with(StdioConfig { url: config.url, auth: AuthMode::Static(config.token) }).await
}

/// Reads messages a line each and answers each as it is done (requests run
/// side by side; their answers carry their ids). When stdin closes, the
/// requests still running are waited for (each at most [`REQUEST_WAIT`])
/// and their answers written before the end.
pub async fn serve_with(config: StdioConfig) -> Result<(), String> {
    let backend = match config.auth {
        AuthMode::Static(token) => HttpBackend::new(&config.url, &token)?,
        AuthMode::AutoPair { force_pair, client_name, requested_scope } => {
            let has_explicit_client = client_name.is_some();
            let b = HttpBackend::with_auto_pair(
                &config.url,
                AutoPair { client_name, requested_scope, ..AutoPair::default() },
            )?;
            if force_pair {
                if has_explicit_client {
                    b.pair_now().await.map_err(|e| e.message())?;
                } else {
                    b.defer_force_pair();
                }
            }
            b
        }
    };
    log::info!("mcp: on stdio, the player's API at {}", config.url);
    let server = Arc::new(McpServer::new(backend));
    // Requests at once at most: a client sends a few, never thousands.
    let (tx, mut rx) = mpsc::channel::<String>(64);
    let writer = tokio::spawn(async move {
        let mut out = tokio::io::stdout();
        while let Some(line) = rx.recv().await {
            if out.write_all(line.as_bytes()).await.is_err() || out.write_all(b"\n").await.is_err() || out.flush().await.is_err() {
                break;
            }
        }
    });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut running = JoinSet::new();
    loop {
        // The finished ones are let go as it reads.
        while running.try_join_next().is_some() {}
        let line = match lines.next_line().await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(e) => {
                log::warn!("mcp: stdin: {e}");
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        // Handle `initialize` inline before spawning subsequent pipelined lines
        // so `clientInfo.name` is always noted before the first API/pairing call.
        if crate::protocol::is_initialize_message(&line) {
            match tokio::time::timeout(REQUEST_WAIT, server.handle_text(&line)).await {
                Ok(Some(answer)) => {
                    let _ = tx.send(answer).await;
                }
                Ok(None) => {}
                Err(_) => log::warn!("mcp: initialize took longer than {} s, dropped", REQUEST_WAIT.as_secs()),
            }
            continue;
        }
        let server = server.clone();
        let tx = tx.clone();
        running.spawn(async move {
            match tokio::time::timeout(REQUEST_WAIT, server.handle_text(&line)).await {
                Ok(Some(answer)) => {
                    let _ = tx.send(answer).await;
                }
                Ok(None) => {}
                Err(_) => log::warn!("mcp: a request took longer than {} s, dropped", REQUEST_WAIT.as_secs()),
            }
        });
    }
    // The requests still running finish (each bounded), then their answers
    // are written.
    while running.join_next().await.is_some() {}
    drop(tx);
    let _ = tokio::time::timeout(FLUSH_WAIT, writer).await;
    log::info!("mcp: stdin closed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::settings::ApiAccess;

    fn api(access: ApiAccess, address: &str, port: u16) -> ApiSettings {
        ApiSettings { access, address: address.into(), port, ..ApiSettings::default() }
    }

    #[test]
    fn the_token_is_required() {
        assert!(config(None, None, None).unwrap_err().contains("NIKGOB_TOKEN"));
        assert!(config(Some("  ".into()), None, None).is_err());
        let c = config(Some(" nk_x ".into()), None, None).unwrap();
        assert_eq!(c, Config { url: "http://127.0.0.1:47210".into(), token: "nk_x".into() });
    }

    #[test]
    fn the_address_comes_from_the_environment_or_the_settings() {
        let c = config(Some("nk_x".into()), Some("http://192.168.0.157:47211/".into()), None).unwrap();
        assert_eq!(c.url, "http://192.168.0.157:47211");
        assert!(config(Some("nk_x".into()), Some("192.168.0.157:1".into()), None).is_err());
        let local = api(ApiAccess::Local, "", 47215);
        assert_eq!(config(Some("t".into()), None, Some(&local)).unwrap().url, "http://127.0.0.1:47215");
        assert_eq!(local_url(&api(ApiAccess::Network, "", 47210)), "http://127.0.0.1:47210");
        assert_eq!(local_url(&api(ApiAccess::Network, "192.168.0.157", 47210)), "http://192.168.0.157:47210");
        assert_eq!(local_url(&api(ApiAccess::Network, "::", 1)), "http://[::1]:1");
        assert_eq!(local_url(&api(ApiAccess::Network, "fe80::1", 2)), "http://[fe80::1]:2");
    }

    #[test]
    fn stdio_args_and_auto_pair_resolution() {
        let args: Vec<String> = ["mcp", "--pair", "--client", "Claude Desktop", "--scope=guest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let opts = parse_args(&args).unwrap();
        assert_eq!(
            opts,
            CliOptions {
                pair: true,
                client: Some("Claude Desktop".into()),
                scope: Some("guest".into()),
                url: None,
            }
        );

        // --pair overrides an existing NIKGOB_TOKEN.
        let resolved = resolve_config(&opts, Some("nk_existing".into()), None, None, None, None).unwrap();
        assert_eq!(
            resolved.auth,
            AuthMode::AutoPair {
                force_pair: true,
                client_name: Some("Claude Desktop".into()),
                requested_scope: "guest".into(),
            }
        );

        // Without NIKGOB_TOKEN, falls back cleanly to auto-pair with least-privilege Guest default.
        let auto = resolve_config(&CliOptions::default(), None, None, None, None, None).unwrap();
        assert_eq!(
            auto.auth,
            AuthMode::AutoPair {
                force_pair: false,
                client_name: None,
                requested_scope: "guest".into(),
            }
        );

        // Explicit --scope owner or NIKGOB_MCP_SCOPE=owner selects owner.
        let explicit_owner = resolve_config(
            &CliOptions { scope: Some("owner".into()), ..CliOptions::default() },
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            explicit_owner.auth,
            AuthMode::AutoPair {
                force_pair: false,
                client_name: None,
                requested_scope: "owner".into(),
            }
        );
        let env_owner = resolve_config(&CliOptions::default(), None, None, None, Some("owner".into()), None).unwrap();
        assert_eq!(
            env_owner.auth,
            AuthMode::AutoPair {
                force_pair: false,
                client_name: None,
                requested_scope: "owner".into(),
            }
        );

        // With NIKGOB_TOKEN and no --pair, stays on static Bearer token.
        let static_cfg = resolve_config(&CliOptions::default(), Some("nk_live".into()), None, None, None, None).unwrap();
        assert_eq!(static_cfg.auth, AuthMode::Static("nk_live".into()));

        // Invalid scope is rejected.
        let bad = CliOptions { scope: Some("admin".into()), ..CliOptions::default() };
        assert!(resolve_config(&bad, None, None, None, None, None).is_err());
    }
}
