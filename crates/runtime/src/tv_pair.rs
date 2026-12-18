//! Quick Connect TV pairing (`nikgob://tv-pair?code=...` / Settings / Network Map).
//!
//! Flow when the user approves a 6-digit code shown on their LG TV:
//! 1. Normalize and validate the 6-digit code (and optional `target_host`).
//! 2. Verify the code is live via `GET <relay>/api/tv-pair/info?code=<code>` BEFORE
//!    touching `settings.toml` or minting a token.
//! 3. Enable the local HTTP API on LAN (`enabled = true`, `access = Network`) and
//!    mint a dedicated isolated Guest token (`ApiPreset::Full`, `ApiActor::Guest`)
//!    so the TV can browse and stream the catalog without seeing owner stats,
//!    recommendations, or liked songs, and without mutating the library.
//! 4. Wait briefly for `nikgob-api` to bind on a non-loopback address, detect a
//!    reachable LAN IPv4 address (preferring RFC1918 private LAN even when a VPN or
//!    Tailscale is active; never sending `127.0.0.1`), and call
//!    `POST <relay>/api/tv-pair/approve`.
//! 5. If approval fails, remove the newly minted token so `settings.toml` stays clean.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nikgob_core::i18n::{Locale, mesh_in};
use nikgob_core::settings::{ApiAccess, ApiActor, ApiPreset, ApiTokenRecord};
use nikgob_view::{ApiNewToken, MeshKind, MeshView, TvPairStatus, ViewState};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::{Later, Worker};

/// HTTP timeout for relay calls (`info` and `approve`).
const RELAY_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum time to wait for `nikgob-api` to bind on LAN after enabling it.
const API_BIND_WAIT: Duration = Duration::from_secs(3);
/// Poll cadence while waiting for `nikgob-api` to report its listening socket.
const API_BIND_POLL: Duration = Duration::from_millis(50);

/// Default relay base URL (matches `streams::share::DEFAULT_SHARE_API`, overridable
/// via `NIKGOB_TV_PAIR_API` for local testing).
pub(crate) fn relay_api_base() -> String {
    std::env::var("NIKGOB_TV_PAIR_API")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
        .unwrap_or_else(|| crate::streams::DEFAULT_SHARE_API.to_owned())
}

/// Normalizes a TV pairing code by stripping spaces, dashes, and underscores.
/// Returns `Some(six_digits)` only if the result is exactly 6 ASCII digits.
pub(crate) fn normalize_code(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '–' | '—' | '_'))
        .collect();
    if cleaned.len() == 6 && cleaned.bytes().all(|b| b.is_ascii_digit()) {
        Some(cleaned)
    } else {
        None
    }
}

/// Validates an optional explicit target host URL (`http://...` or `https://...`),
/// rejecting loopback/unspecified addresses, control characters, and overlong URLs.
pub(crate) fn validate_target_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.len() > 256 {
        return None;
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    if authority.is_empty() {
        return None;
    }
    let host_only = if let Some(after_open) = authority.strip_prefix('[') {
        after_open.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    if host_only.is_empty()
        || host_only.eq_ignore_ascii_case("localhost")
        || host_only == "127.0.0.1"
        || host_only == "0.0.0.0"
        || host_only == "::1"
    {
        return None;
    }
    if let Ok(ip) = host_only.parse::<Ipv4Addr>()
        && !is_usable_lan_ipv4(ip)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() && !ip.is_broadcast() && !ip.is_multicast()
}

fn parse_ipv4_from_str(raw: &str) -> Option<Ipv4Addr> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(ip) = s.parse::<Ipv4Addr>() {
        return Some(ip);
    }
    if let Ok(sock) = s.parse::<SocketAddr>()
        && let SocketAddr::V4(v4) = sock
    {
        return Some(*v4.ip());
    }
    s.split(':').next().and_then(|h| h.parse::<Ipv4Addr>().ok())
}

fn udp_local_ipv4(target: &str) -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect(target).ok()?;
    match sock.local_addr().ok()? {
        SocketAddr::V4(v4) => Some(*v4.ip()),
        SocketAddr::V6(_) => None,
    }
}

/// Detects this machine's reachable LAN IPv4 address for the TV to connect to.
///
/// Prefers an explicit configured non-loopback IPv4, then an RFC1918 LAN route
/// (even when Tailscale/VPN is active on the default internet route), then the
/// mesh-reported local address, and finally the default route IPv4. Never returns
/// `127.0.0.1` or `0.0.0.0`.
pub(crate) fn detect_lan_ipv4(explicit_addr: &str, mesh_addr: Option<&str>) -> Option<Ipv4Addr> {
    if let Some(ip) = parse_ipv4_from_str(explicit_addr).filter(|ip| is_usable_lan_ipv4(*ip)) {
        return Some(ip);
    }
    // Probe RFC1918 LAN targets first so VPN/Tailscale default routes don't mask Wi-Fi/Ethernet LAN.
    for probe in ["192.168.1.1:80", "192.168.0.1:80", "10.0.0.1:80", "172.16.0.1:80"] {
        if let Some(ip) = udp_local_ipv4(probe).filter(|ip| is_usable_lan_ipv4(*ip) && ip.is_private()) {
            return Some(ip);
        }
    }
    let mesh_ip = mesh_addr
        .and_then(parse_ipv4_from_str)
        .filter(|ip| is_usable_lan_ipv4(*ip));
    if let Some(ip) = mesh_ip.filter(|ip| ip.is_private()) {
        return Some(ip);
    }
    for probe in ["1.1.1.1:80", "8.8.8.8:80"] {
        if let Some(ip) = udp_local_ipv4(probe).filter(|ip| is_usable_lan_ipv4(*ip)) {
            return Some(ip);
        }
    }
    mesh_ip
}

/// Maps this device's mesh kind (or target platform) to the TV's saved server slot (`pc` | `pi` | `phone`).
pub(crate) fn slot_for_device(mesh: &MeshView) -> &'static str {
    if !mesh.this.id.is_empty() {
        return match mesh.this.kind {
            MeshKind::Phone => "phone",
            MeshKind::Pi | MeshKind::Server => "pi",
            MeshKind::Pc | MeshKind::Tv => "pc",
        };
    }
    if cfg!(target_os = "android") {
        "phone"
    } else {
        "pc"
    }
}

/// Friendly label for this device sent to the TV.
pub(crate) fn device_label(mesh: &MeshView, loc: Locale) -> String {
    let custom = mesh.name_setting.trim();
    if !custom.is_empty() {
        return custom.chars().take(48).collect();
    }
    let live = mesh.this.name.trim();
    if !live.is_empty() {
        return live.chars().take(48).collect();
    }
    let m = mesh_in(loc);
    if cfg!(target_os = "android") || mesh.this.kind == MeshKind::Phone {
        m.kind_phone.to_owned()
    } else if matches!(mesh.this.kind, MeshKind::Pi) {
        m.kind_pi.to_owned()
    } else {
        m.kind_pc.to_owned()
    }
}

fn sanitize_tv_device_name(raw: Option<&str>) -> String {
    let cleaned: String = raw
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "LG TV".to_owned()
    } else {
        cleaned
    }
}

fn is_loopback_bind(listening: &str) -> bool {
    listening.starts_with("127.0.0.1:")
        || listening.starts_with("[::1]:")
        || listening.to_ascii_lowercase().starts_with("localhost:")
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct TvPairInfo {
    #[serde(default)]
    pub(crate) valid: bool,
    #[serde(default)]
    pub(crate) device: Option<String>,
    #[serde(default)]
    pub(crate) expires_in: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ApprovePayload {
    pub(crate) code: String,
    pub(crate) host: String,
    pub(crate) token: String,
    pub(crate) label: String,
    pub(crate) slot: String,
    pub(crate) remote: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RelayError {
    NotFound,
    Network,
    Server(u16, String),
}

impl RelayError {
    pub(crate) fn message_in(&self, loc: Locale) -> String {
        let m = mesh_in(loc);
        match self {
            Self::NotFound => m.tv_pair_err_not_found.to_owned(),
            Self::Network => m.tv_pair_err_network.to_owned(),
            Self::Server(status, detail) if !detail.is_empty() => format!("HTTP {status}: {detail}"),
            Self::Server(status, _) => format!("{} (HTTP {status})", m.tv_pair_err_network),
        }
    }
}

fn build_http_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder().timeout(RELAY_TIMEOUT).build()
}

pub(crate) async fn fetch_pair_info(
    client: &reqwest::Client,
    api_base: &str,
    code: &str,
) -> Result<TvPairInfo, RelayError> {
    let url = format!("{}/api/tv-pair/info?code={code}", api_base.trim_end_matches('/'));
    let resp = client.get(&url).send().await.map_err(|e| {
        log::warn!("tv_pair: info request failed: {e}");
        RelayError::Network
    })?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(RelayError::NotFound);
    }
    if !status.is_success() {
        let detail = extract_error_detail(resp).await;
        return Err(RelayError::Server(status.as_u16(), detail));
    }
    let info: TvPairInfo = resp.json().await.map_err(|e| {
        log::warn!("tv_pair: info json parse failed: {e}");
        RelayError::Server(status.as_u16(), String::new())
    })?;
    if !info.valid {
        return Err(RelayError::NotFound);
    }
    Ok(info)
}

pub(crate) async fn post_pair_approve(
    client: &reqwest::Client,
    api_base: &str,
    payload: &ApprovePayload,
) -> Result<(), RelayError> {
    let url = format!("{}/api/tv-pair/approve", api_base.trim_end_matches('/'));
    let resp = client.post(&url).json(payload).send().await.map_err(|e| {
        log::warn!("tv_pair: approve request failed: {e}");
        RelayError::Network
    })?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(RelayError::NotFound);
    }
    if !status.is_success() {
        let detail = extract_error_detail(resp).await;
        return Err(RelayError::Server(status.as_u16(), detail));
    }
    Ok(())
}

async fn extract_error_detail(resp: reqwest::Response) -> String {
    #[derive(Deserialize)]
    struct ErrBody {
        error: Option<String>,
    }
    resp.json::<ErrBody>()
        .await
        .ok()
        .and_then(|b| b.error)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

async fn wait_for_lan_api(state: &Arc<RwLock<ViewState>>, timeout: Duration) -> Result<(), Option<String>> {
    let deadline = Instant::now() + timeout;
    loop {
        let (listening, error, configurable) = {
            let st = state.read();
            (st.api.listening.clone(), st.api.error.clone(), st.api.configurable)
        };
        if !configurable {
            return Ok(());
        }
        if let Some(err) = error {
            return Err(Some(err));
        }
        if let Some(addr) = listening
            && !is_loopback_bind(&addr)
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(None);
        }
        tokio::time::sleep(API_BIND_POLL).await;
    }
}

impl Worker {
    /// Stores a 6-digit pairing code arrived via deep link (`nikgob://tv-pair?code=...`
    /// or `https://music.nikgob.com/tv?code=...`) so Desktop and Mobile auto-open
    /// the Quick Connect TV dialog pre-filled with it.
    pub(crate) fn open_tv_pair_code(&mut self, code: String) {
        self.tv_pair_gen = self.tv_pair_gen.wrapping_add(1);
        self.publish(move |s| {
            s.tv_pair.pending_seq = s.tv_pair.pending_seq.wrapping_add(1);
            s.tv_pair.status = TvPairStatus::Idle;
            s.pending_tv_pair_code = Some(code);
        });
    }

    /// Resets TV pairing status and clears any pending deep-link code.
    pub(crate) fn clear_tv_pair(&mut self) {
        self.tv_pair_gen = self.tv_pair_gen.wrapping_add(1);
        self.publish(|s| {
            s.tv_pair.status = TvPairStatus::Idle;
            s.pending_tv_pair_code = None;
        });
    }

    fn tv_pair_fail(&mut self, msg: String) {
        let toast_msg = msg.clone();
        self.publish(move |s| s.tv_pair.status = TvPairStatus::Error(msg));
        self.toast_err(toast_msg, None);
    }

    /// Removes a newly minted token if relay approval failed so `settings.toml` stays clean.
    fn rollback_tv_pair_token(&mut self, token_id: &str) {
        let target = token_id.to_owned();
        let _ = self.api_save(move |a| {
            let before = a.tokens.len();
            a.tokens.retain(|t| t.id != target);
            a.tokens.len() != before
        });
    }

    /// Approves a 6-digit TV pairing code via the relay.
    pub(crate) fn approve_tv_pair(&mut self, raw_code: String, remote: bool, target_host: Option<String>) {
        let loc = self.locale();
        let m = mesh_in(loc);
        if self.is_guest() {
            self.tv_pair_fail(m.tv_pair_err_guest_only.to_owned());
            return;
        }
        let Some(code) = normalize_code(&raw_code) else {
            self.tv_pair_fail(m.tv_pair_err_code.to_owned());
            return;
        };
        let validated_host = match target_host.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => match validate_target_host(raw) {
                Some(h) => Some(h),
                None => {
                    self.tv_pair_fail(m.tv_pair_err_bad_host.to_owned());
                    return;
                }
            },
            None => None,
        };

        self.tv_pair_gen = self.tv_pair_gen.wrapping_add(1);
        let seq = self.tv_pair_gen;
        self.publish(|s| s.tv_pair.status = TvPairStatus::Working);

        let api_base = relay_api_base();
        let later = self.later_tx.clone();
        let code_for_info = code.clone();

        self.streaming.rt.spawn(async move {
            let client = match build_http_client() {
                Ok(c) => c,
                Err(e) => {
                    log::error!("tv_pair: http client build failed: {e}");
                    let _ = later.send(Later::new("tv pair client error", move |w| {
                        if w.tv_pair_gen == seq {
                            let msg = mesh_in(w.locale()).tv_pair_err_network.to_owned();
                            w.tv_pair_fail(msg);
                        }
                    }));
                    return;
                }
            };

            let info_res = fetch_pair_info(&client, &api_base, &code_for_info).await;
            let _ = later.send(Later::new("tv pair prepare", move |w| {
                if w.tv_pair_gen != seq {
                    return;
                }
                let info = match info_res {
                    Ok(info) => info,
                    Err(e) => {
                        let msg = e.message_in(w.locale());
                        w.tv_pair_fail(msg);
                        return;
                    }
                };
                w.tv_pair_prepare_and_approve(seq, client, api_base, code, remote, validated_host, info);
            }));
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn tv_pair_prepare_and_approve(
        &mut self,
        seq: u64,
        client: reqwest::Client,
        api_base: String,
        code: String,
        remote: bool,
        validated_host: Option<String>,
        info: TvPairInfo,
    ) {
        let loc = self.locale();
        let m = mesh_in(loc);
        let device_name = sanitize_tv_device_name(info.device.as_deref());

        let Some((secret, new_token)) = ApiNewToken::make(&device_name, ApiPreset::Full, ApiActor::Guest) else {
            self.tv_pair_fail(m.tv_pair_err_token.to_owned());
            return;
        };
        let token_id = new_token.id.clone();

        let record = ApiTokenRecord {
            id: new_token.id,
            name: new_token.name,
            preset: new_token.preset,
            actor: new_token.actor,
            hash: new_token.hash,
            created_ms: nikgob_library::now_ms(),
            last_used_ms: None,
            revoked_ms: None,
        };

        // Enable LAN API and save the isolated Guest token atomically in settings.toml.
        if let Err(why) = self.api_save(move |a| {
            a.enabled = true;
            let trimmed_addr = a.address.trim();
            if trimmed_addr == "127.0.0.1"
                || trimmed_addr == "::1"
                || trimmed_addr.eq_ignore_ascii_case("localhost")
            {
                a.address.clear();
            }
            if a.address.trim().is_empty() && a.access == ApiAccess::Local {
                a.access = ApiAccess::Network;
            }
            a.tokens.push(record);
            true
        }) {
            self.tv_pair_fail(why.to_owned());
            return;
        }

        let (explicit_addr, api_port, mesh_addr, slot, label) = {
            let st = self.state.read();
            (
                st.api.address.clone(),
                st.api.port,
                st.mesh.this.addr.clone(),
                slot_for_device(&st.mesh).to_owned(),
                device_label(&st.mesh, loc),
            )
        };

        let host = match validated_host {
            Some(h) => h,
            None => match detect_lan_ipv4(&explicit_addr, mesh_addr.as_deref()) {
                Some(ip) => format!("http://{ip}:{api_port}"),
                None => {
                    self.rollback_tv_pair_token(&token_id);
                    self.tv_pair_fail(m.tv_pair_err_no_lan.to_owned());
                    return;
                }
            },
        };

        let payload = ApprovePayload {
            code,
            host,
            token: secret,
            label,
            slot,
            remote,
        };
        let state_arc = Arc::clone(&self.state);
        let later = self.later_tx.clone();

        self.streaming.rt.spawn(async move {
            if let Err(bind_err) = wait_for_lan_api(&state_arc, API_BIND_WAIT).await {
                let _ = later.send(Later::new("tv pair api wait failed", move |w| {
                    if w.tv_pair_gen != seq {
                        return;
                    }
                    w.rollback_tv_pair_token(&token_id);
                    let msg = bind_err.unwrap_or_else(|| mesh_in(w.locale()).tv_pair_err_api_start.to_owned());
                    w.tv_pair_fail(msg);
                }));
                return;
            }

            let res = post_pair_approve(&client, &api_base, &payload).await;
            let _ = later.send(Later::new("tv pair approve done", move |w| {
                if w.tv_pair_gen != seq {
                    return;
                }
                match res {
                    Ok(()) => {
                        let connected_msg = mesh_in(w.locale()).tv_pair_connected.to_owned();
                        w.publish(move |s| {
                            s.tv_pair.status = TvPairStatus::Done { device: device_name };
                            s.pending_tv_pair_code = None;
                        });
                        w.toast_ok(connected_msg, None);
                    }
                    Err(e) => {
                        w.rollback_tv_pair_token(&token_id);
                        let msg = e.message_in(w.locale());
                        w.tv_pair_fail(msg);
                    }
                }
            }));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn normalize_code_strips_separators_and_requires_six_digits() {
        assert_eq!(normalize_code("482917").as_deref(), Some("482917"));
        assert_eq!(normalize_code(" 482 917 ").as_deref(), Some("482917"));
        assert_eq!(normalize_code("482-917").as_deref(), Some("482917"));
        assert_eq!(normalize_code("000_001").as_deref(), Some("000001"));
        assert_eq!(normalize_code("48291"), None);
        assert_eq!(normalize_code("4829178"), None);
        assert_eq!(normalize_code("48291a"), None);
        assert_eq!(normalize_code(""), None);
    }

    #[test]
    fn validate_target_host_accepts_lan_and_rejects_loopback_or_invalid() {
        assert_eq!(
            validate_target_host("http://192.168.0.157:47210/").as_deref(),
            Some("http://192.168.0.157:47210")
        );
        assert_eq!(
            validate_target_host("https://music-lan.home:47210").as_deref(),
            Some("https://music-lan.home:47210")
        );
        assert_eq!(validate_target_host("http://127.0.0.1:47210"), None);
        assert_eq!(validate_target_host("http://localhost:47210"), None);
        assert_eq!(validate_target_host("http://0.0.0.0:47210"), None);
        assert_eq!(validate_target_host("http://[::1]:47210"), None);
        assert_eq!(validate_target_host("ftp://192.168.0.10:21"), None);
        assert_eq!(validate_target_host("http://192.168.0.10:47210\nEvil"), None);
        assert_eq!(validate_target_host(""), None);
    }

    #[test]
    fn detect_lan_ipv4_prefers_explicit_non_loopback_and_never_returns_loopback() {
        assert_eq!(
            detect_lan_ipv4("192.168.0.157", None),
            Some(Ipv4Addr::new(192, 168, 0, 157))
        );
        // Loopback explicit address must be ignored.
        if let Some(ip) = detect_lan_ipv4("127.0.0.1", Some("192.168.1.44:47210")) {
            assert!(!ip.is_loopback());
            assert!(!ip.is_unspecified());
        }
        // Unusable explicit 0.0.0.0 must also be ignored.
        if let Some(ip) = detect_lan_ipv4("0.0.0.0", Some("10.0.0.5")) {
            assert!(!ip.is_loopback());
            assert!(!ip.is_unspecified());
        }
    }

    #[test]
    fn slot_for_device_maps_mesh_kinds() {
        let mut m = MeshView::default();
        m.this.id = "node1".into();
        m.this.kind = MeshKind::Phone;
        assert_eq!(slot_for_device(&m), "phone");
        m.this.kind = MeshKind::Pi;
        assert_eq!(slot_for_device(&m), "pi");
        m.this.kind = MeshKind::Server;
        assert_eq!(slot_for_device(&m), "pi");
        m.this.kind = MeshKind::Pc;
        assert_eq!(slot_for_device(&m), "pc");
    }

    #[tokio::test]
    async fn relay_info_and_approve_roundtrip_and_404_error() {
        let server = MockServer::start().await;
        let client = build_http_client().unwrap();

        Mock::given(method("GET"))
            .and(path("/api/tv-pair/info"))
            .and(query_param("code", "482917"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "valid": true,
                "device": "LG OLED C3",
                "expires_in": 240
            })))
            .mount(&server)
            .await;

        let info = fetch_pair_info(&client, &server.uri(), "482917").await.unwrap();
        assert!(info.valid);
        assert_eq!(info.device.as_deref(), Some("LG OLED C3"));

        let payload = ApprovePayload {
            code: "482917".into(),
            host: "http://192.168.0.157:47210".into(),
            token: "nk_test_guest_secret".into(),
            label: "Desktop PC".into(),
            slot: "pc".into(),
            remote: false,
        };

        Mock::given(method("POST"))
            .and(path("/api/tv-pair/approve"))
            .and(body_json(&payload))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "ok": true })))
            .mount(&server)
            .await;

        post_pair_approve(&client, &server.uri(), &payload).await.unwrap();

        Mock::given(method("GET"))
            .and(path("/api/tv-pair/info"))
            .and(query_param("code", "000000"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "error": "Code not found or expired"
            })))
            .mount(&server)
            .await;

        let err = fetch_pair_info(&client, &server.uri(), "000000").await.unwrap_err();
        assert_eq!(err, RelayError::NotFound);
        assert_eq!(err.message_in(Locale::Ru), "Код не найден или истёк");
        assert_eq!(err.message_in(Locale::En), "Code not found or expired");
    }
}
