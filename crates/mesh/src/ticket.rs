//! The invite ticket (`nkm1…`): what a device without a window needs to
//! join the ring — the holder's node id and LAN addresses, the invite's id,
//! a one-time secret (128 bits, the SPAKE2 password) and when it expires.
//! Base32, lowercase, so it survives a shell and a QR code.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use iroh::PublicKey;

pub const PREFIX: &str = "nkm1";
const VERSION: u8 = 1;
/// Addresses a ticket carries at most.
pub const MAX_ADDRS: usize = 8;
/// How long an invite works.
pub const LIFETIME_MS: i64 = 15 * 60 * 1000;

#[derive(Clone, PartialEq, Eq)]
pub struct Ticket {
    pub holder: PublicKey,
    pub invite: [u8; 8],
    pub secret: [u8; 16],
    pub expires_ms: i64,
    pub addrs: Vec<SocketAddr>,
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ticket")
            .field("holder", &self.holder)
            .field("invite", &self.invite)
            .field("secret", &"<redacted>")
            .field("expires_ms", &self.expires_ms)
            .field("addrs", &self.addrs)
            .finish()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum TicketError {
    /// Not a ticket of this player.
    NotATicket,
    /// A ticket of a newer player.
    Version,
    Expired,
}

impl TicketError {
    /// What the owner is told about `nikgobd pair`'s argument, in `loc`.
    pub fn message_in(&self, loc: nikgob_core::i18n::Locale) -> String {
        let s = nikgob_core::i18n::mesh_in(loc);
        match self {
            Self::NotATicket => s.not_a_ticket.to_owned(),
            Self::Version => s.newer_invite.to_owned(),
            Self::Expired => s.invite_expired.to_owned(),
        }
    }
}

impl std::fmt::Display for TicketError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotATicket => "not an invite ticket",
            Self::Version => "an invite ticket of a newer version",
            Self::Expired => "the invite ticket has expired",
        })
    }
}

impl Ticket {
    pub fn encode(&self) -> String {
        let mut b = Vec::with_capacity(70 + self.addrs.len() * 19);
        b.push(VERSION);
        b.extend_from_slice(self.holder.as_bytes());
        b.extend_from_slice(&self.invite);
        b.extend_from_slice(&self.secret);
        b.extend_from_slice(&self.expires_ms.to_be_bytes());
        let addrs: Vec<&SocketAddr> = self.addrs.iter().take(MAX_ADDRS).collect();
        b.push(addrs.len() as u8);
        for a in addrs {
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
        format!("{PREFIX}{}", data_encoding::BASE32_NOPAD.encode(&b).to_ascii_lowercase())
    }

    /// A ticket as pasted: spaces and line breaks are ignored, the case too.
    /// An expired one decodes (the caller says so with [`Self::expired`]).
    pub fn decode(text: &str) -> Result<Self, TicketError> {
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let lower = compact.to_ascii_lowercase();
        let body = lower.strip_prefix(PREFIX).ok_or(TicketError::NotATicket)?;
        let bytes = data_encoding::BASE32_NOPAD.decode(body.to_ascii_uppercase().as_bytes()).map_err(|_| TicketError::NotATicket)?;
        let mut r = Reader { b: &bytes, at: 0 };
        match r.u8()? {
            VERSION => {}
            v if v > VERSION => return Err(TicketError::Version),
            _ => return Err(TicketError::NotATicket),
        }
        let holder = PublicKey::from_bytes(&r.array::<32>()?).map_err(|_| TicketError::NotATicket)?;
        let invite = r.array::<8>()?;
        let secret = r.array::<16>()?;
        let expires_ms = i64::from_be_bytes(r.array::<8>()?);
        let n = r.u8()? as usize;
        if n > MAX_ADDRS {
            return Err(TicketError::NotATicket);
        }
        let mut addrs = Vec::with_capacity(n);
        for _ in 0..n {
            let ip = match r.u8()? {
                4 => IpAddr::V4(Ipv4Addr::from(r.array::<4>()?)),
                6 => IpAddr::V6(Ipv6Addr::from(r.array::<16>()?)),
                _ => return Err(TicketError::NotATicket),
            };
            let port = u16::from_be_bytes(r.array::<2>()?);
            addrs.push(SocketAddr::new(ip, port));
        }
        if r.at != bytes.len() {
            return Err(TicketError::NotATicket);
        }
        Ok(Self { holder, invite, secret, expires_ms, addrs })
    }

    pub fn expired(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_ms
    }
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> Result<u8, TicketError> {
        let v = *self.b.get(self.at).ok_or(TicketError::NotATicket)?;
        self.at += 1;
        Ok(v)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], TicketError> {
        let s = self.b.get(self.at..self.at + N).ok_or(TicketError::NotATicket)?;
        self.at += N;
        let mut a = [0u8; N];
        a.copy_from_slice(s);
        Ok(a)
    }
}

/// The one-line command that pairs a Linux device with a ticket.
pub fn linux_command(ticket: &str) -> String {
    format!("nikgobd pair {ticket}")
}

/// Decentralized pairing URL carrying `ticket` in the URL fragment so the
/// secret never leaves the device over HTTP.
pub fn pair_url(ticket: &str) -> String {
    format!("https://music.nikgob.com/pair#{ticket}")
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

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k.eq_ignore_ascii_case(key) && !v.is_empty()).then_some(v)
    })
}

fn try_decode_canonical(raw: &str) -> Option<String> {
    Ticket::decode(raw).ok().map(|t| t.encode())
}

fn extract_from_uri_parts(tail_segs: &[&str], query: &str, fragment: &str) -> Option<String> {
    if !fragment.is_empty() {
        let frag = percent_decode(fragment);
        let frag = frag.trim();
        let cand = strip_prefix_ci(frag, "t=")
            .or_else(|| strip_prefix_ci(frag, "ticket="))
            .unwrap_or(frag);
        if let Some(t) = try_decode_canonical(cand) {
            return Some(t);
        }
    }
    if let Some(v) = query_param(query, "t").or_else(|| query_param(query, "ticket")) {
        let decoded = percent_decode(v);
        if let Some(t) = try_decode_canonical(&decoded) {
            return Some(t);
        }
    }
    if let Some(seg) = tail_segs.first() {
        let decoded = percent_decode(seg);
        if let Some(t) = try_decode_canonical(&decoded) {
            return Some(t);
        }
    }
    None
}

fn extract_depth(input: &str, depth: u8) -> Option<String> {
    if depth > 2 {
        return None;
    }
    let clean = input.trim().trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>'));
    if clean.is_empty() {
        return None;
    }
    // 1. Raw ticket (allows whitespace / line breaks / uppercase).
    if let Some(t) = try_decode_canonical(clean) {
        return Some(t);
    }
    // 2. Custom `nikgob://` scheme.
    if let Some(rest) = strip_prefix_ci(clean, "nikgob://") {
        let (before_hash, fragment) = rest.split_once('#').unwrap_or((rest, ""));
        let (path_part, query_part) = before_hash.split_once('?').unwrap_or((before_hash, ""));
        let segs: Vec<&str> = path_part.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
        if matches!(segs.first().copied(), Some("open") | None)
            && let Some(inner) = query_param(query_part, "url")
        {
            return extract_depth(&percent_decode(inner), depth + 1);
        }
        if segs.first().is_some_and(|s| s.eq_ignore_ascii_case("pair")) {
            return extract_from_uri_parts(&segs[1..], query_part, fragment);
        }
        return None;
    }
    // 3. `https://music.nikgob.com/pair...` (never accepts arbitrary foreign hosts or `@` userinfo).
    if let Some(rest) = strip_prefix_ci(clean, "https://").or_else(|| strip_prefix_ci(clean, "http://")) {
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
            && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        let host = host.to_ascii_lowercase();
        if !matches!(host.as_str(), "music.nikgob.com" | "music-api.nikgob.com") {
            return None;
        }
        let (before_hash, fragment) = path_and_q.split_once('#').unwrap_or((path_and_q, ""));
        let (path_part, query_part) = before_hash.split_once('?').unwrap_or((before_hash, ""));
        let segs: Vec<&str> = path_part.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
        if segs.first().is_some_and(|s| s.eq_ignore_ascii_case("pair")) {
            return extract_from_uri_parts(&segs[1..], query_part, fragment);
        }
        return None;
    }
    // 4. `nikgobd pair <ticket>` (including multiline wrapped paste).
    if let Some(after_cmd) = strip_prefix_ci(clean, "nikgobd") {
        let after_cmd = after_cmd.trim_start();
        if let Some(after_pair) = strip_prefix_ci(after_cmd, "pair")
            && after_pair.starts_with(char::is_whitespace)
            && let Some(t) = try_decode_canonical(after_pair.trim().trim_matches(|c| matches!(c, '"' | '\'')))
        {
            return Some(t);
        }
    }
    // 5. Fallback token scan for pasted text snippets containing a standalone `nkm1...` token.
    for tok in clean.split_whitespace() {
        let trimmed = tok.trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>' | ',' | ';' | ')' | '('));
        if strip_prefix_ci(trimmed, PREFIX).is_some()
            && let Some(t) = try_decode_canonical(trimmed)
        {
            return Some(t);
        }
    }
    None
}

/// Extracts and validates a canonical lowercase `nkm1...` invite ticket from
/// raw text, `nikgobd pair <ticket>`, `nikgob://pair?t=...`, `nikgob://pair/...`,
/// `https://music.nikgob.com/pair#...`, or `https://music.nikgob.com/pair?t=...`.
pub fn extract(input: &str) -> Option<String> {
    extract_depth(input, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Ticket {
        Ticket {
            holder: iroh::SecretKey::from_bytes(&[7; 32]).public(),
            invite: [1, 2, 3, 4, 5, 6, 7, 8],
            secret: [9; 16],
            expires_ms: 1_763_300_000_000,
            addrs: vec!["192.168.0.10:47220".parse().unwrap(), "[fe80::1]:47220".parse().unwrap()],
        }
    }

    #[test]
    fn a_ticket_round_trips_and_survives_pasting() {
        let t = sample();
        let s = t.encode();
        assert!(s.starts_with("nkm1"));
        assert!(s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()), "{s}");
        assert_eq!(Ticket::decode(&s), Ok(t.clone()));
        let pasted = format!("  {}\n{}  ", &s[..20].to_ascii_uppercase(), &s[20..]);
        assert_eq!(Ticket::decode(&pasted), Ok(t.clone()));
        assert_eq!(linux_command(&s), format!("nikgobd pair {s}"));
        let none = Ticket { addrs: Vec::new(), ..t };
        assert_eq!(Ticket::decode(&none.encode()), Ok(none));
    }

    #[test]
    fn a_broken_or_foreign_ticket_is_refused() {
        let s = sample().encode();
        assert_eq!(Ticket::decode("hello"), Err(TicketError::NotATicket));
        assert_eq!(Ticket::decode(&s[..s.len() - 4]), Err(TicketError::NotATicket));
        assert_eq!(Ticket::decode(&format!("{s}aa")), Err(TicketError::NotATicket));
        let mut b = data_encoding::BASE32_NOPAD.decode(s[4..].to_ascii_uppercase().as_bytes()).unwrap();
        b[0] = 9;
        let newer = format!("nkm1{}", data_encoding::BASE32_NOPAD.encode(&b).to_ascii_lowercase());
        assert_eq!(Ticket::decode(&newer), Err(TicketError::Version));
    }

    #[test]
    fn a_ticket_expires() {
        let t = sample();
        assert!(!t.expired(t.expires_ms - 1));
        assert!(t.expired(t.expires_ms));
        assert_eq!(TicketError::Expired.message_in(nikgob_core::i18n::Locale::Ru), "Приглашение истекло");
        assert_eq!(TicketError::Expired.message_in(nikgob_core::i18n::Locale::En), "The invitation has expired");
        assert_eq!(TicketError::NotATicket.message_in(nikgob_core::i18n::Locale::En), "Not an invitation");
    }

    #[test]
    fn pair_url_and_extract_handle_all_supported_formats() {
        let s = sample().encode();
        let upper = s.to_ascii_uppercase();
        assert_eq!(pair_url(&s), format!("https://music.nikgob.com/pair#{s}"));

        assert_eq!(extract(&s).as_deref(), Some(s.as_str()));
        assert_eq!(extract(&format!("  {}\n{}  ", &upper[..16], &upper[16..])).as_deref(), Some(s.as_str()));
        assert_eq!(extract(&linux_command(&s)).as_deref(), Some(s.as_str()));
        assert_eq!(extract(&format!("nikgobd pair {upper}")).as_deref(), Some(s.as_str()));
        assert_eq!(extract(&format!("nikgob://pair?t={s}")).as_deref(), Some(s.as_str()));
        assert_eq!(extract(&format!("nikgob://pair/{s}")).as_deref(), Some(s.as_str()));
        assert_eq!(extract(&format!("nikgob://pair#{s}")).as_deref(), Some(s.as_str()));
        assert_eq!(extract(&pair_url(&s)).as_deref(), Some(s.as_str()));
        assert_eq!(extract(&format!("https://music.nikgob.com/pair#t={s}")).as_deref(), Some(s.as_str()));
        assert_eq!(extract(&format!("https://music.nikgob.com/pair?t={s}")).as_deref(), Some(s.as_str()));
        assert_eq!(
            extract(&format!("nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23{s}")).as_deref(),
            Some(s.as_str())
        );

        // Reject invalid tickets, foreign hosts, and `@`/backslash authority spoofing.
        assert_eq!(extract("hello world"), None);
        assert_eq!(extract("https://music.nikgob.com/pair#nkm1invalid"), None);
        assert_eq!(extract(&format!("https://evil.example/pair#{s}")), None);
        assert_eq!(extract(&format!("https://music.nikgob.com:443@evil.example/pair#{s}")), None);
        assert_eq!(extract(&format!("https://music.nikgob.com@evil.example/pair#{s}")), None);
        assert_eq!(extract(&format!("https://music.nikgob.com\\@evil.example/pair#{s}")), None);
        assert_eq!(extract("nikgob://tv-pair?code=123456"), None);
    }
}
