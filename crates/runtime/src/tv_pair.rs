//! Quick Connect TV pairing (`nikgob://tv-pair?code=...` / Settings / Network Map).
//!
//! Flow when the user approves a 6-digit code shown on their LG TV:
//! 1. Normalize and validate the 6-digit code (and optional `target_host`).
//! 2. Verify the code is live via `GET <relay>/api/tv-pair/info?code=<code>` BEFORE
//!    touching `settings.toml` or minting a token.
//! 3. Enable the local HTTP API on LAN (`enabled = true`, `access = Network`) and
//!    mint a dedicated isolated Guest token (`ApiPreset::Full`, `ApiActor::Guest`)
//!    kept strictly in memory while pending so the TV can browse and stream the
//!    catalog without seeing owner stats, recommendations, or liked songs, and
//!    without mutating `settings.toml` or gossiping over Mesh before approval.
//! 4. Wait briefly for `nikgob-api` to bind on a non-loopback address, detect a
//!    reachable LAN IPv4 address (preferring RFC1918 private LAN even when a VPN or
//!    Tailscale is active; never sending `127.0.0.1`), and call
//!    `POST <relay>/api/tv-pair/approve`.
//! 5. Only once relay approval succeeds for the active attempt, persist the token
//!    atomically to `settings.toml` (superseding older same-device Guest tokens);
//!    on failure or cancellation simply drop the in-memory pending token.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nikgob_core::i18n::{Locale, mesh_in};
use nikgob_core::settings::{ApiAccess, ApiActor, ApiPreset, ApiSettings, ApiTokenRecord};
use nikgob_view::{ApiNewToken, ApiTokenView, ApiView, Command, MeshKind, MeshScope, MeshView, TvPairStatus, ViewState};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Later, Worker};

/// HTTP timeout for relay calls (`info` and `approve`).
const RELAY_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum time to wait for `nikgob-api` to bind on LAN after enabling it.
const API_BIND_WAIT: Duration = Duration::from_secs(3);
/// Poll cadence while waiting for `nikgob-api` to report its listening socket.
const API_BIND_POLL: Duration = Duration::from_millis(50);
/// Default Hashcash SHA-256 leading-zero-bit difficulty for `POST /api/tv-pair/approve`.
const TV_PAIR_POW_BITS: u32 = 16;
/// Maximum Hashcash PoW difficulty we will solve on a single server-requested retry.
const MAX_TV_PAIR_POW_RETRY_BITS: u32 = 22;

fn is_loopback_http_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some(after) = authority.strip_prefix('[') {
        let Some((inside, _)) = after.split_once(']') else {
            return false;
        };
        inside
    } else {
        authority.split(':').next().unwrap_or("")
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

fn is_allowed_relay_base(url: &str) -> bool {
    url.starts_with("https://") || is_loopback_http_url(url)
}

/// Default relay base URL (matches `streams::share::DEFAULT_SHARE_API`, overridable
/// via `NIKGOB_TV_PAIR_API` for HTTPS or loopback local testing).
pub(crate) fn relay_api_base() -> String {
    std::env::var("NIKGOB_TV_PAIR_API")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| is_allowed_relay_base(s))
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
/// rejecting loopback/unspecified/link-local/multicast/CGNAT/benchmark addresses
/// (including IPv4-mapped IPv6 via `IpAddr::to_canonical()`), userinfo (`@`),
/// control characters, and overlong URLs (`SEC-03` / `SEC-13`).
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
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host_only, port_str) = if let Some(after_open) = authority.strip_prefix('[') {
        let (inside, after_close) = after_open.split_once(']')?;
        if inside.is_empty() || inside.contains('[') || inside.contains(']') {
            return None;
        }
        let port = if after_close.is_empty() {
            None
        } else {
            Some(after_close.strip_prefix(':')?)
        };
        (inside, port)
    } else {
        if authority.contains('[') || authority.contains(']') {
            return None;
        }
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if let Some(port) = port_str
        && (port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) || !port.parse::<u16>().is_ok_and(|p| p > 0))
    {
        return None;
    }
    if host_only.is_empty() || host_only.eq_ignore_ascii_case("localhost") || host_only.ends_with(".localhost") {
        return None;
    }
    if let Ok(ip) = host_only.parse::<IpAddr>() {
        if !is_usable_lan_ip(ip) {
            return None;
        }
    } else if authority.starts_with('[') {
        // Bracketed authority MUST be a valid IPv6 literal.
        return None;
    }
    Some(trimmed.to_owned())
}

fn is_usable_lan_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => is_usable_lan_ipv4(v4),
        IpAddr::V6(v6) => is_usable_lan_ipv6(v6),
    }
}

fn is_usable_lan_ipv6(ip: Ipv6Addr) -> bool {
    let s0 = ip.segments()[0];
    let is_link_local = (s0 & 0xffc0) == 0xfe80;
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() && !is_link_local
}

fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_link_local()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && !is_cgnat_v4(ip)
        && !is_benchmark_v4(ip)
}

/// Tailscale / carrier-grade NAT (`100.64.0.0/10`), not directly reachable on local Wi-Fi.
fn is_cgnat_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xc0) == 64
}

/// RFC 2544 benchmark range (`198.18.0.0/15`), commonly used by Clash / sing-box / V2Ray fake-IP TUNs.
fn is_benchmark_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 198 && (o[1] & 0xfe) == 18
}

/// Windows ICS / Mobile Hotspot virtual subnet (`192.168.137.0/24`).
fn is_windows_ics_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 192 && o[1] == 168 && o[2] == 137
}

/// True for VPN tunnels, containers, hypervisors, or cellular interfaces that a TV on Wi-Fi cannot reach.
fn is_virtual_or_non_lan_iface(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    const STARTS: &[&str] = &[
        "tailscale", "vethernet", "docker", "veth", "br-", "virbr", "vmnet", "vboxnet", "virtualbox", "vmware",
        "zerotier", "zt", "wg", "tun", "tap", "utun", "ppp", "lxc", "lxd", "podman", "cni", "flannel", "cali",
        "hyper-v", "wsl", "npcap", "teredo", "isatap", "loopback", "rmnet", "ccmni", "pdp", "wwan", "cellular",
        "dummy",
    ];
    const HAS: &[&str] = &[
        "tailscale", "hyper-v", "virtual", "vpn", "wsl", "docker", "vmware", "zerotier", "wireguard", "hotspot",
        "loopback",
    ];
    STARTS.iter().any(|p| n.starts_with(p)) || HAS.iter().any(|p| n.contains(p))
}

/// True for common physical Wi-Fi / Ethernet interface names across Android, Linux, macOS, and Windows.
fn is_preferred_lan_iface(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    n.starts_with("wlan")
        || n.starts_with("eth")
        || n.starts_with("en")
        || n.starts_with("wl")
        || n.contains("wi-fi")
        || n.contains("wifi")
        || n.contains("wireless")
        || n.contains("ethernet")
        || n.contains("беспровод")
}

/// Candidate interface entry `(name, ip, usable)` used by [`pick_lan_ipv4`].
#[derive(Clone, Debug)]
struct IfaceV4 {
    name: String,
    ip: Ipv4Addr,
    usable: bool,
}

fn local_ifaces_v4() -> Vec<IfaceV4> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| {
            let ip = match i.ip() {
                std::net::IpAddr::V4(v4) => v4,
                std::net::IpAddr::V6(_) => return None,
            };
            let down = matches!(
                i.oper_status,
                if_addrs::IfOperStatus::Down
                    | if_addrs::IfOperStatus::NotPresent
                    | if_addrs::IfOperStatus::LowerLayerDown
            );
            let usable = !down && !i.is_p2p && !i.is_loopback();
            Some(IfaceV4 { name: i.name, ip, usable })
        })
        .collect()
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

/// True when `local` belongs to the same RFC1918 subnet family as `probe_ip`,
/// proving the OS selected a direct on-link LAN route rather than a VPN default route.
fn matches_probe_subnet(local: Ipv4Addr, probe_ip: Ipv4Addr) -> bool {
    let l = local.octets();
    let p = probe_ip.octets();
    match p[0] {
        192 if p[1] == 168 => l[0] == 192 && l[1] == 168 && l[2] == p[2],
        10 => l[0] == 10,
        172 if (16..=31).contains(&p[1]) => l[0] == 172 && (16..=31).contains(&l[1]),
        _ => false,
    }
}

/// Pure LAN IPv4 selection logic over explicit config, mesh address, and local OS interfaces.
fn pick_lan_ipv4(explicit_addr: &str, mesh_addr: Option<&str>, ifaces: &[IfaceV4]) -> Option<Ipv4Addr> {
    if let Some(ip) = parse_ipv4_from_str(explicit_addr).filter(|ip| is_usable_lan_ipv4(*ip)) {
        return Some(ip);
    }
    let mesh_ip = mesh_addr
        .and_then(parse_ipv4_from_str)
        .filter(|ip| is_usable_lan_ipv4(*ip));

    let mut candidates: Vec<(u8, u8, Ipv4Addr)> = ifaces
        .iter()
        .filter(|i| {
            i.usable
                && is_usable_lan_ipv4(i.ip)
                && i.ip.is_private()
                && !is_virtual_or_non_lan_iface(&i.name)
        })
        .map(|i| {
            let ics_rank = u8::from(is_windows_ics_v4(i.ip));
            let pref_rank = if mesh_ip == Some(i.ip) && ics_rank == 0 {
                0
            } else if is_preferred_lan_iface(&i.name) {
                1
            } else {
                2
            };
            (ics_rank, pref_rank, i.ip)
        })
        .collect();
    candidates.sort();
    if let Some((_, _, ip)) = candidates.first().copied() {
        return Some(ip);
    }

    if let Some(ip) = mesh_ip.filter(|ip| ip.is_private() && !is_windows_ics_v4(*ip)) {
        return Some(ip);
    }

    // Fallback when interface enumeration is unavailable: only accept a UDP probe
    // whose local IP matches the probed RFC1918 subnet (never a VPN tunnel IP).
    for (probe, target_ip) in [
        ("192.168.0.1:80", Ipv4Addr::new(192, 168, 0, 1)),
        ("192.168.1.1:80", Ipv4Addr::new(192, 168, 1, 1)),
        ("10.0.0.1:80", Ipv4Addr::new(10, 0, 0, 1)),
        ("172.16.0.1:80", Ipv4Addr::new(172, 16, 0, 1)),
    ] {
        if let Some(ip) = udp_local_ipv4(probe)
            .filter(|ip| is_usable_lan_ipv4(*ip) && ip.is_private() && !is_windows_ics_v4(*ip) && matches_probe_subnet(*ip, target_ip))
        {
            return Some(ip);
        }
    }

    if let Some(ip) = mesh_ip {
        return Some(ip);
    }
    for probe in ["1.1.1.1:80", "8.8.8.8:80"] {
        if let Some(ip) = udp_local_ipv4(probe).filter(|ip| is_usable_lan_ipv4(*ip) && ip.is_private()) {
            return Some(ip);
        }
    }
    None
}

/// Detects this machine's reachable LAN IPv4 address for the TV to connect to.
///
/// Prefers an explicit configured non-loopback IPv4, then physical (non-VPN,
/// non-virtual, non-ICS) OS interfaces via `if-addrs`, then the mesh-reported
/// private LAN address, and finally a subnet-verified UDP probe. Never returns
/// `127.0.0.1`, `0.0.0.0`, Tailscale `100.64/10`, or a VPN `tun0` IP.
pub(crate) fn detect_lan_ipv4(explicit_addr: &str, mesh_addr: Option<&str>) -> Option<Ipv4Addr> {
    let ifaces = local_ifaces_v4();
    pick_lan_ipv4(explicit_addr, mesh_addr, &ifaces)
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
    let filtered: String = raw
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let mut slice = filtered.trim_start();
    while nikgob_view::has_reserved_mcp_prefix(slice) {
        slice = slice
            .get(nikgob_view::MCP_TOKEN_PREFIX.len()..)
            .unwrap_or("")
            .trim_start();
    }
    let cleaned: String = slice.trim().chars().take(48).collect::<String>().trim_end().to_owned();
    if cleaned.is_empty() || nikgob_view::is_mcp_token(&cleaned) {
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TvPairHost {
    pub(crate) host: String,
    pub(crate) label: String,
    pub(crate) slot: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ApprovePayload {
    pub(crate) code: String,
    pub(crate) host: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) hosts: Vec<TvPairHost>,
    pub(crate) token: String,
    pub(crate) label: String,
    pub(crate) slot: String,
    pub(crate) remote: bool,
}

fn slot_of_kind(kind: MeshKind) -> &'static str {
    match kind {
        MeshKind::Phone => "phone",
        MeshKind::Pi | MeshKind::Server => "pi",
        MeshKind::Pc | MeshKind::Tv => "pc",
    }
}

fn host_priority(kind: MeshKind, online: bool) -> (u8, u8) {
    let online_rank = u8::from(!online);
    let kind_rank = match kind {
        MeshKind::Pi | MeshKind::Server => 0,
        MeshKind::Pc => 1,
        MeshKind::Phone => 2,
        MeshKind::Tv => 3,
    };
    (online_rank, kind_rank)
}

/// Parses a `major.minor.patch` prefix (ignoring an optional leading `v`/`V`
/// and any `-pre` / `+build` suffix).
fn parse_semver_triple(version: &str) -> Option<(u32, u32, u32)> {
    let trimmed = version.trim();
    let core = trimmed.strip_prefix('v').or_else(|| trimmed.strip_prefix('V')).unwrap_or(trimmed);
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor, patch))
}

/// True when `version` parses as a release older than `0.2.4` (which does not
/// sync `Presence.guest_tokens`, so it cannot accept a Mesh-synced TV token).
fn is_pre_guest_token_sync_version(version: &str) -> bool {
    parse_semver_triple(version).is_some_and(|v| v < (0, 2, 4))
}

/// Collects all reachable home-LAN RFC1918 hosts across the Mesh ring + self,
/// excluding TVs, `MeshScope::Guest` peers, and peers reported as older than
/// `0.2.4` (which do not receive Mesh-synced `guest_tokens`), ordered by
/// reliability: online Raspberry Pi / Server -> online PC -> online Phone ->
/// offline fallbacks.
pub(crate) fn collect_ring_hosts(
    mesh: &MeshView,
    self_ip: Option<Ipv4Addr>,
    api_port: u16,
    loc: Locale,
) -> Vec<TvPairHost> {
    let mut ranked: Vec<((u8, u8), TvPairHost)> = Vec::new();
    let self_kind = if !mesh.this.id.is_empty() {
        mesh.this.kind
    } else if cfg!(target_os = "android") {
        MeshKind::Phone
    } else {
        MeshKind::Pc
    };
    if let Some(ip) = self_ip {
        ranked.push((
            host_priority(self_kind, true),
            TvPairHost {
                host: format!("http://{ip}:{api_port}"),
                label: device_label(mesh, loc),
                slot: slot_for_device(mesh).to_owned(),
            },
        ));
    }
    for node in &mesh.nodes {
        if node.kind == MeshKind::Tv
            || node.scope == MeshScope::Guest
            || node.version.as_deref().is_some_and(is_pre_guest_token_sync_version)
        {
            continue;
        }
        let Some(ip) = node
            .addr
            .as_deref()
            .and_then(parse_ipv4_from_str)
            .filter(|ip| is_usable_lan_ipv4(*ip) && ip.is_private() && !is_windows_ics_v4(*ip))
        else {
            continue;
        };
        let label = if node.name.trim().is_empty() {
            slot_of_kind(node.kind).to_owned()
        } else {
            node.name.trim().chars().take(48).collect()
        };
        ranked.push((
            host_priority(node.kind, node.online),
            TvPairHost {
                host: format!("http://{ip}:{api_port}"),
                label,
                slot: slot_of_kind(node.kind).to_owned(),
            },
        ));
    }
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.host.cmp(&b.1.host)));
    let mut out = Vec::new();
    for (_, entry) in ranked {
        if !out.iter().any(|e: &TvPairHost| e.host == entry.host) {
            out.push(entry);
        }
    }
    out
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
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .timeout(RELAY_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn count_leading_zero_bits(bytes: &[u8]) -> u32 {
    let mut bits = 0u32;
    for &b in bytes {
        if b == 0 {
            bits += 8;
        } else {
            bits += b.leading_zeros();
            break;
        }
    }
    bits
}

/// Computes a Hashcash v1 `X-Share-PoW` header (`v1:<ts>:<bits>:<nonce>`) bound
/// to the raw request `body` bytes (matching `share-api/src/pow.ts`).
pub(crate) fn solve_tv_pair_pow(body: &[u8], bits: u32, timestamp_sec: u64) -> String {
    let body_hash = hex_lower(&Sha256::digest(body));
    let prefix = format!("nikgob-pow:v1:{timestamp_sec}:{bits}:{body_hash}:");
    let mut base = Sha256::new();
    base.update(prefix.as_bytes());
    let mut nonce = 0u64;
    loop {
        let nonce_str = format!("{nonce:x}");
        let mut h = base.clone();
        h.update(nonce_str.as_bytes());
        let digest = h.finalize();
        if count_leading_zero_bits(&digest) >= bits {
            return format!("v1:{timestamp_sec}:{bits}:{nonce_str}");
        }
        nonce = nonce.wrapping_add(1);
    }
}

#[derive(Deserialize)]
struct PowChallengeBody {
    pow_bits: Option<u32>,
    error: Option<String>,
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
    let body_bytes = serde_json::to_vec(payload).map_err(|e| {
        log::warn!("tv_pair: approve serialize failed: {e}");
        RelayError::Network
    })?;

    let mut bits = TV_PAIR_POW_BITS;
    let mut retried_pow = false;
    loop {
        let now_sec = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let pow_input = body_bytes.clone();
        let pow_header = tokio::task::spawn_blocking(move || solve_tv_pair_pow(&pow_input, bits, now_sec))
            .await
            .map_err(|_| RelayError::Network)?;

        let resp = client
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header("X-Share-PoW", pow_header)
            .body(body_bytes.clone())
            .send()
            .await
            .map_err(|e| {
                log::warn!("tv_pair: approve request failed: {e}");
                RelayError::Network
            })?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(RelayError::NotFound);
        }
        if status == reqwest::StatusCode::FORBIDDEN && !retried_pow {
            let parsed = resp.json::<PowChallengeBody>().await.ok();
            if let Some(need_bits) = parsed.as_ref().and_then(|b| b.pow_bits)
                && need_bits > bits
                && need_bits <= MAX_TV_PAIR_POW_RETRY_BITS
            {
                bits = need_bits;
                retried_pow = true;
                continue;
            }
            let detail = parsed
                .and_then(|b| b.error)
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            return Err(RelayError::Server(status.as_u16(), detail));
        }
        let detail = extract_error_detail(resp).await;
        return Err(RelayError::Server(status.as_u16(), detail));
    }
}

/// True when the local API is already configured to accept home-network
/// connections (not disabled and not restricted to loopback).
pub(crate) fn api_exposes_lan(api: &ApiView) -> bool {
    if !api.enabled {
        return false;
    }
    let addr = api.address.trim();
    if addr.is_empty() {
        api.access == ApiAccess::Network
    } else {
        !addr.eq_ignore_ascii_case("localhost")
            && addr != "127.0.0.1"
            && addr != "::1"
            && addr
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .ok()
                .is_none_or(|ip| !ip.to_canonical().is_loopback())
    }
}

fn lan_api_confirmation_message(loc: Locale) -> String {
    match loc {
        Locale::Ru => "Для подключения ТВ сначала явно включите локальный API для домашней сети (0.0.0.0) в Настройках → Сеть → API и MCP — это откроет локальный API для устройств в вашей Wi‑Fi сети.".to_owned(),
        _ => "To connect a TV, explicitly enable the Local API for the home network (0.0.0.0) in Settings → Network → API & MCP first — this exposes the local API on your LAN.".to_owned(),
    }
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
    /// Aborts any in-flight Quick Connect TV pairing network/bind task.
    pub(crate) fn abort_tv_pair_task(&mut self) {
        if let Some(handle) = self.tv_pair_task.take() {
            handle.abort();
        }
    }

    /// Stores a 6-digit pairing code arrived via deep link (`nikgob://tv-pair?code=...`
    /// or `https://music.nikgob.com/tv?code=...`) so Desktop and Mobile auto-open
    /// the Quick Connect TV dialog pre-filled with it.
    pub(crate) fn open_tv_pair_code(&mut self, code: String) {
        self.tv_pair_gen = self.tv_pair_gen.wrapping_add(1);
        self.abort_tv_pair_task();
        self.clear_pending_tv_tokens();
        self.publish(move |s| {
            s.tv_pair.pending_seq = s.tv_pair.pending_seq.wrapping_add(1);
            s.tv_pair.status = TvPairStatus::Idle;
            s.pending_tv_pair_code = Some(code);
        });
    }

    /// Resets TV pairing status and clears any pending deep-link code.
    pub(crate) fn clear_tv_pair(&mut self) {
        self.tv_pair_gen = self.tv_pair_gen.wrapping_add(1);
        self.abort_tv_pair_task();
        self.clear_pending_tv_tokens();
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
}

/// Records a durable revocation tombstone for a TV pairing token whose relay
/// approval raced with user cancellation, ensuring neither this device nor
/// Mesh peers can ever accept it as live.
fn record_cancelled_tv_token_tombstone(
    api: &mut ApiSettings,
    mut record: ApiTokenRecord,
    now: i64,
) -> bool {
    if let Some(existing) = api.tokens.iter_mut().find(|t| t.id == record.id) {
        if existing.revoked_ms.is_none() {
            existing.revoked_ms = Some(now);
            return true;
        }
        return false;
    }
    record.revoked_ms = Some(now);
    api.tokens.push(record);
    true
}

/// Atomically persists an approved TV Guest token into `api`, clamping
/// `created_ms` above any existing same-device Guest token (for deterministic
/// Mesh deduplication under clock skew) and tombstoning older active tokens
/// for the same TV device name.
fn commit_approved_tv_token(
    api: &mut ApiSettings,
    mut record: ApiTokenRecord,
    device_key: &str,
    now: i64,
) -> bool {
    let max_prev = api
        .tokens
        .iter()
        .filter(|t| crate::api::is_tv_guest_token(t) && crate::api::guest_token_name_key(&t.name) == device_key)
        .map(|t| t.created_ms)
        .max();
    if let Some(prev) = max_prev {
        record.created_ms = record.created_ms.max(prev.saturating_add(1));
    }
    let keep_id = record.id.clone();
    api.tokens.push(record);
    if !device_key.is_empty() {
        supersede_same_tv_tokens(&mut api.tokens, &keep_id, device_key, now);
    }
    true
}

fn supersede_same_tv_tokens(tokens: &mut [ApiTokenRecord], keep_id: &str, device_key: &str, now: i64) -> bool {
    let mut changed = false;
    for t in tokens.iter_mut() {
        if crate::api::is_tv_guest_token(t)
            && t.revoked_ms.is_none()
            && t.id != keep_id
            && crate::api::guest_token_name_key(&t.name) == device_key
        {
            t.revoked_ms = Some(now);
            changed = true;
        }
    }
    changed
}

impl Worker {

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
        self.abort_tv_pair_task();
        self.clear_pending_tv_tokens();
        let seq = self.tv_pair_gen;
        self.publish(|s| s.tv_pair.status = TvPairStatus::Working);

        let api_base = relay_api_base();
        let later = self.later_tx.clone();
        let code_for_info = code.clone();

        self.tv_pair_task = Some(self.streaming.rt.spawn(async move {
            let client = match build_http_client() {
                Ok(c) => c,
                Err(e) => {
                    log::error!("tv_pair: http client build failed: {e}");
                    let _ = later.send(Later::new("tv pair client error", move |w| {
                        if w.tv_pair_gen == seq {
                            w.tv_pair_task = None;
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
                w.tv_pair_task = None;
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
        }));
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

        // SEC-03: Never silently flip a disabled or loopback-only Owner API onto
        // 0.0.0.0 (`ApiAccess::Network`) — require explicit user confirmation first.
        let (api_view, explicit_addr, api_port, mesh_snapshot) = {
            let st = self.state.read();
            (st.api.clone(), st.api.address.clone(), st.api.port, st.mesh.clone())
        };
        if api_view.configurable && !api_exposes_lan(&api_view) {
            let msg = lan_api_confirmation_message(loc);
            let action = if api_view.enabled && api_view.address.trim().is_empty() {
                let label = match loc {
                    Locale::Ru => "Включить в сети (0.0.0.0)".to_owned(),
                    _ => "Enable on LAN (0.0.0.0)".to_owned(),
                };
                Some((label, Command::SetApiAccess(ApiAccess::Network)))
            } else if !api_view.enabled && api_view.access == ApiAccess::Network && api_view.address.trim().is_empty() {
                let label = match loc {
                    Locale::Ru => "Включить API".to_owned(),
                    _ => "Enable API".to_owned(),
                };
                Some((label, Command::SetApiEnabled(true)))
            } else {
                None
            };
            let toast_msg = msg.clone();
            self.publish(move |s| s.tv_pair.status = TvPairStatus::Error(msg));
            self.toast_err(toast_msg, action);
            return;
        }

        // Clear any stale bind error before waiting for the API server on LAN.
        self.publish(|s| s.api.error = None);

        let self_ip = detect_lan_ipv4(&explicit_addr, mesh_snapshot.this.addr.as_deref());
        let mut ring_hosts = collect_ring_hosts(&mesh_snapshot, self_ip, api_port, loc);
        if let Some(explicit) = validated_host {
            let entry = TvPairHost {
                host: explicit,
                label: device_label(&mesh_snapshot, loc),
                slot: slot_for_device(&mesh_snapshot).to_owned(),
            };
            ring_hosts.retain(|h| h.host != entry.host);
            ring_hosts.insert(0, entry);
        }
        let Some(primary) = ring_hosts.first().cloned() else {
            self.tv_pair_fail(m.tv_pair_err_no_lan.to_owned());
            return;
        };

        let Some((secret, new_token)) = ApiNewToken::make(&device_name, ApiPreset::Full, ApiActor::Guest) else {
            self.tv_pair_fail(m.tv_pair_err_token.to_owned());
            return;
        };
        let token_id = new_token.id.clone();
        let device_key = crate::api::guest_token_name_key(&device_name);
        let created_ms = nikgob_library::now_ms();
        let record = ApiTokenRecord {
            id: new_token.id,
            name: new_token.name,
            preset: new_token.preset,
            actor: new_token.actor,
            hash: new_token.hash,
            created_ms,
            last_used_ms: None,
            revoked_ms: None,
        };
        let pending_view = ApiTokenView {
            id: record.id.clone(),
            name: record.name.clone(),
            preset: record.preset,
            actor: record.actor,
            created_ms: record.created_ms,
            last_used_ms: None,
            revoked: false,
            hash: record.hash.clone(),
        };
        // Expose the pending token to local HTTP auth via `ViewState.api` while
        // keeping it out of `settings.toml` and Mesh presence until relay OK.
        self.add_pending_tv_token(pending_view);

        let host = primary.host.clone();
        let label = primary.label.clone();
        let slot = primary.slot.clone();
        log::info!(
            "tv_pair: approving code for {device_name} -> primary {host} (pool={}, remote={remote})",
            ring_hosts.len()
        );

        let payload = ApprovePayload {
            code,
            host,
            hosts: ring_hosts,
            token: secret,
            label,
            slot,
            remote,
        };
        let state_arc = Arc::clone(&self.state);
        let later = self.later_tx.clone();

        self.abort_tv_pair_task();
        self.tv_pair_task = Some(self.streaming.rt.spawn(async move {
            if let Err(bind_err) = wait_for_lan_api(&state_arc, API_BIND_WAIT).await {
                let _ = later.send(Later::new("tv pair api wait failed", move |w| {
                    w.remove_pending_tv_token(&token_id);
                    if w.tv_pair_gen != seq {
                        return;
                    }
                    w.tv_pair_task = None;
                    let msg = bind_err.unwrap_or_else(|| mesh_in(w.locale()).tv_pair_err_api_start.to_owned());
                    w.tv_pair_fail(msg);
                }));
                return;
            }

            let res = post_pair_approve(&client, &api_base, &payload).await;
            let _ = later.send(Later::new("tv pair approve done", move |w| {
                if w.tv_pair_gen == seq {
                    w.tv_pair_task = None;
                }
                match res {
                    Ok(()) if w.tv_pair_gen == seq => {
                        let observed_used = w
                            .state
                            .read()
                            .api
                            .tokens
                            .iter()
                            .find(|t| t.id == token_id)
                            .and_then(|t| t.last_used_ms);
                        let mut record = record;
                        record.last_used_ms = record.last_used_ms.max(observed_used);
                        let now = nikgob_library::now_ms();
                        w.api.pending_tv_tokens.retain(|t| t.id != token_id);
                        match w.api_save(move |a| commit_approved_tv_token(a, record, &device_key, now)) {
                            Ok(_) => {
                                let connected_msg = mesh_in(w.locale()).tv_pair_connected.to_owned();
                                w.publish(move |s| {
                                    s.tv_pair.status = TvPairStatus::Done { device: device_name };
                                    s.pending_tv_pair_code = None;
                                });
                                w.toast_ok(connected_msg, None);
                            }
                            Err(why) => {
                                w.remove_pending_tv_token(&token_id);
                                w.tv_pair_fail(why.to_owned());
                            }
                        }
                    }
                    Ok(()) => {
                        // Approval completed on the wire after cancellation: drop from
                        // pending memory and persist a revoked tombstone so neither this
                        // device nor Mesh peers can accept the minted credential.
                        w.remove_pending_tv_token(&token_id);
                        let now = nikgob_library::now_ms();
                        if w.settings_path.is_some() {
                            let _ = w.api_save(move |a| record_cancelled_tv_token_tombstone(a, record, now));
                        }
                    }
                    Err(e) => {
                        w.remove_pending_tv_token(&token_id);
                        if w.tv_pair_gen != seq {
                            return;
                        }
                        let msg = e.message_in(w.locale());
                        w.tv_pair_fail(msg);
                    }
                }
            }));
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_json, header_exists, method, path, query_param};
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
        assert_eq!(
            validate_target_host("http://[fd00::1]:47210").as_deref(),
            Some("http://[fd00::1]:47210")
        );
        assert_eq!(validate_target_host("http://127.0.0.1:47210"), None);
        assert_eq!(validate_target_host("http://localhost:47210"), None);
        assert_eq!(validate_target_host("http://0.0.0.0:47210"), None);
        assert_eq!(validate_target_host("http://[::1]:47210"), None);
        assert_eq!(validate_target_host("http://[0:0:0:0:0:0:0:1]:47210"), None);
        assert_eq!(validate_target_host("http://[::ffff:127.0.0.1]:47210"), None);
        assert_eq!(validate_target_host("http://[::]:47210"), None);
        assert_eq!(validate_target_host("http://[fe80::1]:47210"), None);
        assert_eq!(validate_target_host("http://[ff02::1]:47210"), None);
        assert_eq!(validate_target_host("http://[::ffff:100.64.0.1]:47210"), None);
        assert_eq!(validate_target_host("http://[::ffff:198.18.0.1]:47210"), None);
        assert_eq!(validate_target_host("http://user@192.168.0.10:47210"), None);
        assert_eq!(validate_target_host("ftp://192.168.0.10:21"), None);
        assert_eq!(validate_target_host("http://192.168.0.10:47210\nEvil"), None);
        assert_eq!(validate_target_host(""), None);

        assert!(is_allowed_relay_base("https://music-api.nikgob.com"));
        assert!(is_allowed_relay_base("http://127.0.0.1:4800"));
        assert!(is_allowed_relay_base("http://localhost:4800"));
        assert!(is_allowed_relay_base("http://[::1]:4800"));
        assert!(!is_allowed_relay_base("http://evil.example"));
    }

    #[test]
    fn api_exposes_lan_requires_explicit_network_or_non_loopback_address() {
        let mut api = ApiView::default();
        assert!(!api_exposes_lan(&api), "disabled api does not expose LAN");
        api.enabled = true;
        api.access = ApiAccess::Local;
        assert!(!api_exposes_lan(&api), "loopback-only api does not expose LAN");
        api.access = ApiAccess::Network;
        assert!(api_exposes_lan(&api), "enabled Network api exposes LAN");
        api.address = "127.0.0.1".into();
        assert!(!api_exposes_lan(&api), "explicit loopback address overrides Network");
        api.address = "[::ffff:127.0.0.1]".into();
        assert!(!api_exposes_lan(&api), "mapped IPv6 loopback does not expose LAN");
        api.address = "192.168.0.50".into();
        assert!(api_exposes_lan(&api));
    }

    #[test]
    fn tv_pair_pow_produces_valid_hashcash_v1_header() {
        let body = br#"{"code":"482917"}"#;
        let hdr = solve_tv_pair_pow(body, 12, 1_700_000_000);
        let parts: Vec<&str> = hdr.split(':').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], "v1");
        assert_eq!(parts[1], "1700000000");
        assert_eq!(parts[2], "12");
        let body_hash = hex_lower(&Sha256::digest(body));
        let digest = Sha256::digest(format!("nikgob-pow:v1:1700000000:12:{body_hash}:{}", parts[3]).as_bytes());
        assert!(count_leading_zero_bits(&digest) >= 12);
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
    fn pick_lan_ipv4_ignores_vpn_tunnels_virtual_switches_and_ics() {
        // Android phone with VPN tun0 (172.19.0.1), cellular rmnet0 (10.x), and Wi-Fi wlan0 (192.168.0.189).
        let android_ifaces = vec![
            IfaceV4 { name: "tun0".into(), ip: Ipv4Addr::new(172, 19, 0, 1), usable: false },
            IfaceV4 { name: "tun1".into(), ip: Ipv4Addr::new(10, 8, 0, 2), usable: true },
            IfaceV4 { name: "rmnet_data0".into(), ip: Ipv4Addr::new(10, 42, 0, 5), usable: true },
            IfaceV4 { name: "wlan0".into(), ip: Ipv4Addr::new(192, 168, 0, 189), usable: true },
        ];
        assert_eq!(
            pick_lan_ipv4("", None, &android_ifaces),
            Some(Ipv4Addr::new(192, 168, 0, 189))
        );

        // Windows PC with ICS (192.168.137.1), WSL (172.27.240.1), Tailscale (100.116.205.23), and Wi-Fi (192.168.0.106).
        let windows_ifaces = vec![
            IfaceV4 { name: "Подключение по локальной сети* 10".into(), ip: Ipv4Addr::new(192, 168, 137, 1), usable: true },
            IfaceV4 { name: "vEthernet (WSL (Hyper-V firewall))".into(), ip: Ipv4Addr::new(172, 27, 240, 1), usable: true },
            IfaceV4 { name: "Tailscale".into(), ip: Ipv4Addr::new(100, 116, 205, 23), usable: true },
            IfaceV4 { name: "Беспроводная сеть".into(), ip: Ipv4Addr::new(192, 168, 0, 106), usable: true },
        ];
        assert_eq!(
            pick_lan_ipv4("", None, &windows_ifaces),
            Some(Ipv4Addr::new(192, 168, 0, 106))
        );

        // Clash / sing-box fake-IP benchmark range 198.18.0.1 must never be treated as usable LAN.
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(198, 18, 0, 1)));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(100, 116, 205, 23)));
        assert!(!matches_probe_subnet(Ipv4Addr::new(172, 19, 0, 1), Ipv4Addr::new(192, 168, 1, 1)));
        assert!(matches_probe_subnet(Ipv4Addr::new(192, 168, 0, 189), Ipv4Addr::new(192, 168, 0, 1)));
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

    #[test]
    fn clear_tv_pair_aborts_in_flight_task_and_tombstone_revokes_stale_minted_token() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut worker = Worker::new(
            crate::RuntimeConfig {
                library: nikgob_library::Library::open_in_memory().unwrap(),
                streams: Vec::new(),
                library_dir: dir.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(crate::NullPlayback),
            std::sync::Arc::new(parking_lot::RwLock::new(nikgob_view::ViewState::default())),
            std::sync::Arc::new(|| {}),
            tx,
        );
        struct DropNotify(crossbeam_channel::Sender<()>);
        impl Drop for DropNotify {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran_bg = std::sync::Arc::clone(&ran);
        let (done_tx, done_rx) = crossbeam_channel::bounded(1);
        let notify = DropNotify(done_tx);
        let handle = worker.streaming.rt.spawn(async move {
            let _notify = notify;
            tokio::time::sleep(Duration::from_secs(60)).await;
            ran_bg.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        worker.tv_pair_task = Some(handle);
        worker.add_pending_tv_token(ApiTokenView {
            id: "pending_cancel".into(),
            name: "LG webOS TV".into(),
            preset: ApiPreset::Full,
            actor: ApiActor::Guest,
            created_ms: 1_000,
            last_used_ms: None,
            revoked: false,
            hash: nikgob_core::api_token::hash("nk_pending_cancel"),
        });

        worker.clear_tv_pair();
        assert!(worker.tv_pair_task.is_none());
        assert!(worker.state.read().api.pending_token_ids.is_empty());
        assert!(
            done_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "clear_tv_pair must abort the in-flight task promptly"
        );
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));

        // If a relay approval somehow arrived after cancellation, tombstoning
        // records it revoked rather than live.
        let mut api = ApiSettings::default();
        let minted = ApiTokenRecord {
            id: "stale_tv_tok".into(),
            name: "LG webOS TV".into(),
            preset: ApiPreset::Full,
            actor: ApiActor::Guest,
            hash: nikgob_core::api_token::hash("nk_stale_tv"),
            created_ms: 1_000,
            last_used_ms: None,
            revoked_ms: None,
        };
        assert!(record_cancelled_tv_token_tombstone(&mut api, minted.clone(), 2_000));
        assert_eq!(api.tokens.len(), 1);
        assert_eq!(api.tokens[0].revoked_ms, Some(2_000));
        assert!(
            !record_cancelled_tv_token_tombstone(&mut api, minted, 3_000),
            "already tombstoned token is idempotent"
        );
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
            hosts: Vec::new(),
            token: "nk_test_guest_secret".into(),
            label: "Desktop PC".into(),
            slot: "pc".into(),
            remote: false,
        };

        Mock::given(method("POST"))
            .and(path("/api/tv-pair/approve"))
            .and(header_exists("x-share-pow"))
            .and(body_json(&payload))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "ok": true })))
            .mount(&server)
            .await;

        post_pair_approve(&client, &server.uri(), &payload).await.unwrap();

        // 403 pow_bits challenge retries once at the requested difficulty.
        let retry_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/tv-pair/approve"))
            .and(header_exists("x-share-pow"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "error": "Higher PoW difficulty required",
                "pow_bits": 17
            })))
            .up_to_n_times(1)
            .mount(&retry_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/tv-pair/approve"))
            .and(header_exists("x-share-pow"))
            .and(body_json(&payload))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "ok": true })))
            .mount(&retry_server)
            .await;
        post_pair_approve(&client, &retry_server.uri(), &payload).await.unwrap();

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

    #[test]
    fn supersede_same_tv_tokens_revokes_only_older_same_name_guests() {
        let make = |id: &str, name: &str, actor: ApiActor| ApiTokenRecord {
            id: id.into(),
            name: name.into(),
            preset: ApiPreset::Full,
            actor,
            hash: "00".repeat(32),
            created_ms: 100,
            last_used_ms: None,
            revoked_ms: None,
        };
        let mut tokens = vec![
            make("old_tv", "LG webOS TV", ApiActor::Guest),
            make("new_tv", "LG webOS TV", ApiActor::Guest),
            make("other_tv", "Bedroom TV", ApiActor::Guest),
            make("owner", "LG webOS TV", ApiActor::Owner),
        ];
        assert!(supersede_same_tv_tokens(&mut tokens, "new_tv", "lg webos tv", 777));
        assert_eq!(tokens[0].revoked_ms, Some(777));
        assert_eq!(tokens[1].revoked_ms, None);
        assert_eq!(tokens[2].revoked_ms, None);
        assert_eq!(tokens[3].revoked_ms, None);
    }

    #[test]
    fn collect_ring_hosts_excludes_guests_and_pre_024_peers_while_keeping_self_and_024_owners() {
        use nikgob_view::MeshNodeView;

        let mut mesh = MeshView::default();
        mesh.this.id = "self-pc".into();
        mesh.this.name = "My PC".into();
        mesh.this.kind = MeshKind::Pc;
        mesh.this.scope = MeshScope::Owner;
        mesh.this.version = Some("0.2.3".into());

        let peer = |id: &str, name: &str, kind: MeshKind, scope: MeshScope, online: bool, addr: &str, version: Option<&str>| {
            MeshNodeView {
                id: id.into(),
                name: name.into(),
                kind,
                scope,
                online,
                addr: Some(addr.into()),
                version: version.map(str::to_owned),
                ..MeshNodeView::default()
            }
        };

        mesh.nodes = vec![
            peer("pi-024", "Home Pi", MeshKind::Pi, MeshScope::Owner, true, "192.168.0.10:47220", Some("0.2.4")),
            peer("srv-030", "NAS", MeshKind::Server, MeshScope::Owner, true, "192.168.0.11:47220", Some("v0.3.0-rc1")),
            peer("phone-unknown", "Phone", MeshKind::Phone, MeshScope::Owner, false, "192.168.0.12:47220", None),
            peer("guest-pi", "Guest Pi", MeshKind::Pi, MeshScope::Guest, true, "192.168.0.20:47220", Some("0.2.4")),
            peer("old-pi", "Old Pi", MeshKind::Pi, MeshScope::Owner, true, "192.168.0.21:47220", Some("0.2.3")),
            peer("old-pc", "Old PC", MeshKind::Pc, MeshScope::Owner, true, "192.168.0.22:47220", Some("v0.2.3-rc1")),
            peer("tv", "LG TV", MeshKind::Tv, MeshScope::Owner, true, "192.168.0.23:47220", Some("0.2.4")),
        ];

        let hosts = collect_ring_hosts(&mesh, Some(Ipv4Addr::new(192, 168, 0, 50)), 47210, Locale::En);
        let urls: Vec<&str> = hosts.iter().map(|h| h.host.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "http://192.168.0.10:47210",
                "http://192.168.0.11:47210",
                "http://192.168.0.50:47210",
                "http://192.168.0.12:47210",
            ]
        );

        mesh.nodes.retain(|n| n.scope == MeshScope::Guest || n.version.as_deref() == Some("0.2.3"));
        let self_only = collect_ring_hosts(&mesh, Some(Ipv4Addr::new(192, 168, 0, 50)), 47210, Locale::En);
        assert_eq!(self_only.len(), 1);
        assert_eq!(self_only[0].host, "http://192.168.0.50:47210");
        assert_eq!(self_only[0].label, "My PC");
        assert_eq!(self_only[0].slot, "pc");

        assert!(is_pre_guest_token_sync_version("0.2.3"));
        assert!(is_pre_guest_token_sync_version("v0.2.3-beta"));
        assert!(is_pre_guest_token_sync_version("0.1.9"));
        assert!(!is_pre_guest_token_sync_version("0.2.4"));
        assert!(!is_pre_guest_token_sync_version("0.2.4-dev"));
        assert!(!is_pre_guest_token_sync_version("v0.3.0"));
        assert!(!is_pre_guest_token_sync_version(""));
    }

    #[test]
    fn commit_approved_tv_token_clamps_timestamp_and_supersedes_same_device_atomically() {
        let make = |id: &str, name: &str, actor: ApiActor, created_ms: i64| ApiTokenRecord {
            id: id.into(),
            name: name.into(),
            preset: ApiPreset::Full,
            actor,
            hash: "11".repeat(32),
            created_ms,
            last_used_ms: None,
            revoked_ms: None,
        };
        let mut api = ApiSettings {
            tokens: vec![
                make("old_tv", "LG webOS TV", ApiActor::Guest, 500),
                make("other_tv", "Bedroom TV", ApiActor::Guest, 400),
                make("owner", "LG webOS TV", ApiActor::Owner, 600),
            ],
            ..ApiSettings::default()
        };
        // Even under clock skew (created_ms=200 < old_tv's 500), commit clamps above 500
        // and atomically supersedes only old_tv.
        let new_tv = make("new_tv", "LG webOS TV", ApiActor::Guest, 200);
        assert!(commit_approved_tv_token(&mut api, new_tv, "lg webos tv", 999));

        assert_eq!(api.tokens.iter().find(|t| t.id == "old_tv").unwrap().revoked_ms, Some(999));
        assert_eq!(api.tokens.iter().find(|t| t.id == "other_tv").unwrap().revoked_ms, None);
        assert_eq!(api.tokens.iter().find(|t| t.id == "owner").unwrap().revoked_ms, None);
        let committed = api.tokens.iter().find(|t| t.id == "new_tv").unwrap();
        assert_eq!(committed.revoked_ms, None);
        assert_eq!(committed.created_ms, 501);
    }

    #[test]
    fn sanitize_tv_device_name_strips_reserved_mcp_prefix() {
        assert_eq!(sanitize_tv_device_name(Some("LG OLED C3")), "LG OLED C3");
        assert_eq!(sanitize_tv_device_name(Some("MCP: Claude Desktop")), "Claude Desktop");
        assert_eq!(sanitize_tv_device_name(Some("mcp: Living Room TV")), "Living Room TV");
        assert_eq!(sanitize_tv_device_name(Some("  MCP:  mcp:  TV ")), "TV");
        assert_eq!(sanitize_tv_device_name(Some("MCP:   ")), "LG TV");
        assert_eq!(sanitize_tv_device_name(Some("MCP: \u{0} Bedroom")), "Bedroom");
        for raw in [
            Some("MCP: Claude Desktop"),
            Some("mcp: Living Room TV"),
            Some("  Mcp:  "),
            None,
        ] {
            assert!(!nikgob_view::is_mcp_token(&sanitize_tv_device_name(raw)));
        }
    }

    #[test]
    fn tv_supersession_and_commit_never_revoke_or_clamp_guest_mcp_tokens() {
        let make = |id: &str, name: &str, actor: ApiActor, created_ms: i64| ApiTokenRecord {
            id: id.into(),
            name: name.into(),
            preset: ApiPreset::Control,
            actor,
            hash: "22".repeat(32),
            created_ms,
            last_used_ms: None,
            revoked_ms: None,
        };
        let mut api = ApiSettings {
            tokens: vec![
                make("mcp_guest", "MCP: Claude Desktop", ApiActor::Guest, 9_000),
                make("old_tv", "Claude Desktop", ApiActor::Guest, 500),
            ],
            ..ApiSettings::default()
        };

        // Even if a caller passes an MCP-prefixed key directly, MCP guest tokens
        // are neither revoked nor used for timestamp clamping.
        assert!(!supersede_same_tv_tokens(&mut api.tokens, "new_tv", "mcp: claude desktop", 777));
        assert_eq!(api.tokens.iter().find(|t| t.id == "mcp_guest").unwrap().revoked_ms, None);

        let sanitized_name = sanitize_tv_device_name(Some("MCP: Claude Desktop"));
        assert_eq!(sanitized_name, "Claude Desktop");
        let new_tv = make("new_tv", &sanitized_name, ApiActor::Guest, 200);
        let key = crate::api::guest_token_name_key(&sanitized_name);
        assert!(commit_approved_tv_token(&mut api, new_tv, &key, 999));

        assert_eq!(api.tokens.iter().find(|t| t.id == "mcp_guest").unwrap().revoked_ms, None);
        assert_eq!(api.tokens.iter().find(|t| t.id == "old_tv").unwrap().revoked_ms, Some(999));
        let committed = api.tokens.iter().find(|t| t.id == "new_tv").unwrap();
        assert_eq!(committed.created_ms, 501, "clamped against old_tv (500), not mcp_guest (9000)");
    }
}
