//! The invite ticket (`nkm1…`): what a device without a window needs to
//! join the ring — the holder's node id and LAN addresses, the invite's id,
//! a one-time secret (128 bits, the SPAKE2 password) and when it expires.
//! A Join-Me ticket (`nkj1…`) instead carries the unpaired device's address,
//! name and six-digit code. Both formats use lowercase unpadded base32 and
//! delegate v1 binary wire codec + URL extraction to [`nikgob_core::mesh_ticket`],
//! adding Ed25519 curve validation via [`iroh::PublicKey::from_bytes`].

use std::net::SocketAddr;

use iroh::PublicKey;
use nikgob_core::mesh_ticket::{
    self as core_ticket, RawInviteTicket, RawJoinTicket, RawTicketError,
};

pub use nikgob_core::mesh_ticket::ExtractedTicket;

pub const PREFIX: &str = core_ticket::INVITE_PREFIX;
pub const JOIN_PREFIX: &str = core_ticket::JOIN_PREFIX;
pub const MAX_NAME_BYTES: usize = core_ticket::MAX_NAME_BYTES;
/// Addresses a ticket carries at most.
pub const MAX_ADDRS: usize = core_ticket::MAX_ADDRS;
/// How long an invite works.
pub const LIFETIME_MS: i64 = core_ticket::LIFETIME_MS;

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

/// An unpaired device asks an Owner to connect directly with its pairing code.
#[derive(Clone, PartialEq, Eq)]
pub struct JoinTicket {
    pub node_id: PublicKey,
    pub code: String,
    pub expires_ms: i64,
    pub addrs: Vec<SocketAddr>,
    pub name: Option<String>,
}

impl std::fmt::Debug for JoinTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinTicket")
            .field("node_id", &self.node_id)
            .field("code", &"<redacted>")
            .field("expires_ms", &self.expires_ms)
            .field("addrs", &self.addrs)
            .field("name", &self.name)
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

impl From<RawTicketError> for TicketError {
    fn from(e: RawTicketError) -> Self {
        match e {
            RawTicketError::NotATicket => Self::NotATicket,
            RawTicketError::Version => Self::Version,
        }
    }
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
        RawInviteTicket {
            holder: *self.holder.as_bytes(),
            invite: self.invite,
            secret: self.secret,
            expires_ms: self.expires_ms,
            addrs: self.addrs.clone(),
        }
        .encode()
    }

    /// A ticket as pasted: spaces and line breaks are ignored, the case too.
    /// An expired one decodes (the caller says so with [`Self::expired`]).
    pub fn decode(text: &str) -> Result<Self, TicketError> {
        let raw = RawInviteTicket::decode(text)?;
        let holder = PublicKey::from_bytes(&raw.holder).map_err(|_| TicketError::NotATicket)?;
        Ok(Self {
            holder,
            invite: raw.invite,
            secret: raw.secret,
            expires_ms: raw.expires_ms,
            addrs: raw.addrs,
        })
    }

    pub fn expired(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_ms
    }
}

impl JoinTicket {
    pub fn encode(&self) -> String {
        let Ok(code): Result<[u8; 6], _> = self.code.as_bytes().try_into() else {
            return String::new();
        };
        RawJoinTicket {
            node_id: *self.node_id.as_bytes(),
            code,
            expires_ms: self.expires_ms,
            addrs: self.addrs.clone(),
            name: self.name.clone(),
        }
        .encode()
    }

    pub fn decode(text: &str) -> Result<Self, TicketError> {
        let raw = RawJoinTicket::decode(text)?;
        let node_id = PublicKey::from_bytes(&raw.node_id).map_err(|_| TicketError::NotATicket)?;
        let code = raw.code_str().ok_or(TicketError::NotATicket)?.to_owned();
        Ok(Self {
            node_id,
            code,
            expires_ms: raw.expires_ms,
            addrs: raw.addrs,
            name: raw.name,
        })
    }

    pub fn expired(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_ms
    }
}

/// The one-line command that pairs a Linux device with a ticket.
pub fn linux_command(ticket: &str) -> String {
    core_ticket::linux_command(ticket)
}

/// Decentralized pairing URL carrying `ticket` in the URL fragment so the
/// secret never leaves the device over HTTP.
pub fn pair_url(ticket: &str) -> String {
    core_ticket::pair_url(ticket)
}

/// Opens either pairing direction directly, without a web request.
pub fn pair_deep_link(ticket: &str) -> String {
    core_ticket::pair_deep_link(ticket)
}

/// Extracts and validates (including Ed25519 curve check) a canonical lowercase
/// `nkm1...` invite ticket from raw text, `nikgobd pair <ticket>`,
/// `nikgob://pair?t=...`, `nikgob://pair/...`,
/// `https://music.nikgob.com/pair#...`, or `https://music.nikgob.com/pair?t=...`.
pub fn extract(input: &str) -> Option<String> {
    core_ticket::extract_with(input, |raw| Ticket::decode(raw).ok().map(|t| t.encode()))
}

/// Extracts a canonical Join-Me ticket (including Ed25519 curve check) from the
/// same paste and URL forms.
pub fn extract_join(input: &str) -> Option<String> {
    core_ticket::extract_with(input, |raw| JoinTicket::decode(raw).ok().map(|t| t.encode()))
}

pub fn extract_any(input: &str) -> Option<ExtractedTicket> {
    extract(input)
        .map(ExtractedTicket::Invite)
        .or_else(|| extract_join(input).map(ExtractedTicket::JoinMe))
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

    fn join_sample() -> JoinTicket {
        let t = sample();
        JoinTicket {
            node_id: t.holder,
            code: "012345".into(),
            expires_ms: t.expires_ms,
            addrs: t.addrs,
            name: Some("Кухня".into()),
        }
    }

    fn decode_raw_body(text: &str, prefix: &str) -> Vec<u8> {
        let body = text.strip_prefix(prefix).unwrap();
        data_encoding::BASE32_NOPAD.decode(body.to_ascii_uppercase().as_bytes()).unwrap()
    }

    #[test]
    fn join_me_matches_the_v1_interoperability_vector() {
        let wire = "nkj1ahlvvgabqkyqvn6vjp7nhslea45a5yls6pnkmizfv4bbu2hxa5irumbrgiztiniaaab3wlgd3aaacbgavaasvodublijvumd2gc5bporr4";
        let jt = JoinTicket::decode(wire).unwrap();
        assert_eq!(jt.node_id.to_string(), "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
        assert_eq!(jt.code, "012345");
        assert_eq!(jt.expires_ms, 4_102_444_800_000);
        assert_eq!(jt.addrs, ["192.168.1.42:47220".parse::<SocketAddr>().unwrap()]);
        assert_eq!(jt.name.as_deref(), Some("Кухня"));
        assert_eq!(jt.encode(), wire);
    }

    #[test]
    fn join_me_wire_layout_and_paste_round_trip() {
        let t = join_sample();
        let s = t.encode();
        assert!(s.starts_with("nkj1"));
        assert_eq!(s.to_ascii_lowercase(), s);
        let b = decode_raw_body(&s, JOIN_PREFIX);
        assert_eq!(b[0], 1);
        assert_eq!(&b[1..33], t.node_id.as_bytes());
        assert_eq!(&b[33..39], b"012345");
        assert_eq!(&b[39..47], &t.expires_ms.to_be_bytes());
        assert_eq!(&b[47..53], &[2, 4, 192, 168, 0, 10]);
        assert_eq!(&b[53..55], &47220u16.to_be_bytes());
        assert_eq!(b[55], 6);
        assert_eq!(b[74] as usize, "Кухня".len());
        assert_eq!(&b[75..], "Кухня".as_bytes());
        assert_eq!(JoinTicket::decode(&s), Ok(t.clone()));
        let pasted = format!("  {}\n{} ", &s[..17].to_ascii_uppercase(), &s[17..]);
        assert_eq!(JoinTicket::decode(&pasted), Ok(t.clone()));
        assert!(!t.expired(t.expires_ms - 1));
        assert!(t.expired(t.expires_ms));
        let dbg = format!("{t:?}");
        assert!(dbg.contains("<redacted>") && !dbg.contains(&t.code));
    }

    #[test]
    fn join_me_sanitizes_and_limits_names_and_addresses() {
        let mut t = JoinTicket { name: Some("  \t ".into()), addrs: vec![], ..join_sample() };
        let empty = JoinTicket::decode(&t.encode()).unwrap();
        assert_eq!(empty.name, None);
        assert!(empty.addrs.is_empty());
        t.name = Some(format!("  A\n{} ", "ю".repeat(34)));
        t.addrs = vec!["10.0.0.2:10".parse().unwrap(); MAX_ADDRS + 2];
        let back = JoinTicket::decode(&t.encode()).unwrap();
        assert_eq!(back.name, Some(format!("A{}", "ю".repeat(31))));
        assert_eq!(back.addrs.len(), MAX_ADDRS);
        t.name = Some("ю".repeat(32));
        assert_eq!(JoinTicket::decode(&t.encode()).unwrap().name.unwrap().len(), 62);
    }

    #[test]
    fn join_me_rejects_bad_headers_addresses_ports_and_names() {
        let t = JoinTicket { name: Some("A".into()), addrs: vec![], ..join_sample() };
        let mut b = decode_raw_body(&t.encode(), JOIN_PREFIX);
        let decode = |bytes: &[u8]| JoinTicket::decode(&format!("{JOIN_PREFIX}{}", data_encoding::BASE32_NOPAD.encode(bytes)));
        for (i, value) in [(0, 0), (33, b' '), (38, b':'), (47, 9), (48, 0), (49, 0xff), (49, b'\n')] {
            let mut bad = b.clone();
            bad[i] = value;
            assert_eq!(decode(&bad), Err(TicketError::NotATicket));
        }
        let mut long = b[..48].to_vec();
        long.push(64);
        long.extend_from_slice(&[b'x'; 64]);
        assert_eq!(decode(&long), Err(TicketError::NotATicket));
        assert_eq!(decode(&b[..49]), Err(TicketError::NotATicket));
        b.push(0);
        assert_eq!(decode(&b), Err(TicketError::NotATicket));
        b.pop();
        b[0] = 2;
        assert_eq!(decode(&b), Err(TicketError::Version));
        b[0] = 1;
        b[1..33].fill(0);
        assert_eq!(decode(&b), Err(TicketError::NotATicket));
        let mut invite = decode_raw_body(&sample().encode(), PREFIX);
        invite[1..33].fill(0);
        let text = format!("{PREFIX}{}", data_encoding::BASE32_NOPAD.encode(&invite));
        assert_eq!(Ticket::decode(&text), Err(TicketError::NotATicket));

        // Port 0 is rejected on decode for both nkm1 and nkj1.
        let mut zero_port_inv = decode_raw_body(&sample().encode(), PREFIX);
        zero_port_inv[71] = 0;
        zero_port_inv[72] = 0;
        let ztext = format!("{PREFIX}{}", data_encoding::BASE32_NOPAD.encode(&zero_port_inv));
        assert_eq!(Ticket::decode(&ztext), Err(TicketError::NotATicket));
    }

    #[test]
    fn both_pairing_directions_keep_their_own_links_and_reject_spoofing() {
        let s = join_sample().encode();
        let invite = sample().encode();
        assert_eq!(pair_deep_link(&s), format!("nikgob://pair?t={s}"));
        assert_eq!(extract_any(&pair_deep_link(&invite)), Some(ExtractedTicket::Invite(invite.clone())));
        assert_eq!(extract_join(&invite), None);
        for raw in [
            s.clone(),
            format!(" {}\n{} ", &s[..15].to_ascii_uppercase(), &s[15..]),
            pair_deep_link(&s),
            format!("nikgob://pair/{s}"),
            format!("nikgob://pair#{s}"),
            format!("nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23{s}"),
            pair_url(&s),
            format!("https://music.nikgob.com/pair#t={s}"),
            format!("https://music.nikgob.com/pair?t={s}"),
            format!("Please pair ({s}) here"),
        ] {
            assert_eq!(extract_join(&raw).as_deref(), Some(s.as_str()));
            assert_eq!(extract_any(&raw), Some(ExtractedTicket::JoinMe(s.clone())));
            assert_eq!(extract(&raw), None);
        }
        for host in ["evil.example", "music.nikgob.com:443@evil.example", "music.nikgob.com\\@evil.example", "x@music.nikgob.com"] {
            assert_eq!(extract_any(&format!("https://{host}/pair#{s}")), None);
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
