//! Mesh pairing tickets (`nkm1...` invite and `nkj1...` join-me) — wire v1
//! codec, strict validation, and URL/paste extraction.
//!
//! Operates on raw `[u8; 32]` public keys so `nikgob-core` has zero `iroh`
//! dependency. `nikgob-mesh` wraps these types with `iroh::PublicKey::from_bytes`
//! curve validation.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Prefix for ring invite tickets (`nkm1<base32>`).
pub const INVITE_PREFIX: &str = "nkm1";
/// Prefix for unpaired join-me tickets (`nkj1<base32>`).
pub const JOIN_PREFIX: &str = "nkj1";
/// Current binary ticket wire version.
pub const VERSION: u8 = 1;
/// Maximum number of LAN socket addresses carried in a ticket.
pub const MAX_ADDRS: usize = 8;
/// Maximum UTF-8 byte length of a device name in a join-me ticket (one mDNS label).
pub const MAX_NAME_BYTES: usize = 63;
/// Default invite lifetime in milliseconds (15 minutes).
pub const LIFETIME_MS: i64 = 15 * 60 * 1000;
/// Base web URL for fragment-based pairing links (secret stays out of HTTP requests).
pub const PAIR_URL_BASE: &str = "https://music.nikgob.com/pair#";
/// Offline custom-scheme deep link prefix.
pub const PAIR_SCHEME: &str = "nikgob://pair?t=";

const BASE32_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
/// Hard upper bound on base32 body length accepted by [`decode_body`] to avoid
/// unbounded allocations on hostile input while still letting future versions
/// reach the version check.
const MAX_DECODE_CHARS: usize = 1024;

/// Binary v1 invite ticket (`nkm1...`) with a raw 32-byte holder public key.
#[derive(Clone, PartialEq, Eq)]
pub struct RawInviteTicket {
    pub holder: [u8; 32],
    pub invite: [u8; 8],
    pub secret: [u8; 16],
    pub expires_ms: i64,
    pub addrs: Vec<SocketAddr>,
}

impl fmt::Debug for RawInviteTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawInviteTicket")
            .field("holder", &self.holder)
            .field("invite", &self.invite)
            .field("secret", &"<redacted>")
            .field("expires_ms", &self.expires_ms)
            .field("addrs", &self.addrs)
            .finish()
    }
}

/// Binary v1 join-me ticket (`nkj1...`) carrying an unpaired device's node key,
/// 6-digit ASCII pairing code, expiry, LAN addresses, and optional device name.
#[derive(Clone, PartialEq, Eq)]
pub struct RawJoinTicket {
    pub node_id: [u8; 32],
    pub code: [u8; 6],
    pub expires_ms: i64,
    pub addrs: Vec<SocketAddr>,
    pub name: Option<String>,
}

impl fmt::Debug for RawJoinTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawJoinTicket")
            .field("node_id", &self.node_id)
            .field("code", &"<redacted>")
            .field("expires_ms", &self.expires_ms)
            .field("addrs", &self.addrs)
            .field("name", &self.name)
            .finish()
    }
}

/// Reason a raw Mesh ticket failed wire decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawTicketError {
    /// Input is not a valid ticket of this player.
    NotATicket,
    /// Input carries a wire version newer than [`VERSION`].
    Version,
}

impl fmt::Display for RawTicketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotATicket => "not a mesh ticket",
            Self::Version => "a mesh ticket of a newer version",
        })
    }
}

impl std::error::Error for RawTicketError {}

/// Either decoded v1 ticket payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodedTicket {
    Invite(RawInviteTicket),
    JoinMe(RawJoinTicket),
}

impl DecodedTicket {
    pub fn expires_ms(&self) -> i64 {
        match self {
            Self::Invite(t) => t.expires_ms,
            Self::JoinMe(t) => t.expires_ms,
        }
    }

    pub fn host_hint(&self) -> Option<String> {
        match self {
            Self::Invite(t) => t.host_hint(),
            Self::JoinMe(t) => t.host_hint(),
        }
    }

    pub fn device_name(&self) -> Option<&str> {
        match self {
            Self::Invite(_) => None,
            Self::JoinMe(t) => t.name.as_deref(),
        }
    }

    pub fn is_join(&self) -> bool {
        matches!(self, Self::JoinMe(_))
    }

    pub fn encode(&self) -> String {
        match self {
            Self::Invite(t) => t.encode(),
            Self::JoinMe(t) => t.encode(),
        }
    }
}

/// Canonical lowercase extracted ticket, classified by direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtractedTicket {
    Invite(String),
    JoinMe(String),
}

impl ExtractedTicket {
    pub fn into_ticket(self) -> String {
        match self {
            Self::Invite(t) | Self::JoinMe(t) => t,
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Invite(t) | Self::JoinMe(t) => t.as_str(),
        }
    }
}

/// Sanitizes a Mesh device name: trims whitespace, drops all Unicode control
/// characters (ASCII controls and Unicode C1 `U+0080..=U+009F`), and truncates
/// on a UTF-8 scalar boundary to at most [`MAX_NAME_BYTES`].
pub fn clean_device_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > MAX_NAME_BYTES {
            break;
        }
        out.push(c);
    }
    out
}

impl RawInviteTicket {
    /// Encodes this invite ticket as a canonical lowercase `nkm1...` string.
    /// Addresses with port `0` are skipped and at most [`MAX_ADDRS`] are written.
    pub fn encode(&self) -> String {
        let mut b = Vec::with_capacity(66 + self.addrs.len().min(MAX_ADDRS) * 19);
        b.push(VERSION);
        b.extend_from_slice(&self.holder);
        b.extend_from_slice(&self.invite);
        b.extend_from_slice(&self.secret);
        b.extend_from_slice(&self.expires_ms.to_be_bytes());
        write_addrs(&mut b, &self.addrs);
        format!("{INVITE_PREFIX}{}", encode_base32_nopad(&b))
    }

    /// Decodes an `nkm1...` invite ticket. Surrounding/embedded whitespace and
    /// ASCII case are ignored; all v1 structural invariants are strictly checked.
    pub fn decode(text: &str) -> Result<Self, RawTicketError> {
        let bytes = decode_body(text, INVITE_PREFIX)?;
        let mut r = Reader { b: &bytes, at: 0 };
        let holder = r.header()?;
        let invite = r.array::<8>()?;
        let secret = r.array::<16>()?;
        let expires_ms = i64::from_be_bytes(r.array::<8>()?);
        let addrs = r.addrs()?;
        if r.at != bytes.len() {
            return Err(RawTicketError::NotATicket);
        }
        Ok(Self { holder, invite, secret, expires_ms, addrs })
    }

    pub fn expired(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_ms
    }

    /// First IPv4 host string if present, otherwise the first IPv6 host string.
    pub fn host_hint(&self) -> Option<String> {
        host_hint_of(&self.addrs)
    }
}

impl RawJoinTicket {
    /// Returns the 6-digit pairing code as `&str` when all 6 bytes are ASCII digits.
    pub fn code_str(&self) -> Option<&str> {
        if !self.code.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(&self.code).ok()
    }

    /// Encodes this join-me ticket as a canonical lowercase `nkj1...` string.
    /// Returns an empty string if `code` does not consist of 6 ASCII digits.
    pub fn encode(&self) -> String {
        if !self.code.iter().all(u8::is_ascii_digit) {
            return String::new();
        }
        let name = clean_device_name(self.name.as_deref().unwrap_or_default());
        let mut b = Vec::with_capacity(49 + self.addrs.len().min(MAX_ADDRS) * 19 + name.len());
        b.push(VERSION);
        b.extend_from_slice(&self.node_id);
        b.extend_from_slice(&self.code);
        b.extend_from_slice(&self.expires_ms.to_be_bytes());
        write_addrs(&mut b, &self.addrs);
        b.push(name.len() as u8);
        b.extend_from_slice(name.as_bytes());
        format!("{JOIN_PREFIX}{}", encode_base32_nopad(&b))
    }

    /// Decodes an `nkj1...` join-me ticket. Surrounding/embedded whitespace and
    /// ASCII case are ignored; all v1 structural invariants are strictly checked.
    pub fn decode(text: &str) -> Result<Self, RawTicketError> {
        let bytes = decode_body(text, JOIN_PREFIX)?;
        let mut r = Reader { b: &bytes, at: 0 };
        let node_id = r.header()?;
        let code = r.array::<6>()?;
        if !code.iter().all(u8::is_ascii_digit) {
            return Err(RawTicketError::NotATicket);
        }
        let expires_ms = i64::from_be_bytes(r.array::<8>()?);
        let addrs = r.addrs()?;
        let len = usize::from(r.u8()?);
        if len > MAX_NAME_BYTES || r.at + len != bytes.len() {
            return Err(RawTicketError::NotATicket);
        }
        let name = std::str::from_utf8(&bytes[r.at..]).map_err(|_| RawTicketError::NotATicket)?;
        if name.chars().any(char::is_control) {
            return Err(RawTicketError::NotATicket);
        }
        let name = (!name.is_empty()).then(|| name.to_owned());
        Ok(Self { node_id, code, expires_ms, addrs, name })
    }

    pub fn expired(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_ms
    }

    /// First IPv4 host string if present, otherwise the first IPv6 host string.
    pub fn host_hint(&self) -> Option<String> {
        host_hint_of(&self.addrs)
    }
}

/// Decodes either an `nkm1...` invite or `nkj1...` join-me v1 ticket.
pub fn decode_any(text: &str) -> Result<DecodedTicket, RawTicketError> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if strip_prefix_ci(&compact, INVITE_PREFIX).is_some() {
        RawInviteTicket::decode(&compact).map(DecodedTicket::Invite)
    } else if strip_prefix_ci(&compact, JOIN_PREFIX).is_some() {
        RawJoinTicket::decode(&compact).map(DecodedTicket::JoinMe)
    } else {
        Err(RawTicketError::NotATicket)
    }
}

/// True when `ticket` starts with `nkj1` (case-insensitive, surrounding whitespace ignored).
pub fn is_join_ticket(ticket: &str) -> bool {
    strip_prefix_ci(ticket.trim(), JOIN_PREFIX).is_some()
}

/// Decentralized pairing URL carrying `ticket` in the URL fragment so the
/// secret never leaves the device over HTTP.
pub fn pair_url(ticket: &str) -> String {
    format!("{PAIR_URL_BASE}{}", ticket.trim().to_ascii_lowercase())
}

/// Offline app deep link for pairing without opening a browser page.
pub fn pair_deep_link(ticket: &str) -> String {
    format!("{PAIR_SCHEME}{}", ticket.trim().to_ascii_lowercase())
}

/// One-line headless daemon pairing command.
pub fn linux_command(ticket: &str) -> String {
    format!("nikgobd pair {}", ticket.trim().to_ascii_lowercase())
}

/// Extracts a ticket from raw text, `nikgobd pair`, `nikgob://pair...`,
/// `nikgob://open?url=...` (up to depth 2), or `https://music.nikgob.com/pair...`,
/// validating each candidate with `validate`.
///
/// Downstream crates such as `nikgob-mesh` can pass a stricter validator that
/// performs Ed25519 curve checks (`iroh::PublicKey::from_bytes`) on top of the
/// v1 wire parser.
pub fn extract_with(input: &str, validate: impl Fn(&str) -> Option<String>) -> Option<String> {
    extract_depth(input, 0, &validate)
}

/// Extracts and v1-validates a canonical lowercase `nkm1...` invite ticket.
pub fn extract_invite(input: &str) -> Option<String> {
    extract_with(input, canonical_invite)
}

/// Extracts and v1-validates a canonical lowercase `nkj1...` join-me ticket.
pub fn extract_join(input: &str) -> Option<String> {
    extract_with(input, canonical_join)
}

/// Extracts and v1-validates either pairing direction (`Invite` or `JoinMe`).
pub fn extract_any(input: &str) -> Option<ExtractedTicket> {
    extract_invite(input)
        .map(ExtractedTicket::Invite)
        .or_else(|| extract_join(input).map(ExtractedTicket::JoinMe))
}

/// Extracts and v1-validates a canonical lowercase `nkm1...` or `nkj1...` ticket.
pub fn extract_ticket(input: &str) -> Option<String> {
    extract_any(input).map(ExtractedTicket::into_ticket)
}

/// Returns `true` when `input` looks like a Mesh ticket, `nikgobd pair` command,
/// or a valid `nikgob://pair` / `music.nikgob.com/pair` URL so search bars route
/// it to `Command::OpenUrl` rather than leaking it to external search services.
pub fn looks_like_mesh_ticket_or_pair_url(input: &str) -> bool {
    let clean = unquote(input);
    if clean.is_empty() {
        return false;
    }
    if extract_ticket(clean).is_some() {
        return true;
    }
    if let Some((scheme, rest)) = clean.split_once("://") {
        return looks_like_pair_url(scheme, rest);
    }
    if clean.starts_with("//") {
        return false;
    }
    // Catch slightly truncated or damaged raw tickets so partial secrets are never
    // sent to streaming search APIs.
    let compact: String = clean.chars().filter(|c| !c.is_whitespace()).collect();
    if let Some(body) = strip_prefix_ci(&compact, INVITE_PREFIX)
        .or_else(|| strip_prefix_ci(&compact, JOIN_PREFIX))
    {
        return (20..=MAX_DECODE_CHARS).contains(&body.len())
            && body.bytes().all(is_base32_byte);
    }
    false
}

// ------------------------------------------------------------------ internals

fn is_base32_byte(b: u8) -> bool {
    b.is_ascii_alphabetic() || (b'2'..=b'7').contains(&b)
}

fn encode_base32_nopad(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 8).div_ceil(5));
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &b in bytes {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((acc >> bits) & 0x1f) as usize;
            out.push(BASE32_ALPHABET[idx] as char);
            acc &= (1u32 << bits) - 1;
        }
    }
    if bits > 0 {
        let idx = ((acc << (5 - bits)) & 0x1f) as usize;
        out.push(BASE32_ALPHABET[idx] as char);
    }
    out
}

/// Strictly decodes unpadded RFC 4648 base32 (`a-z`, `2-7`, case-insensitive),
/// rejecting invalid trailing lengths and non-zero unused trailing bits.
fn decode_base32_nopad(s: &str) -> Option<Vec<u8>> {
    if s.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity((s.len() * 5) / 8);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for b in s.bytes() {
        let v: u32 = match b {
            b'a'..=b'z' => u32::from(b - b'a'),
            b'A'..=b'Z' => u32::from(b - b'A'),
            b'2'..=b'7' => u32::from(b - b'2' + 26),
            _ => return None,
        };
        acc = (acc << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
            acc &= (1u32 << bits) - 1;
        }
    }
    if bits >= 5 || (bits > 0 && acc != 0) {
        return None;
    }
    Some(out)
}

fn decode_body(text: &str, prefix: &str) -> Result<Vec<u8>, RawTicketError> {
    let mut chars = text.chars().filter(|c| !c.is_whitespace());
    let head: String = chars.by_ref().take(prefix.len()).collect();
    if head.len() != prefix.len() || !head.eq_ignore_ascii_case(prefix) {
        return Err(RawTicketError::NotATicket);
    }
    let body: String = chars.take(MAX_DECODE_CHARS + 1).collect();
    if body.is_empty() || body.len() > MAX_DECODE_CHARS {
        return Err(RawTicketError::NotATicket);
    }
    decode_base32_nopad(&body).ok_or(RawTicketError::NotATicket)
}

fn write_addrs(b: &mut Vec<u8>, addrs: &[SocketAddr]) {
    let valid: Vec<&SocketAddr> = addrs.iter().filter(|a| a.port() != 0).take(MAX_ADDRS).collect();
    b.push(valid.len() as u8);
    for a in valid {
        match a.ip() {
            IpAddr::V4(ip) => {
                b.push(4);
                b.extend_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                b.push(6);
                b.extend_from_slice(&ip.octets());
            }
        }
        b.extend_from_slice(&a.port().to_be_bytes());
    }
}

fn host_hint_of(addrs: &[SocketAddr]) -> Option<String> {
    addrs
        .iter()
        .find_map(|a| match a.ip() {
            IpAddr::V4(ip) => Some(ip.to_string()),
            IpAddr::V6(_) => None,
        })
        .or_else(|| addrs.first().map(|a| a.ip().to_string()))
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn header(&mut self) -> Result<[u8; 32], RawTicketError> {
        match self.u8()? {
            VERSION => {}
            v if v > VERSION => return Err(RawTicketError::Version),
            _ => return Err(RawTicketError::NotATicket),
        }
        let key = self.array::<32>()?;
        if key == [0; 32] {
            return Err(RawTicketError::NotATicket);
        }
        Ok(key)
    }

    fn addrs(&mut self) -> Result<Vec<SocketAddr>, RawTicketError> {
        let n = usize::from(self.u8()?);
        if n > MAX_ADDRS {
            return Err(RawTicketError::NotATicket);
        }
        let mut addrs = Vec::with_capacity(n);
        for _ in 0..n {
            let ip = match self.u8()? {
                4 => IpAddr::V4(Ipv4Addr::from(self.array::<4>()?)),
                6 => IpAddr::V6(Ipv6Addr::from(self.array::<16>()?)),
                _ => return Err(RawTicketError::NotATicket),
            };
            let port = u16::from_be_bytes(self.array::<2>()?);
            if port == 0 {
                return Err(RawTicketError::NotATicket);
            }
            addrs.push(SocketAddr::new(ip, port));
        }
        Ok(addrs)
    }

    fn u8(&mut self) -> Result<u8, RawTicketError> {
        let v = *self.b.get(self.at).ok_or(RawTicketError::NotATicket)?;
        self.at += 1;
        Ok(v)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], RawTicketError> {
        let s = self.b.get(self.at..self.at + N).ok_or(RawTicketError::NotATicket)?;
        self.at += N;
        let mut a = [0u8; N];
        a.copy_from_slice(s);
        Ok(a)
    }
}

fn canonical_compact(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn canonical_invite(raw: &str) -> Option<String> {
    RawInviteTicket::decode(raw).ok()?;
    Some(canonical_compact(raw))
}

fn canonical_join(raw: &str) -> Option<String> {
    RawJoinTicket::decode(raw).ok()?;
    Some(canonical_compact(raw))
}

fn unquote(input: &str) -> &str {
    input.trim_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Strictly decodes `%XX` sequences into valid UTF-8, rejecting truncated or
/// malformed escapes and invalid UTF-8 byte sequences.
fn percent_decode_strict(value: &str, plus_as_space: bool) -> Option<String> {
    let mut bytes = value.bytes();
    let mut out = Vec::with_capacity(value.len());
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => {
                let hi = hex_val(bytes.next()?)?;
                let lo = hex_val(bytes.next()?)?;
                (hi << 4) | lo
            }
            b'+' if plus_as_space => b' ',
            _ => b,
        });
    }
    String::from_utf8(out).ok()
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k.eq_ignore_ascii_case(key) && !v.is_empty()).then_some(v)
    })
}

fn validate_url_candidate(raw: &str, validate: &impl Fn(&str) -> Option<String>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    validate(trimmed)
}

fn extract_from_uri_parts(
    tail_segs: &[&str],
    query: &str,
    fragment: &str,
    validate: &impl Fn(&str) -> Option<String>,
) -> Option<String> {
    if tail_segs.len() > 1 {
        return None;
    }
    if !fragment.is_empty() {
        let frag = percent_decode_strict(fragment, false)?;
        let frag = frag.trim();
        let cand = strip_prefix_ci(frag, "t=")
            .or_else(|| strip_prefix_ci(frag, "ticket="))
            .unwrap_or(frag);
        if let Some(t) = validate_url_candidate(cand, validate) {
            return Some(t);
        }
    }
    if let Some(v) = query_param(query, "t").or_else(|| query_param(query, "ticket")) {
        let decoded = percent_decode_strict(v, false)?;
        if let Some(t) = validate_url_candidate(&decoded, validate) {
            return Some(t);
        }
    }
    if let Some(seg) = tail_segs.first() {
        let decoded = percent_decode_strict(seg, false)?;
        if let Some(t) = validate_url_candidate(&decoded, validate) {
            return Some(t);
        }
    }
    None
}

fn split_http_authority_and_path(rest: &str) -> Option<(&str, &str)> {
    let (authority, path_and_q) = match rest.find(['/', '?', '#']) {
        Some(i) if rest.as_bytes()[i] == b'/' => (&rest[..i], &rest[i + 1..]),
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority.chars().any(char::is_whitespace)
    {
        return None;
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(p) = port
        && !p.parse::<u16>().is_ok_and(|n| n > 0)
    {
        return None;
    }
    Some((host, path_and_q))
}

fn is_allowed_pair_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("music.nikgob.com")
        || host.eq_ignore_ascii_case("music-api.nikgob.com")
}

fn extract_from_url(
    scheme: &str,
    rest: &str,
    depth: u8,
    validate: &impl Fn(&str) -> Option<String>,
) -> Option<String> {
    if rest.chars().any(char::is_whitespace) {
        return None;
    }
    if scheme.eq_ignore_ascii_case("nikgob") {
        let (before_hash, fragment) = rest.split_once('#').unwrap_or((rest, ""));
        let (path_part, query_part) = before_hash.split_once('?').unwrap_or((before_hash, ""));
        let segs: Vec<&str> = path_part
            .trim_end_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        let is_open_route = (path_part.is_empty() && segs.is_empty())
            || (!path_part.starts_with('/')
                && segs.len() == 1
                && segs[0].eq_ignore_ascii_case("open"));
        if is_open_route
            && let Some(inner) = query_param(query_part, "url")
        {
            if depth >= 2 {
                return None;
            }
            let decoded = percent_decode_strict(inner, true)?;
            return extract_depth(&decoded, depth + 1, validate);
        }
        if !path_part.starts_with('/')
            && segs.first().is_some_and(|s| s.eq_ignore_ascii_case("pair"))
        {
            return extract_from_uri_parts(&segs[1..], query_part, fragment, validate);
        }
        return None;
    }
    if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
        let (host, path_and_q) = split_http_authority_and_path(rest)?;
        if !is_allowed_pair_host(host) {
            return None;
        }
        let (before_hash, fragment) = path_and_q.split_once('#').unwrap_or((path_and_q, ""));
        let (path_part, query_part) = before_hash.split_once('?').unwrap_or((before_hash, ""));
        let segs: Vec<&str> = path_part
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        if segs.first().is_some_and(|s| s.eq_ignore_ascii_case("pair")) {
            return extract_from_uri_parts(&segs[1..], query_part, fragment, validate);
        }
        return None;
    }
    None
}

fn looks_like_pair_url(scheme: &str, rest: &str) -> bool {
    if rest.chars().any(char::is_whitespace) {
        return false;
    }
    if scheme.eq_ignore_ascii_case("nikgob") {
        let (before_hash, _) = rest.split_once('#').unwrap_or((rest, ""));
        let (path_part, _) = before_hash.split_once('?').unwrap_or((before_hash, ""));
        if path_part.starts_with('/') {
            return false;
        }
        let segs: Vec<&str> = path_part
            .trim_end_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        return segs.len() <= 2 && segs.first().is_some_and(|s| s.eq_ignore_ascii_case("pair"));
    }
    if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
        let Some((host, path_and_q)) = split_http_authority_and_path(rest) else {
            return false;
        };
        if !is_allowed_pair_host(host) {
            return false;
        }
        let (before_hash, _) = path_and_q.split_once('#').unwrap_or((path_and_q, ""));
        let (path_part, _) = before_hash.split_once('?').unwrap_or((before_hash, ""));
        let segs: Vec<&str> = path_part
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        return segs.len() <= 2 && segs.first().is_some_and(|s| s.eq_ignore_ascii_case("pair"));
    }
    false
}

fn extract_from_cli(clean: &str, validate: &impl Fn(&str) -> Option<String>) -> Option<String> {
    let command = clean.rsplit(['/', '\\']).next()?;
    let after_bin = strip_prefix_ci(command, "nikgobd")?;
    let after_exe = strip_prefix_ci(after_bin, ".exe").unwrap_or(after_bin);
    let after_quote = after_exe.trim_start_matches(['"', '\'']);
    let after_ws = after_quote.strip_prefix(char::is_whitespace)?;
    let after_pair = strip_prefix_ci(after_ws.trim_start(), "pair")?;
    let after_pair_ws = after_pair.strip_prefix(char::is_whitespace)?;
    validate(unquote(after_pair_ws))
}

fn extract_depth(
    input: &str,
    depth: u8,
    validate: &impl Fn(&str) -> Option<String>,
) -> Option<String> {
    if depth > 2 {
        return None;
    }
    let clean = unquote(input);
    if clean.is_empty() {
        return None;
    }
    // 1. URL forms: never fall back to loose token scanning on a rejected URL.
    if let Some((scheme, rest)) = clean.split_once("://") {
        return extract_from_url(scheme, rest, depth, validate);
    }
    if clean.starts_with("//") {
        return None;
    }
    // 2. Raw ticket (allows whitespace / line breaks / uppercase).
    if let Some(t) = validate(clean) {
        return Some(t);
    }
    // 3. `nikgobd pair <ticket>` (including path-prefixed / quoted Windows & Unix paths).
    if let Some(t) = extract_from_cli(clean, validate) {
        return Some(t);
    }
    // 4. Fallback token scan for pasted text snippets containing a standalone ticket.
    for tok in clean.split_whitespace() {
        let trimmed = tok.trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>' | ',' | ';' | ')' | '('));
        if let Some(t) = validate(trimmed) {
            return Some(t);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_invite() -> RawInviteTicket {
        RawInviteTicket {
            holder: [7; 32],
            invite: [1, 2, 3, 4, 5, 6, 7, 8],
            secret: [9; 16],
            expires_ms: 1_763_300_000_000,
            addrs: vec![
                "192.168.0.10:47220".parse().unwrap(),
                "[fe80::1]:47220".parse().unwrap(),
            ],
        }
    }

    fn sample_join() -> RawJoinTicket {
        RawJoinTicket {
            node_id: [7; 32],
            code: *b"012345",
            expires_ms: 1_763_300_000_000,
            addrs: vec![
                "192.168.0.10:47220".parse().unwrap(),
                "[fe80::1]:47220".parse().unwrap(),
            ],
            name: Some("Кухня".into()),
        }
    }

    fn hex_32(bytes: &[u8; 32]) -> String {
        use std::fmt::Write as _;
        let mut s = String::with_capacity(64);
        for b in bytes {
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    #[test]
    fn join_me_matches_v1_interoperability_vector() {
        let wire = "nkj1ahlvvgabqkyqvn6vjp7nhslea45a5yls6pnkmizfv4bbu2hxa5irumbrgiztiniaaab3wlgd3aaacbgavaasvodublijvumd2gc5bporr4";
        let jt = RawJoinTicket::decode(wire).unwrap();
        assert_eq!(
            hex_32(&jt.node_id),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );
        assert_eq!(jt.code_str(), Some("012345"));
        assert_eq!(jt.expires_ms, 4_102_444_800_000);
        assert_eq!(jt.addrs, ["192.168.1.42:47220".parse::<SocketAddr>().unwrap()]);
        assert_eq!(jt.name.as_deref(), Some("Кухня"));
        assert_eq!(jt.host_hint().as_deref(), Some("192.168.1.42"));
        assert_eq!(jt.encode(), wire);
    }

    #[test]
    fn invite_and_join_round_trip_and_redact_debug() {
        let inv = sample_invite();
        let inv_s = inv.encode();
        assert!(inv_s.starts_with(INVITE_PREFIX));
        assert_eq!(inv_s, inv_s.to_ascii_lowercase());
        assert_eq!(RawInviteTicket::decode(&inv_s), Ok(inv.clone()));
        let inv_wrapped = format!("  {}\r\n{}\t ", &inv_s[..20].to_ascii_uppercase(), &inv_s[20..]);
        assert_eq!(RawInviteTicket::decode(&inv_wrapped), Ok(inv.clone()));
        assert!(!inv.expired(inv.expires_ms - 1));
        assert!(inv.expired(inv.expires_ms));
        assert_eq!(inv.host_hint().as_deref(), Some("192.168.0.10"));
        let inv_dbg = format!("{inv:?}");
        assert!(inv_dbg.contains("<redacted>") && !inv_dbg.contains("[9, 9, 9"));

        let jt = sample_join();
        let jt_s = jt.encode();
        assert!(jt_s.starts_with(JOIN_PREFIX));
        assert_eq!(jt_s, jt_s.to_ascii_lowercase());
        assert_eq!(RawJoinTicket::decode(&jt_s), Ok(jt.clone()));
        let jt_wrapped = format!(" {}\n{} ", &jt_s[..17].to_ascii_uppercase(), &jt_s[17..]);
        assert_eq!(RawJoinTicket::decode(&jt_wrapped), Ok(jt.clone()));
        let jt_dbg = format!("{jt:?}");
        assert!(jt_dbg.contains("<redacted>") && !jt_dbg.contains("012345") && !jt_dbg.contains("48, 49"));

        assert_eq!(decode_any(&inv_s), Ok(DecodedTicket::Invite(inv)));
        assert_eq!(decode_any(&jt_s), Ok(DecodedTicket::JoinMe(jt)));
    }

    #[test]
    fn rejects_zero_keys_zero_ports_trailing_bits_controls_and_extra_bytes() {
        // Zero 32B key rejected on both nkm1 and nkj1.
        let mut inv_bytes = decode_body(&sample_invite().encode(), INVITE_PREFIX).unwrap();
        inv_bytes[1..33].fill(0);
        let zero_inv = format!("{INVITE_PREFIX}{}", encode_base32_nopad(&inv_bytes));
        assert_eq!(RawInviteTicket::decode(&zero_inv), Err(RawTicketError::NotATicket));

        let mut jt_bytes = decode_body(&sample_join().encode(), JOIN_PREFIX).unwrap();
        jt_bytes[1..33].fill(0);
        let zero_jt = format!("{JOIN_PREFIX}{}", encode_base32_nopad(&jt_bytes));
        assert_eq!(RawJoinTicket::decode(&zero_jt), Err(RawTicketError::NotATicket));

        // Port == 0 rejected on both nkm1 and nkj1.
        let mut inv_zero_port = decode_body(&sample_invite().encode(), INVITE_PREFIX).unwrap();
        // header (66) + family4 (1) + ipv4 (4) = 71..73
        inv_zero_port[71] = 0;
        inv_zero_port[72] = 0;
        let bad_port_inv = format!("{INVITE_PREFIX}{}", encode_base32_nopad(&inv_zero_port));
        assert_eq!(RawInviteTicket::decode(&bad_port_inv), Err(RawTicketError::NotATicket));

        let mut jt_zero_port = decode_body(&sample_join().encode(), JOIN_PREFIX).unwrap();
        // header (48) + family4 (1) + ipv4 (4) = 53..55
        jt_zero_port[53] = 0;
        jt_zero_port[54] = 0;
        let bad_port_jt = format!("{JOIN_PREFIX}{}", encode_base32_nopad(&jt_zero_port));
        assert_eq!(RawJoinTicket::decode(&bad_port_jt), Err(RawTicketError::NotATicket));

        // Encoding skips port 0 addrs cleanly.
        let mut with_zero_port = sample_invite();
        with_zero_port.addrs.insert(0, "192.168.0.99:0".parse().unwrap());
        let re_decoded = RawInviteTicket::decode(&with_zero_port.encode()).unwrap();
        assert_eq!(re_decoded.addrs, sample_invite().addrs);

        // Non-zero trailing base32 padding bits rejected.
        // 1 byte (0x00) encodes to "aa"; "ab" has non-zero unused low bits.
        assert_eq!(decode_base32_nopad("aa"), Some(vec![0]));
        assert_eq!(decode_base32_nopad("ab"), None);
        assert_eq!(decode_base32_nopad("a"), None);
        assert_eq!(decode_base32_nopad("aaa"), None);
        assert_eq!(decode_base32_nopad("aaaaaa"), None);

        // Newer version -> RawTicketError::Version; version 0 -> NotATicket.
        let mut ver_bytes = decode_body(&sample_invite().encode(), INVITE_PREFIX).unwrap();
        ver_bytes[0] = 2;
        assert_eq!(
            RawInviteTicket::decode(&format!("{INVITE_PREFIX}{}", encode_base32_nopad(&ver_bytes))),
            Err(RawTicketError::Version)
        );
        ver_bytes[0] = 0;
        assert_eq!(
            RawInviteTicket::decode(&format!("{INVITE_PREFIX}{}", encode_base32_nopad(&ver_bytes))),
            Err(RawTicketError::NotATicket)
        );

        // Trailing extra byte rejected.
        let mut extra = decode_body(&sample_invite().encode(), INVITE_PREFIX).unwrap();
        extra.push(0);
        assert_eq!(
            RawInviteTicket::decode(&format!("{INVITE_PREFIX}{}", encode_base32_nopad(&extra))),
            Err(RawTicketError::NotATicket)
        );

        // > 8 addresses rejected.
        let mut too_many = decode_body(&RawInviteTicket { addrs: vec![], ..sample_invite() }.encode(), INVITE_PREFIX).unwrap();
        too_many[65] = 9;
        assert_eq!(
            RawInviteTicket::decode(&format!("{INVITE_PREFIX}{}", encode_base32_nopad(&too_many))),
            Err(RawTicketError::NotATicket)
        );

        // C0, DEL, and Unicode C1 (U+0080..=U+009F) control chars rejected in join-me names.
        let base_jt = RawJoinTicket { addrs: vec![], name: None, ..sample_join() };
        let base_bytes = decode_body(&base_jt.encode(), JOIN_PREFIX).unwrap();
        for bad_name in ["a\nb", "a\x7fb", "a\u{0085}b", "a\u{009f}b"] {
            let mut b = base_bytes[..base_bytes.len() - 1].to_vec();
            b.push(bad_name.len() as u8);
            b.extend_from_slice(bad_name.as_bytes());
            let encoded = format!("{JOIN_PREFIX}{}", encode_base32_nopad(&b));
            assert_eq!(RawJoinTicket::decode(&encoded), Err(RawTicketError::NotATicket), "{bad_name:?}");
        }

        // > 63 byte name rejected.
        let mut long_name = base_bytes[..base_bytes.len() - 1].to_vec();
        long_name.push(64);
        long_name.extend_from_slice(&[b'x'; 64]);
        assert_eq!(
            RawJoinTicket::decode(&format!("{JOIN_PREFIX}{}", encode_base32_nopad(&long_name))),
            Err(RawTicketError::NotATicket)
        );
    }

    #[test]
    fn extract_handles_all_valid_forms_and_rejects_spoofing() {
        let inv = sample_invite().encode();
        let jt = sample_join().encode();
        let inv_upper = inv.to_ascii_uppercase();
        let jt_upper = jt.to_ascii_uppercase();

        assert!(is_join_ticket(&jt));
        assert!(is_join_ticket(&format!("  {jt_upper}\n")));
        assert!(!is_join_ticket(&inv));
        assert_eq!(pair_url(&inv_upper), format!("{PAIR_URL_BASE}{inv}"));
        assert_eq!(pair_deep_link(&jt_upper), format!("{PAIR_SCHEME}{jt}"));
        assert_eq!(linux_command(&inv), format!("nikgobd pair {inv}"));

        // All URL routes, query param cases, fragments, CLI paths, wrapped pastes.
        for (ticket, upper, is_join) in [(&inv, &inv_upper, false), (&jt, &jt_upper, true)] {
            let wrapped = format!("{}\r\n  {}\t{}", &upper[..15], &upper[15..35], &upper[35..]);
            let valid_inputs = [
                ticket.clone(),
                upper.clone(),
                format!(" < '{wrapped}' > "),
                format!("nikgobd pair {upper}"),
                format!("/usr/local/bin/nikgobd pair\n\"{wrapped}\""),
                format!("\"C:\\Program Files\\NikGob\\nikgobd\" PAIR '{wrapped}'"),
                format!("C:\\Program Files\\NikGob\\nikgobd.exe pair {upper}"),
                format!("Invitation received\n<{upper}>\nfrom the desktop"),
                format!("Please pair ({ticket}) here"),
                format!("NikGob://PAIR#{upper}"),
                format!("nikgob://pair#t={upper}"),
                format!("nikgob://pair#TICKET={upper}"),
                format!("nikgob://pair?t={upper}"),
                format!("nikgob://pair?src=qr&T={upper}"),
                format!("nikgob://pair?ticket={upper}"),
                format!("nikgob://pair/{upper}"),
                format!("nikgob://pair/{upper}/"),
                format!("nikgob://pair?t=%4E{}&src=qr", &ticket[1..]),
                format!("https://music.nikgob.com/pair#{upper}"),
                format!("https://music.nikgob.com/pair/#t={upper}"),
                format!("https://music.nikgob.com:443/pair?T={upper}"),
                format!("https://music.nikgob.com/pair?t={upper}#top"),
                format!("https://music-api.nikgob.com/pair/{upper}"),
                format!("http://music-api.nikgob.com/pair?ticket={upper}"),
                format!("http://music.nikgob.com/pair#{upper}"),
                format!("nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23{ticket}"),
                format!("nikgob://?url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23{ticket}"),
            ];
            for input in valid_inputs {
                assert_eq!(extract_ticket(&input).as_deref(), Some(ticket.as_str()), "{input}");
                assert!(looks_like_mesh_ticket_or_pair_url(&input), "search bar detect: {input}");
                if is_join {
                    assert_eq!(extract_join(&input).as_deref(), Some(ticket.as_str()), "{input}");
                    assert_eq!(extract_invite(&input), None, "{input}");
                    assert_eq!(extract_any(&input), Some(ExtractedTicket::JoinMe(ticket.clone())));
                } else {
                    assert_eq!(extract_invite(&input).as_deref(), Some(ticket.as_str()), "{input}");
                    assert_eq!(extract_join(&input), None, "{input}");
                    assert_eq!(extract_any(&input), Some(ExtractedTicket::Invite(ticket.clone())));
                }
            }
        }

        // Open wrapper depth limit: 1 and 2 succeed, 3 rejected.
        let wrap = |link: &str| {
            let encoded = link
                .replace('%', "%25")
                .replace(':', "%3A")
                .replace('/', "%2F")
                .replace('#', "%23")
                .replace('?', "%3F")
                .replace('=', "%3D");
            format!("nikgob://open?url={encoded}")
        };
        let once = wrap(&pair_url(&inv));
        let twice = wrap(&once);
        assert_eq!(extract_ticket(&once).as_deref(), Some(inv.as_str()));
        assert_eq!(extract_ticket(&twice).as_deref(), Some(inv.as_str()));
        assert_eq!(extract_ticket(&wrap(&twice)), None);

        // Rejected URLs, unknown schemes, authority spoofing, and malformed escapes never fall back.
        for bad_url in [
            "https://evil.example/pair",
            "https://music.nikgob.com.evil.example/pair",
            "https://music.nikgob.com@evil.example/pair",
            "https://music.nikgob.com:443@evil.example/pair",
            "https://music.nikgob.com\\@evil.example/pair",
            "https://music-api.nikgob.com/wrong/pair",
            "https://music.nikgob.com/pairing",
            "https://music.nikgob.com?x=/pair",
            "//foreign.example/pair",
            "ftp://music.nikgob.com/pair",
            "nikgob://pair.evil.example",
            "nikgob://tv-pair",
        ] {
            assert_eq!(extract_ticket(&format!("{bad_url}#{inv}")), None, "{bad_url}#");
            assert_eq!(extract_ticket(&format!("{bad_url} {inv}")), None, "{bad_url} space");
            assert!(!looks_like_mesh_ticket_or_pair_url(&format!("{bad_url}#{inv}")), "{bad_url}");
        }
        for bad_esc in ["%", "%0", "%zz", "%ff", "%00"] {
            assert_eq!(extract_ticket(&format!("nikgob://pair#{inv}{bad_esc}")), None, "{bad_esc}");
        }
        assert_eq!(extract_ticket(&format!("nikgob://pair/{inv}/extra")), None);
        assert_eq!(extract_ticket(&format!("prefix{inv}")), None);
        assert!(!looks_like_mesh_ticket_or_pair_url("кино группа крови"));
        assert!(!looks_like_mesh_ticket_or_pair_url("nkm1"));
    }
}
