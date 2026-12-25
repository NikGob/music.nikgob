//! Opens external music URLs (`spotify:`, `open.spotify.com`, YouTube /
//! YouTube Music, Deezer, SoundCloud, and `nikgob://`) directly in the player.
//!
//! Resolution order:
//! 1. Local library match by UUID (`nikgob://`) or stored remote ID (`track_by_remote`
//!    / `release_by_remote` / `artist_by_remote` / `playlist_by_remote`).
//! 2. Direct stream page navigation (albums, playlists, artists) or track lookup
//!    and playback on the target streaming service.
//! 3. Graceful fallback (public Deezer API / cross-service search) if the target
//!    service is disabled or not logged in.

use std::io::{Cursor, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nikgob_core::i18n::activity::{activity_in, fmt_link_track_failed_in};
use nikgob_core::model::{ArtistId, PlaylistId, ReleaseId, TrackId};
use nikgob_core::streaming::{EntityKind, RemoteId, SearchKind, Service, StreamService, StreamTrack};
use nikgob_metadata::{Deezer, Http};
use nikgob_view as v;

use crate::{Later, Worker};

/// Parsed destination of a music URL or custom URI scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedLink {
    Remote {
        service: Service,
        kind: EntityKind,
        id: String,
    },
    LocalTrack(TrackId),
    LocalRelease(ReleaseId),
    LocalArtist(ArtistId),
    LocalPlaylist(PlaylistId),
    /// SoundCloud links use human-readable permalinks (`soundcloud.com/user/slug`)
    /// rather than numeric IDs, so we resolve them via search.
    SoundCloudQuery {
        query: String,
        is_set: bool,
    },
    /// Short smart-link card hosted on `music.nikgob.com` (or custom share server),
    /// resolved via `GET <api_url>`.
    ShareCard {
        api_url: String,
    },
    /// Zero-DB stateless compressed playlist (`/pl?d=<token>` or `/pl#<token>`),
    /// decoded offline with a hard 32 KB decompressed cap.
    StatelessPlaylist {
        title: String,
        artist: String,
        links: Vec<(Service, String)>,
        tracks: Vec<ShareCardTrack>,
    },
    /// Quick Connect TV pairing deep link (`nikgob://tv-pair?code=482917` or
    /// `https://music.nikgob.com/tv?code=482917`).
    TvPair {
        code: String,
    },
    /// Mesh invitation or Join-Me ticket, pasted or opened as a link.
    MeshPair {
        ticket: String,
    },
}

/// Pairing confirmation metadata, decoded without depending on nikgob-mesh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MeshTicketInfo {
    pub(crate) ticket: String,
    pub(crate) kind: v::MeshPendingKind,
    pub(crate) expires_ms: i64,
    pub(crate) host_hint: Option<String>,
    pub(crate) device_name: Option<String>,
}

/// Validate both v1 layouts via `nikgob_core::mesh_ticket` before offering a
/// pairing confirmation. The Mesh service verifies the Ed25519 curve point
/// before connecting.
pub(crate) fn inspect_mesh_ticket(raw: &str) -> Option<MeshTicketInfo> {
    let decoded = nikgob_core::mesh_ticket::decode_any(raw).ok()?;
    let ticket: String = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let kind = if decoded.is_join() {
        v::MeshPendingKind::AdmitDevice
    } else {
        v::MeshPendingKind::Invite
    };
    Some(MeshTicketInfo {
        ticket,
        kind,
        expires_ms: decoded.expires_ms(),
        host_hint: decoded.host_hint(),
        device_name: decoded.device_name().map(str::to_owned),
    })
}

fn extract_mesh_pair_ticket(tail_segs: &[&str], query: &str, fragment: &str) -> Option<String> {
    if !fragment.is_empty() {
        let frag = percent_decode(fragment);
        let frag = frag.trim();
        let cand = strip_prefix_ci(frag, "t=")
            .or_else(|| strip_prefix_ci(frag, "ticket="))
            .unwrap_or(frag);
        if let Some(info) = inspect_mesh_ticket(cand) {
            return Some(info.ticket);
        }
    }
    if let Some(raw) = query_param(query, "t").or_else(|| query_param(query, "ticket")) {
        let decoded = percent_decode(raw);
        if let Some(info) = inspect_mesh_ticket(&decoded) {
            return Some(info.ticket);
        }
    }
    if let Some(seg) = tail_segs.first() {
        let decoded = percent_decode(seg);
        if let Some(info) = inspect_mesh_ticket(&decoded) {
            return Some(info.ticket);
        }
    }
    None
}

/// Decodes `%XX` and `+` sequences in a query parameter value.
pub fn percent_decode(s: &str) -> String {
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

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key && !v.is_empty()).then_some(v)
    })
}

/// Parses a Spotify, YouTube / YouTube Music, Deezer, SoundCloud, or `nikgob://` link.
#[cfg(test)]
pub fn parse_music_url(raw: &str) -> Option<ParsedLink> {
    parse_music_url_with_share_base(raw, None)
}

/// Like [`parse_music_url`], also resolving links pointing to the user's configured
/// custom universal share page (`share_base`, e.g. `https://share.nikgob.com/`).
pub fn parse_music_url_with_share_base(raw: &str, share_base: Option<&str>) -> Option<ParsedLink> {
    parse_music_url_depth(raw.trim(), share_base, 0)
}

fn strip_http_scheme(s: &str) -> Option<&str> {
    strip_prefix_ci(s, "https://").or_else(|| strip_prefix_ci(s, "http://"))
}

fn split_host_and_path(without_scheme: &str) -> Option<(String, &str)> {
    let (authority, rest) = match without_scheme.find(['/', '?', '#']) {
        Some(idx) if without_scheme.as_bytes()[idx] == b'/' => (&without_scheme[..idx], &without_scheme[idx + 1..]),
        Some(idx) => (&without_scheme[..idx], &without_scheme[idx..]),
        None => (without_scheme, ""),
    };
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority.chars().any(char::is_whitespace)
    {
        return None;
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let (ip, rest_port) = after_open.split_once(']')?;
        let port = match rest_port {
            "" => None,
            p => Some(p.strip_prefix(':')?),
        };
        (ip, port)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if let Some(p) = port
        && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    if host.is_empty() {
        return None;
    }
    Some((host.to_ascii_lowercase(), rest))
}

fn strip_share_base_path<'a>(host: &str, path_only: &'a str, share_base: &str) -> Option<&'a str> {
    let base_rest = strip_http_scheme(share_base.trim())?;
    let (base_host, base_path_and_q) = split_host_and_path(base_rest)?;
    if host != base_host {
        return None;
    }
    let base_path = base_path_and_q
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('/');
    if base_path.is_empty() {
        Some(path_only)
    } else if path_only == base_path {
        Some("")
    } else {
        path_only
            .strip_prefix(base_path)
            .and_then(|rest| rest.strip_prefix('/'))
    }
}

fn valid_slug_part(s: &str, max_len: usize) -> bool {
    !s.is_empty()
        && s.len() <= max_len
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn parse_share_path(segs: &[&str], api_base: &str) -> Option<ParsedLink> {
    if let ["t" | "a" | "p" | "s", id] = segs
        && (6..=20).contains(&id.len())
        && valid_id(id)
    {
        return Some(ParsedLink::ShareCard {
            api_url: format!("{api_base}/api/card/{id}"),
        });
    }
    if let [seg1, seg2] = segs {
        let s1 = seg1.to_ascii_lowercase();
        let s2 = seg2.to_ascii_lowercase();
        if !matches!(s1.as_str(), "t" | "a" | "p" | "s" | "api" | "_app" | "static" | "assets")
            && valid_slug_part(&s1, 64)
            && valid_slug_part(&s2, 80)
        {
            return Some(ParsedLink::ShareCard {
                api_url: format!("{api_base}/api/card-by-slug?slug={s1}/{s2}"),
            });
        }
    }
    None
}

fn is_deezer_locale(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() == 2 {
        b.iter().all(u8::is_ascii_alphabetic)
    } else if b.len() == 5 {
        matches!(b[2], b'-' | b'_')
            && b[0].is_ascii_alphabetic()
            && b[1].is_ascii_alphabetic()
            && b[3].is_ascii_alphabetic()
            && b[4].is_ascii_alphabetic()
    } else {
        false
    }
}

const SC_RESERVED_ROOTS: &[&str] = &[
    "discover",
    "search",
    "charts",
    "you",
    "stream",
    "feed",
    "upload",
    "settings",
    "messages",
    "notifications",
    "stations",
    "people",
    "terms-of-use",
    "pages",
];

const SC_PROFILE_TABS: &[&str] = &[
    "likes",
    "tracks",
    "albums",
    "popular-tracks",
    "reposts",
    "following",
    "followers",
    "comments",
    "spotlight",
    "recommended",
];

fn parse_music_url_depth(input: &str, share_base: Option<&str>, depth: u8) -> Option<ParsedLink> {
    if depth > 2 || input.is_empty() {
        return None;
    }
    let clean = input.trim().trim_matches(|c| c == '"' || c == '\'' || c == '<' || c == '>');

    if let Some(info) = inspect_mesh_ticket(clean) {
        return Some(ParsedLink::MeshPair { ticket: info.ticket });
    }

    // 1. Custom `nikgob://` scheme.
    if let Some(rest) = strip_prefix_ci(clean, "nikgob://") {
        let (before_hash, fragment) = rest.split_once('#').unwrap_or((rest, ""));
        let (path_part, query_part) = before_hash.split_once('?').unwrap_or((before_hash, ""));
        let path_part = path_part.trim_matches('/');
        let segs: Vec<&str> = path_part.split('/').filter(|s| !s.is_empty()).collect();
        if matches!(segs.first().copied(), Some("open") | None)
            && let Some(inner) = query_param(query_part, "url")
        {
            let decoded = percent_decode(inner);
            return parse_music_url_depth(&decoded, share_base, depth + 1);
        }
        if segs.first().is_some_and(|s| s.eq_ignore_ascii_case("pair")) {
            let ticket = extract_mesh_pair_ticket(&segs[1..], query_part, fragment)?;
            return Some(ParsedLink::MeshPair { ticket });
        }
        if segs.first().is_some_and(|s| s.eq_ignore_ascii_case("tv-pair") || s.eq_ignore_ascii_case("tv")) {
            let raw_code = query_param(query_part, "code")
                .map(percent_decode)
                .or_else(|| segs.get(1).map(|s| percent_decode(s)))?;
            let code = crate::tv_pair::normalize_code(&raw_code)?;
            return Some(ParsedLink::TvPair { code });
        }
        if segs.len() >= 2 {
            let id = segs[1];
            match segs[0].to_ascii_lowercase().as_str() {
                "track" => return id.parse().ok().map(ParsedLink::LocalTrack),
                "album" | "release" => return id.parse().ok().map(ParsedLink::LocalRelease),
                "artist" => return id.parse().ok().map(ParsedLink::LocalArtist),
                "playlist" => return id.parse().ok().map(ParsedLink::LocalPlaylist),
                _ => {}
            }
        }
        return None;
    }

    // 2. `spotify:<kind>:<id>` (or `spotify:user:<user>:playlist:<id>`).
    if let Some(rest) = strip_prefix_ci(clean, "spotify:") {
        let parts: Vec<&str> = rest.split(':').filter(|s| !s.is_empty()).collect();
        let (kind_str, id) = match parts.as_slice() {
            [k, id] => (*k, *id),
            ["user", _, k, id] => (*k, *id),
            _ => return None,
        };
        let id = id.split(['?', '#']).next().unwrap_or(id);
        let kind = parse_entity_kind(kind_str)?;
        if !valid_id(id) {
            return None;
        }
        return Some(ParsedLink::Remote {
            service: Service::Spotify,
            kind,
            id: id.to_owned(),
        });
    }

    // 3. HTTP(S) URLs.
    let without_scheme = strip_http_scheme(clean)?;
    let (host, path_and_query) = split_host_and_path(without_scheme)?;
    let (before_hash, fragment) = path_and_query.split_once('#').unwrap_or((path_and_query, ""));
    let (path_only, query) = before_hash.split_once('?').unwrap_or((before_hash, ""));
    let path_only = path_only.trim_matches('/');
    let segs: Vec<&str> = path_only.split('/').filter(|s| !s.is_empty()).collect();

    // Built-in music.nikgob.com share cards (`/(t|a|p|s)/<id>`, `/<artist>/<slug>`, `/pl?d=...`, `/pair#...`, and `/tv?code=...`).
    if matches!(host.as_str(), "music.nikgob.com" | "music-api.nikgob.com") {
        if segs == ["tv"] {
            let raw_code = query_param(query, "code").map(percent_decode)?;
            let code = crate::tv_pair::normalize_code(&raw_code)?;
            return Some(ParsedLink::TvPair { code });
        }
        if segs.first().is_some_and(|s| s.eq_ignore_ascii_case("pair")) {
            let ticket = extract_mesh_pair_ticket(&segs[1..], query, fragment)?;
            return Some(ParsedLink::MeshPair { ticket });
        }
        if segs == ["pl"] {
            return parse_stateless_playlist_url(query, fragment);
        }
        if let Some(parsed) = parse_share_path(&segs, super::share::DEFAULT_SHARE_API) {
            return Some(parsed);
        }
    }

    // Custom universal share page (`metadata.share_page_url`).
    if let Some(base) = share_base.filter(|b| !b.trim().is_empty())
        && let Some(rel_path) = strip_share_base_path(&host, path_only, base)
    {
        for key in ["url", "sp", "yt", "dz", "sc"] {
            if let Some(raw_target) = query_param(query, key) {
                let decoded = percent_decode(raw_target);
                if let Some(parsed) = parse_music_url_depth(&decoded, None, depth + 1) {
                    return Some(parsed);
                }
            }
        }
        let rel_segs: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
        if rel_segs == ["pl"] {
            return parse_stateless_playlist_url(query, fragment);
        }
        let origin = base
            .trim()
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        return parse_share_path(&rel_segs, origin);
    }

    // Spotify web URLs:
    // - open.spotify.com/(intl-xx/)?(track|album|playlist|artist)/<id>
    // - open.spotify.com/(intl-xx/)?user/<user>/playlist/<id>
    if host == "open.spotify.com" || host == "play.spotify.com" {
        let slice = match segs.first().copied() {
            Some(s) if s.starts_with("intl-") => &segs[1..],
            _ => &segs[..],
        };
        let (kind_str, id) = match slice {
            ["user", _, k, id, ..] => (*k, *id),
            [k, id, ..] => (*k, *id),
            _ => return None,
        };
        if let Some(kind) = parse_entity_kind(kind_str)
            && valid_id(id)
        {
            return Some(ParsedLink::Remote {
                service: Service::Spotify,
                kind,
                id: id.to_owned(),
            });
        }
        return None;
    }

    // YouTube / YouTube Music.
    if host == "youtu.be" {
        if let Some(&id) = segs.first()
            && valid_id(id)
        {
            return Some(ParsedLink::Remote {
                service: Service::Youtube,
                kind: EntityKind::Track,
                id: id.to_owned(),
            });
        }
        return None;
    }
    if matches!(host.as_str(), "music.youtube.com" | "www.youtube.com" | "youtube.com" | "m.youtube.com") {
        if segs.first().copied() == Some("watch")
            && let Some(v) = query_param(query, "v")
            && valid_id(v)
        {
            return Some(ParsedLink::Remote {
                service: Service::Youtube,
                kind: EntityKind::Track,
                id: v.to_owned(),
            });
        }
        if segs.len() >= 2 && segs[0] == "shorts" && valid_id(segs[1]) {
            return Some(ParsedLink::Remote {
                service: Service::Youtube,
                kind: EntityKind::Track,
                id: segs[1].to_owned(),
            });
        }
        if segs.first().copied() == Some("playlist")
            && let Some(list) = query_param(query, "list")
            && valid_id(list)
        {
            let kind = if list.starts_with("MPREb_") { EntityKind::Album } else { EntityKind::Playlist };
            return Some(ParsedLink::Remote {
                service: Service::Youtube,
                kind,
                id: list.to_owned(),
            });
        }
        if segs.len() >= 2 && segs[0] == "browse" && valid_id(segs[1]) {
            let id = segs[1];
            let (kind, clean_id) = if id.starts_with("MPREb_") {
                (EntityKind::Album, id)
            } else if id.starts_with("UC") {
                (EntityKind::Artist, id)
            } else if let Some(pl) = id.strip_prefix("VL") {
                (EntityKind::Playlist, pl)
            } else {
                (EntityKind::Album, id)
            };
            return Some(ParsedLink::Remote {
                service: Service::Youtube,
                kind,
                id: clean_id.to_owned(),
            });
        }
        if segs.len() >= 2 && segs[0] == "channel" && valid_id(segs[1]) {
            return Some(ParsedLink::Remote {
                service: Service::Youtube,
                kind: EntityKind::Artist,
                id: segs[1].to_owned(),
            });
        }
        return None;
    }

    // Deezer: deezer.com/(xx|xx-yy/)?(track|album|playlist|artist)/<id>
    if host == "deezer.com" || host == "www.deezer.com" {
        let slice = if segs.first().is_some_and(|s| is_deezer_locale(s)) {
            &segs[1..]
        } else {
            &segs[..]
        };
        if slice.len() >= 2
            && let Some(kind) = parse_entity_kind(slice[0])
            && slice[1].chars().all(|c| c.is_ascii_digit())
            && !slice[1].is_empty()
        {
            return Some(ParsedLink::Remote {
                service: Service::Deezer,
                kind,
                id: slice[1].to_owned(),
            });
        }
        return None;
    }

    // SoundCloud: soundcloud.com/<user>/<track-slug> or /<user>/sets/<playlist-slug>
    if host == "soundcloud.com" || host == "www.soundcloud.com" || host == "m.soundcloud.com" {
        if segs.len() >= 2 && !SC_RESERVED_ROOTS.contains(&segs[0].to_ascii_lowercase().as_str()) {
            let second = segs[1].to_ascii_lowercase();
            let (is_set, slug) = if second == "sets" {
                let Some(&set_slug) = segs.get(2) else {
                    return None;
                };
                (true, set_slug)
            } else if SC_PROFILE_TABS.contains(&second.as_str()) {
                return None;
            } else {
                (false, segs[1])
            };
            let artist = humanize_slug(segs[0]);
            let title = humanize_slug(slug);
            let query = format!("{artist} {title}").trim().to_owned();
            if !query.is_empty() {
                return Some(ParsedLink::SoundCloudQuery { query, is_set });
            }
        }
        return None;
    }

    None
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

fn parse_entity_kind(s: &str) -> Option<EntityKind> {
    match s.to_ascii_lowercase().as_str() {
        "track" => Some(EntityKind::Track),
        "album" => Some(EntityKind::Album),
        "playlist" => Some(EntityKind::Playlist),
        "artist" => Some(EntityKind::Artist),
        _ => None,
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn humanize_slug(slug: &str) -> String {
    percent_decode(slug).replace(['-', '_'], " ")
}

impl Worker {
    /// Requests the UI to navigate once to `route`.
    pub(crate) fn request_route(&mut self, route: v::Route) {
        self.bump_play_intent();
        self.streaming.open_route_seq = self.streaming.open_route_seq.wrapping_add(1);
        let seq = self.streaming.open_route_seq;
        self.publish(|s| s.open_route = Some((seq, route)));
    }

    fn show_open_link_toast(&mut self, text: &str) {
        self.drop_open_link_toast();
        let id = self.push_toast(v::ToastKind::Working, text.to_owned(), None, None, false);
        self.streaming.open_link_toast = Some(id);
    }

    fn drop_open_link_toast(&mut self) {
        if let Some(id) = self.streaming.open_link_toast.take() {
            self.publish(|s| s.toasts.retain(|t| t.id != id));
        }
    }

    /// `Command::OpenUrl`: parses and opens a music URL in our player.
    pub(crate) fn open_url(&mut self, raw: String) {
        let s = activity_in(self.locale());
        let share_base = self
            .settings_path
            .as_deref()
            .and_then(|p| nikgob_core::settings::Settings::load(p).ok())
            .and_then(|cfg| cfg.metadata.share_page_url);
        let Some(parsed) = parse_music_url_with_share_base(&raw, share_base.as_deref()) else {
            self.toast_err(s.link_unrecognized, None);
            return;
        };

        match parsed {
            ParsedLink::LocalTrack(id) => {
                if self.lib.get_track(id).ok().flatten().is_some() {
                    self.play_tracks(&[id], Some(0), v::QueueOrigin::Search { service: None });
                } else {
                    self.toast_err(s.link_track_not_found, None);
                }
            }
            ParsedLink::LocalRelease(id) => {
                if self.lib.get_release(id).ok().flatten().is_some() {
                    self.load_release(id);
                    self.request_route(v::Route::Release(id));
                } else {
                    self.toast_err(s.link_album_not_found, None);
                }
            }
            ParsedLink::LocalArtist(id) => {
                if self.lib.get_artist(id).ok().flatten().is_some() {
                    self.load_artist(id);
                    self.request_route(v::Route::Artist(id));
                } else {
                    self.toast_err(s.link_artist_not_found, None);
                }
            }
            ParsedLink::LocalPlaylist(id) => {
                if id == v::LIKED_PLAYLIST && self.is_guest() {
                    log::info!("guest: blocking nikgob://playlist/liked deep link");
                    return;
                }
                if id == v::LIKED_PLAYLIST || self.lib.get_playlist(id).ok().flatten().is_some() {
                    self.load_playlist(id);
                    self.request_route(v::Route::Playlist(id));
                } else {
                    self.toast_err(s.link_playlist_not_found, None);
                }
            }
            ParsedLink::Remote { service, kind, id } => {
                let remote = RemoteId::new(service, id);
                self.open_remote_link(remote, kind);
            }
            ParsedLink::SoundCloudQuery { query, is_set } => {
                self.open_soundcloud_query(query, is_set);
            }
            ParsedLink::ShareCard { api_url } => {
                self.open_share_card(api_url);
            }
            ParsedLink::StatelessPlaylist {
                title,
                artist,
                links,
                tracks,
            } => {
                self.handle_share_card(ShareCardPayload {
                    kind: "playlist".to_owned(),
                    title,
                    artist,
                    links,
                    tracks,
                });
            }
            ParsedLink::TvPair { code } => {
                if self.is_guest() {
                    self.toast_err(nikgob_core::i18n::mesh_in(self.locale()).tv_pair_err_guest_only, None);
                    return;
                }
                self.open_tv_pair_code(code);
            }
            ParsedLink::MeshPair { ticket } => {
                self.open_mesh_pair_ticket(ticket);
            }
        }
    }

    fn open_share_card(&mut self, api_url: String) {
        let loc = self.locale();
        let intent = self.bump_play_intent();
        self.show_open_link_toast(activity_in(loc).link_opening);
        let fast_url = if api_url.contains('?') {
            format!("{api_url}&fast=1")
        } else {
            format!("{api_url}?fast=1")
        };
        let later = self.later_tx.clone();
        self.streaming.rt.spawn(async move {
            let web = nikgob_sources::http::client();
            let card = nikgob_sources::http::get_json::<serde_json::Value>(&web, &fast_url)
                .await
                .ok()
                .and_then(|v| parse_share_card_payload(&v));
            let _ = later.send(Later::new("open share card", move |w| {
                w.drop_open_link_toast();
                if w.play_intent_gen != intent {
                    return;
                }
                if let Some(card) = card {
                    w.handle_share_card(card);
                } else {
                    w.toast_err(activity_in(w.locale()).link_unrecognized, None);
                }
            }));
        });
    }

    fn enabled_share_services(&self) -> Vec<(Service, Arc<dyn StreamService>)> {
        SHARE_SERVICE_ORDER
            .iter()
            .filter_map(|&svc| self.service(svc).map(|s| (svc, s)))
            .collect()
    }

    fn try_open_local_remote(&mut self, remote: &RemoteId, kind: EntityKind) -> bool {
        match kind {
            EntityKind::Track => {
                if let Ok(Some(tid)) = self.lib.track_by_remote(remote) {
                    self.play_tracks(&[tid], Some(0), v::QueueOrigin::Search { service: None });
                    return true;
                }
            }
            EntityKind::Album => {
                if let Ok(Some(rid)) = self.lib.release_by_remote(remote) {
                    self.load_release(rid);
                    self.request_route(v::Route::Release(rid));
                    return true;
                }
            }
            EntityKind::Artist => {
                if let Ok(Some(aid)) = self.lib.artist_by_remote(remote) {
                    self.load_artist(aid);
                    self.request_route(v::Route::Artist(aid));
                    return true;
                }
            }
            EntityKind::Playlist => {
                if let Ok(Some(pl)) = self.lib.playlist_by_remote(remote) {
                    self.load_playlist(pl.playlist_id);
                    self.request_route(v::Route::Playlist(pl.playlist_id));
                    return true;
                }
            }
        }
        false
    }

    fn handle_share_card(&mut self, card: ShareCardPayload) {
        // 1. Check local library across all links on the card regardless of enabled services.
        for (_, url) in &card.links {
            if let Some(ParsedLink::Remote { service, kind, id }) = parse_music_url_with_share_base(url, None)
                && self.try_open_local_remote(&RemoteId::new(service, id), kind)
            {
                return;
            }
        }
        if card.kind == "track"
            && !card.title.is_empty()
            && let Ok(Some(tid)) = self.lib.track_by_name(&card.artist, &card.title)
        {
            self.play_tracks(&[tid], Some(0), v::QueueOrigin::Search { service: None });
            return;
        }

        let enabled_svcs = self.enabled_share_services();
        let enabled_ids: Vec<Service> = enabled_svcs.iter().map(|(s, _)| *s).collect();

        if card.kind == "track" {
            // Instant playback if any linked remote track is already cached in streaming state.
            for (_, url) in &card.links {
                if let Some(ParsedLink::Remote {
                    service,
                    kind: EntityKind::Track,
                    id,
                }) = parse_music_url_with_share_base(url, None)
                {
                    let rid = RemoteId::new(service, id);
                    if self.streaming.known.contains_key(&rid) {
                        self.play_stream_tracks(&[rid], 0, v::QueueOrigin::Search { service: Some(service) });
                        return;
                    }
                }
            }
            self.open_share_card_track(card, enabled_svcs);
            return;
        }

        // For album or playlist cards, prefer a top-level link on an enabled service.
        if let Some(url) = pick_enabled_card_url(&card.links, &enabled_ids) {
            self.open_validated_service_url(&url);
            return;
        }

        // Local playlist (or album whose linked services are disabled): open its full tracklist.
        if !card.tracks.is_empty() {
            self.open_share_card_tracklist(card.tracks, enabled_svcs);
            return;
        }

        if let Some(url) = pick_card_service_url(&card.links, &enabled_ids) {
            self.open_validated_service_url(&url);
        } else {
            self.toast_err(activity_in(self.locale()).link_unrecognized, None);
        }
    }

    /// Opens a service link extracted from an external share card without
    /// re-entering `open_url` (never dispatching `ShareCard`, `StatelessPlaylist`,
    /// `MeshPair`, `TvPair`, or `Local*` deep links).
    fn open_validated_service_url(&mut self, url: &str) {
        let trimmed = url.trim();
        if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
            self.toast_err(activity_in(self.locale()).link_unrecognized, None);
            return;
        }
        match parse_music_url_depth(trimmed, None, 2) {
            Some(ParsedLink::Remote { service, kind, id }) => {
                self.open_remote_link(RemoteId::new(service, id), kind);
            }
            Some(ParsedLink::SoundCloudQuery { query, is_set }) => {
                self.open_soundcloud_query(query, is_set);
            }
            _ => {
                self.toast_err(activity_in(self.locale()).link_unrecognized, None);
            }
        }
    }

    fn open_share_card_track(&mut self, card: ShareCardPayload, enabled_svcs: Vec<(Service, Arc<dyn StreamService>)>) {
        let loc = self.locale();
        let dz_http = if enabled_svcs.iter().any(|(s, _)| *s != Service::Deezer)
            && card.links.iter().any(|(s, _)| *s == Service::Deezer)
        {
            let contact = self.state.read().prefs.metadata_contact.clone();
            self.metadata_http(&contact)
        } else {
            None
        };
        let fallback_service_name = card
            .links
            .first()
            .map(|(s, _)| s.display_name())
            .unwrap_or("music.nikgob");
        let intent = self.bump_play_intent();
        self.show_open_link_toast(activity_in(loc).link_opening);
        let later = self.later_tx.clone();
        self.streaming.rt.spawn(async move {
            let item = ShareCardTrack {
                title: card.title,
                artist: card.artist,
                links: card.links,
            };
            let found = resolve_card_track_async(&item, &enabled_svcs, dz_http.as_ref()).await;
            let _ = later.send(Later::new("open share card track", move |w| {
                w.drop_open_link_toast();
                if w.play_intent_gen != intent {
                    return;
                }
                if let Some(track) = found {
                    let rid = track.id.clone();
                    let svc_origin = Some(rid.service);
                    w.streaming.learn(std::slice::from_ref(&track));
                    w.play_stream_tracks(&[rid], 0, v::QueueOrigin::Search { service: svc_origin });
                } else {
                    let msg = fmt_link_track_failed_in(w.locale(), fallback_service_name);
                    w.toast_err(msg, None);
                }
            }));
        });
    }

    fn open_share_card_tracklist(
        &mut self,
        tracks: Vec<ShareCardTrack>,
        enabled_svcs: Vec<(Service, Arc<dyn StreamService>)>,
    ) {
        enum Slot {
            Local(TrackId),
            Pending(ShareCardTrack),
        }

        let mut slots: Vec<Slot> = Vec::with_capacity(tracks.len());
        let mut pending_count = 0usize;

        for tr in tracks {
            let mut local_tid: Option<TrackId> = None;
            for (_, url) in &tr.links {
                if let Some(ParsedLink::Remote {
                    service,
                    kind: EntityKind::Track,
                    id,
                }) = parse_music_url_with_share_base(url, None)
                {
                    let rid = RemoteId::new(service, id);
                    if let Ok(Some(tid)) = self.lib.track_by_remote(&rid) {
                        local_tid = Some(tid);
                        break;
                    }
                    if let Some(known) = self.streaming.known.get(&rid).cloned()
                        && let Some(&tid) = self.upsert_streams(std::slice::from_ref(&known)).first()
                    {
                        local_tid = Some(tid);
                        break;
                    }
                }
            }
            if local_tid.is_none()
                && !tr.title.is_empty()
                && let Ok(Some(tid)) = self.lib.track_by_name(&tr.artist, &tr.title)
            {
                local_tid = Some(tid);
            }

            if let Some(tid) = local_tid {
                slots.push(Slot::Local(tid));
            } else {
                pending_count += 1;
                slots.push(Slot::Pending(tr));
            }
        }

        if pending_count == 0 || enabled_svcs.is_empty() {
            let ids: Vec<TrackId> = slots
                .into_iter()
                .filter_map(|s| match s {
                    Slot::Local(id) => Some(id),
                    Slot::Pending(_) => None,
                })
                .collect();
            if ids.is_empty() {
                self.toast_err(activity_in(self.locale()).link_unrecognized, None);
            } else {
                self.play_tracks(&ids, Some(0), v::QueueOrigin::Search { service: None });
            }
            return;
        }

        let loc = self.locale();
        let intent = self.bump_play_intent();
        self.show_open_link_toast(activity_in(loc).link_opening);
        let later = self.later_tx.clone();
        self.streaming.rt.spawn(async move {
            enum Resolved {
                Local(TrackId),
                Stream(StreamTrack),
            }
            const MAX_REMOTE_LOOKUPS: usize = 50;
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut lookups = 0usize;
            let mut resolved = Vec::with_capacity(slots.len());

            for slot in slots {
                match slot {
                    Slot::Local(tid) => resolved.push(Resolved::Local(tid)),
                    Slot::Pending(tr) => {
                        if lookups >= MAX_REMOTE_LOOKUPS || Instant::now() >= deadline {
                            continue;
                        }
                        lookups += 1;
                        if let Some(found) = resolve_card_track_async(&tr, &enabled_svcs, None).await {
                            resolved.push(Resolved::Stream(found));
                        }
                    }
                }
            }

            let _ = later.send(Later::new("open share card playlist", move |w| {
                w.drop_open_link_toast();
                if w.play_intent_gen != intent {
                    return;
                }
                let mut ids = Vec::with_capacity(resolved.len());
                for item in resolved {
                    match item {
                        Resolved::Local(tid) => ids.push(tid),
                        Resolved::Stream(track) => {
                            w.streaming.learn(std::slice::from_ref(&track));
                            if let Some(&tid) = w.upsert_streams(std::slice::from_ref(&track)).first() {
                                ids.push(tid);
                            }
                        }
                    }
                }
                if ids.is_empty() {
                    w.toast_err(activity_in(w.locale()).link_unrecognized, None);
                } else {
                    w.play_tracks(&ids, Some(0), v::QueueOrigin::Search { service: None });
                }
            }));
        });
    }

    fn open_remote_link(&mut self, remote: RemoteId, kind: EntityKind) {
        let loc = self.locale();
        // Priority 1: Check local library first for instant local playback/navigation.
        if self.try_open_local_remote(&remote, kind) {
            return;
        }

        // Priority 2: Direct stream page or track resolution.
        match kind {
            EntityKind::Album => {
                let page = v::StreamPage::Album(remote);
                self.load_stream(page.clone());
                self.request_route(v::Route::Stream(page));
            }
            EntityKind::Playlist => {
                let page = v::StreamPage::Playlist(remote);
                self.load_stream(page.clone());
                self.request_route(v::Route::Stream(page));
            }
            EntityKind::Artist => {
                let page = v::StreamPage::Artist(remote);
                self.load_stream(page.clone());
                self.request_route(v::Route::Stream(page));
            }
            EntityKind::Track => {
                if self.streaming.known.contains_key(&remote) {
                    let svc_origin = Some(remote.service);
                    self.play_stream_tracks(&[remote], 0, v::QueueOrigin::Search { service: svc_origin });
                    return;
                }
                let svc = self.service(remote.service);
                let yt = self.service(Service::Youtube);
                let dz_http = if svc.is_none() && remote.service == Service::Deezer {
                    let contact = self.state.read().prefs.metadata_contact.clone();
                    self.metadata_http(&contact)
                } else {
                    None
                };
                let intent = self.bump_play_intent();
                self.show_open_link_toast(activity_in(loc).link_opening);
                let later = self.later_tx.clone();
                self.streaming.rt.spawn(async move {
                    let found: Option<StreamTrack> = if let Some(s) = svc {
                        s.track(&remote.id).await.ok()
                    } else if remote.service == Service::Deezer
                        && let Ok(dz_id) = remote.id.parse::<u64>()
                        && let Some(http) = dz_http
                        && let Ok(dz_track) = Deezer::new(http).track(dz_id).await
                    {
                        // Deezer service disabled: resolve via YouTube Music using Deezer metadata.
                        if let Some(yt_svc) = yt {
                            let artist = dz_track.artist.as_ref().map_or("", |a| a.name.as_str());
                            let q = format!("{artist} {}", dz_track.title);
                            yt_svc
                                .search_kind(&q, SearchKind::Songs)
                                .await
                                .ok()
                                .and_then(|r| r.tracks.into_iter().next())
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    let _ = later.send(Later::new("open url track", move |w| {
                        w.drop_open_link_toast();
                        if w.play_intent_gen != intent {
                            return;
                        }
                        if let Some(track) = found {
                            let rid = track.id.clone();
                            let svc_origin = Some(rid.service);
                            w.streaming.learn(std::slice::from_ref(&track));
                            w.play_stream_tracks(&[rid], 0, v::QueueOrigin::Search { service: svc_origin });
                        } else {
                            let msg = fmt_link_track_failed_in(w.locale(), remote.service.display_name());
                            w.toast_err(msg, None);
                        }
                    }));
                });
            }
        }
    }

    fn open_soundcloud_query(&mut self, query: String, is_set: bool) {
        let loc = self.locale();
        let sc = self.service(Service::Soundcloud);
        let fallback = self.service(Service::Youtube);
        let intent = self.bump_play_intent();
        self.show_open_link_toast(activity_in(loc).link_opening_soundcloud);
        let later = self.later_tx.clone();
        self.streaming.rt.spawn(async move {
            enum Hit {
                Track(StreamTrack),
                Playlist(RemoteId),
            }
            let hit = if let Some(s) = sc {
                if is_set {
                    s.search(&query)
                        .await
                        .ok()
                        .and_then(|r| r.playlists.into_iter().next())
                        .map(|p| Hit::Playlist(p.id))
                } else {
                    s.search_kind(&query, SearchKind::Songs)
                        .await
                        .ok()
                        .and_then(|r| r.tracks.into_iter().next())
                        .map(Hit::Track)
                }
            } else if !is_set && let Some(yt) = fallback {
                yt.search_kind(&query, SearchKind::Songs)
                    .await
                    .ok()
                    .and_then(|r| r.tracks.into_iter().next())
                    .map(Hit::Track)
            } else {
                None
            };
            let _ = later.send(Later::new("open soundcloud url", move |w| {
                w.drop_open_link_toast();
                if w.play_intent_gen != intent {
                    return;
                }
                match hit {
                    Some(Hit::Track(t)) => {
                        let rid = t.id.clone();
                        let svc_origin = Some(rid.service);
                        w.streaming.learn(std::slice::from_ref(&t));
                        w.play_stream_tracks(&[rid], 0, v::QueueOrigin::Search { service: svc_origin });
                    }
                    Some(Hit::Playlist(rid)) => {
                        let page = v::StreamPage::Playlist(rid);
                        w.load_stream(page.clone());
                        w.request_route(v::Route::Stream(page));
                    }
                    None => {
                        w.toast_err(activity_in(w.locale()).link_soundcloud_not_found, None);
                    }
                }
            }));
        });
    }
}

const SHARE_SERVICE_ORDER: [Service; 4] = [
    Service::Spotify,
    Service::Youtube,
    Service::Deezer,
    Service::Soundcloud,
];

const MAX_STATELESS_TOKEN_LEN: usize = 2800;
const MAX_STATELESS_DECOMPRESSED_BYTES: usize = super::share::MAX_STATELESS_DECOMPRESSED_BYTES;
const MAX_STATELESS_TRACKS: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareCardTrack {
    pub title: String,
    pub artist: String,
    pub links: Vec<(Service, String)>,
}

struct ShareCardPayload {
    kind: String,
    title: String,
    artist: String,
    links: Vec<(Service, String)>,
    tracks: Vec<ShareCardTrack>,
}

fn b64url_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn base64url_decode(token: &str) -> Option<Vec<u8>> {
    let trimmed = token.trim().trim_end_matches('=');
    if trimmed.is_empty() || trimmed.len() > MAX_STATELESS_TOKEN_LEN {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let a = b64url_val(bytes[i])?;
        let b = b64url_val(bytes[i + 1])?;
        let c = b64url_val(bytes[i + 2])?;
        let d = b64url_val(bytes[i + 3])?;
        let n = ((a as u32) << 18) | ((b as u32) << 12) | ((c as u32) << 6) | (d as u32);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        i += 4;
    }
    match bytes.len() - i {
        2 => {
            let a = b64url_val(bytes[i])?;
            let b = b64url_val(bytes[i + 1])?;
            let n = ((a as u32) << 18) | ((b as u32) << 12);
            out.push(((n >> 16) & 0xff) as u8);
        }
        3 => {
            let a = b64url_val(bytes[i])?;
            let b = b64url_val(bytes[i + 1])?;
            let c = b64url_val(bytes[i + 2])?;
            let n = ((a as u32) << 18) | ((b as u32) << 12) | ((c as u32) << 6);
            out.push(((n >> 16) & 0xff) as u8);
            out.push(((n >> 8) & 0xff) as u8);
        }
        0 => {}
        _ => return None,
    }
    Some(out)
}

/// Inflates a raw-DEFLATE stream with a hard `max_bytes` decompressed cap to block zip bombs.
fn inflate_raw_bounded(compressed: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    if compressed.is_empty() || compressed.len() > MAX_STATELESS_TOKEN_LEN {
        return None;
    }
    let comp_len = u32::try_from(compressed.len()).ok()?;
    let cd_offset = 31u32.checked_add(comp_len)?;

    let mut zip_buf = Vec::with_capacity(31 + compressed.len() + 47 + 22);
    // Local file header (30 bytes + 1-byte filename "p")
    zip_buf.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    zip_buf.extend_from_slice(&20u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&8u16.to_le_bytes()); // Deflated
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u32.to_le_bytes()); // placeholder CRC-32
    zip_buf.extend_from_slice(&comp_len.to_le_bytes());
    zip_buf.extend_from_slice(&0u32.to_le_bytes());
    zip_buf.extend_from_slice(&1u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.push(b'p');
    // Raw DEFLATE payload
    zip_buf.extend_from_slice(compressed);
    // Central directory header (46 bytes + 1-byte filename "p")
    zip_buf.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    zip_buf.extend_from_slice(&20u16.to_le_bytes());
    zip_buf.extend_from_slice(&20u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&8u16.to_le_bytes()); // Deflated
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u32.to_le_bytes());
    zip_buf.extend_from_slice(&comp_len.to_le_bytes());
    zip_buf.extend_from_slice(&0u32.to_le_bytes());
    zip_buf.extend_from_slice(&1u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u32.to_le_bytes());
    zip_buf.extend_from_slice(&0u32.to_le_bytes());
    zip_buf.push(b'p');
    // End of central directory record (22 bytes)
    zip_buf.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());
    zip_buf.extend_from_slice(&1u16.to_le_bytes());
    zip_buf.extend_from_slice(&1u16.to_le_bytes());
    zip_buf.extend_from_slice(&47u32.to_le_bytes());
    zip_buf.extend_from_slice(&cd_offset.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes());

    let mut archive = zip::ZipArchive::new(Cursor::new(zip_buf)).ok()?;
    let mut entry = archive.by_index(0).ok()?;
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match entry.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if out.len().saturating_add(n) > max_bytes {
                    return None;
                }
                out.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "Invalid checksum" => {
                // Crc32Reader raises "Invalid checksum" only after the underlying raw-DEFLATE
                // decoder returned Ok(0) (clean EOF), because our synthetic header carries crc32=0.
                break;
            }
            Err(_) => return None,
        }
    }
    Some(out)
}

fn clean_stateless_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    let mut count = 0usize;
    for ch in raw.chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped.is_whitespace() {
            if !prev_space && count < max_chars {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
        } else {
            if count >= max_chars {
                break;
            }
            out.push(mapped);
            count += 1;
            prev_space = false;
        }
    }
    out.trim_end().to_owned()
}

fn validate_stateless_service_url(expected: Service, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return None;
    }
    match parse_music_url_depth(trimmed, None, 2)? {
        ParsedLink::Remote { service, .. } if service == expected => Some(trimmed.to_owned()),
        ParsedLink::SoundCloudQuery { .. } if expected == Service::Soundcloud => Some(trimmed.to_owned()),
        _ => None,
    }
}

fn expand_stateless_track_ref(raw: &str) -> Vec<(Service, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Vec::new();
    }
    if let Some(id) = trimmed.strip_prefix("sp:") {
        if (10..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return vec![(Service::Spotify, format!("https://open.spotify.com/track/{id}"))];
        }
        return Vec::new();
    }
    if let Some(id) = trimmed.strip_prefix("yt:") {
        if (8..=16).contains(&id.len())
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return vec![(Service::Youtube, format!("https://music.youtube.com/watch?v={id}"))];
        }
        return Vec::new();
    }
    if let Some(id) = trimmed.strip_prefix("dz:") {
        if (4..=16).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()) {
            return vec![(Service::Deezer, format!("https://www.deezer.com/track/{id}"))];
        }
        return Vec::new();
    }
    if trimmed.starts_with("isrc:") {
        return Vec::new();
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        match parse_music_url_depth(trimmed, None, 2) {
            Some(ParsedLink::Remote {
                service,
                kind: EntityKind::Track,
                ..
            }) => return vec![(service, trimmed.to_owned())],
            Some(ParsedLink::SoundCloudQuery { is_set: false, .. }) => {
                return vec![(Service::Soundcloud, trimmed.to_owned())];
            }
            _ => {}
        }
    }
    Vec::new()
}

fn decode_stateless_playlist_token(token: &str) -> Option<ParsedLink> {
    let compressed = base64url_decode(token)?;
    let inflated = inflate_raw_bounded(&compressed, MAX_STATELESS_DECOMPRESSED_BYTES)?;
    let root: serde_json::Value = serde_json::from_slice(&inflated).ok()?;
    let obj = root.as_object()?;
    if obj.get("v").and_then(|v| v.as_u64()) != Some(1) {
        return None;
    }
    let title = clean_stateless_text(obj.get("n")?.as_str()?, 150);
    if title.is_empty() {
        return None;
    }
    let artist = obj
        .get("a")
        .and_then(|v| v.as_str())
        .map(|s| clean_stateless_text(s, 120))
        .unwrap_or_default();

    let mut links = Vec::new();
    if let Some(l_obj) = obj.get("l").and_then(|v| v.as_object()) {
        const KEYS: [(&str, Service); 8] = [
            ("sp", Service::Spotify),
            ("spotify", Service::Spotify),
            ("yt", Service::Youtube),
            ("youtube_music", Service::Youtube),
            ("dz", Service::Deezer),
            ("deezer", Service::Deezer),
            ("sc", Service::Soundcloud),
            ("soundcloud", Service::Soundcloud),
        ];
        for (key, svc) in KEYS {
            if !links.iter().any(|(s, _)| *s == svc)
                && let Some(raw_url) = l_obj.get(key).and_then(|v| v.as_str())
                && let Some(clean_url) = validate_stateless_service_url(svc, raw_url)
            {
                links.push((svc, clean_url));
            }
        }
    }

    let mut tracks = Vec::new();
    if let Some(arr) = obj.get("t").and_then(|v| v.as_array()) {
        for entry in arr.iter().take(MAX_STATELESS_TRACKS) {
            let Some(row) = entry.as_array() else {
                continue;
            };
            if row.len() < 2 {
                continue;
            }
            let t_artist = row[0]
                .as_str()
                .map(|s| clean_stateless_text(s, 180))
                .unwrap_or_default();
            let t_title = row[1]
                .as_str()
                .map(|s| clean_stateless_text(s, 180))
                .unwrap_or_default();
            if t_title.is_empty() {
                continue;
            }
            let t_links = row
                .get(3)
                .and_then(|v| v.as_str())
                .map(expand_stateless_track_ref)
                .unwrap_or_default();
            tracks.push(ShareCardTrack {
                title: t_title,
                artist: t_artist,
                links: t_links,
            });
        }
    }

    if tracks.is_empty() && links.is_empty() {
        return None;
    }

    Some(ParsedLink::StatelessPlaylist {
        title,
        artist,
        links,
        tracks,
    })
}

fn parse_stateless_playlist_url(query: &str, fragment: &str) -> Option<ParsedLink> {
    if let Some(raw_d) = query_param(query, "d") {
        let decoded = percent_decode(raw_d);
        return decode_stateless_playlist_token(&decoded);
    }
    let frag = fragment.trim();
    if !frag.is_empty() {
        let stripped = frag.strip_prefix("d=").unwrap_or(frag);
        let decoded = percent_decode(stripped);
        return decode_stateless_playlist_token(&decoded);
    }
    None
}

fn parse_card_links(val: Option<&serde_json::Value>) -> Vec<(Service, String)> {
    let Some(obj) = val.and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    const KEYS: [(&str, Service); 4] = [
        ("spotify", Service::Spotify),
        ("youtube_music", Service::Youtube),
        ("deezer", Service::Deezer),
        ("soundcloud", Service::Soundcloud),
    ];
    let mut out = Vec::new();
    for (key, svc) in KEYS {
        if let Some(u) = obj.get(key).and_then(|x| x.as_str())
            && let Some(clean) = validate_stateless_service_url(svc, u)
        {
            out.push((svc, clean));
        }
    }
    out
}

fn parse_share_card_payload(v: &serde_json::Value) -> Option<ShareCardPayload> {
    let card = v.get("card").unwrap_or(v);
    let kind = card.get("kind").and_then(|x| x.as_str()).unwrap_or("").to_owned();
    let title = card.get("title").and_then(|x| x.as_str()).unwrap_or("").trim().to_owned();
    let artist = card.get("artist").and_then(|x| x.as_str()).unwrap_or("").trim().to_owned();
    let links = parse_card_links(card.get("links"));
    let tracks = card
        .get("tracks")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .map(|tr| ShareCardTrack {
                    title: tr.get("title").and_then(|x| x.as_str()).unwrap_or("").trim().to_owned(),
                    artist: tr.get("artist").and_then(|x| x.as_str()).unwrap_or("").trim().to_owned(),
                    links: parse_card_links(tr.get("links")),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if links.is_empty() && tracks.is_empty() && title.is_empty() {
        return None;
    }
    Some(ShareCardPayload {
        kind,
        title,
        artist,
        links,
        tracks,
    })
}

fn pick_enabled_card_url(links: &[(Service, String)], enabled: &[Service]) -> Option<String> {
    for &svc in &SHARE_SERVICE_ORDER {
        if enabled.contains(&svc)
            && let Some((_, url)) = links.iter().find(|(s, _)| *s == svc)
        {
            return Some(url.clone());
        }
    }
    None
}

fn pick_card_service_url(links: &[(Service, String)], enabled: &[Service]) -> Option<String> {
    if let Some(url) = pick_enabled_card_url(links, enabled) {
        return Some(url);
    }
    if enabled.contains(&Service::Youtube) {
        for svc in [Service::Deezer, Service::Soundcloud] {
            if let Some((_, url)) = links.iter().find(|(s, _)| *s == svc) {
                return Some(url.clone());
            }
        }
    }
    links.first().map(|(_, u)| u.clone())
}

async fn resolve_card_track_async(
    item: &ShareCardTrack,
    enabled_svcs: &[(Service, Arc<dyn StreamService>)],
    dz_http: Option<&Http>,
) -> Option<StreamTrack> {
    // 1. Try every linked URL whose service is enabled (falling back to the next link on failure).
    for (svc, client) in enabled_svcs {
        for (link_svc, url) in &item.links {
            if link_svc != svc {
                continue;
            }
            match parse_music_url_with_share_base(url, None) {
                Some(ParsedLink::Remote {
                    service,
                    kind: EntityKind::Track,
                    id,
                }) if service == *svc => {
                    if let Ok(track) = client.track(&id).await {
                        return Some(track);
                    }
                }
                Some(ParsedLink::SoundCloudQuery { query, is_set: false }) if *svc == Service::Soundcloud => {
                    if let Ok(res) = client.search_kind(&query, SearchKind::Songs).await
                        && let Some(track) = res.tracks.into_iter().next()
                    {
                        return Some(track);
                    }
                }
                _ => {}
            }
        }
    }

    // 2. If Deezer is linked but disabled, resolve via Deezer public API -> any enabled service.
    if let Some(http) = dz_http
        && let Some((_, dz_url)) = item.links.iter().find(|(s, _)| *s == Service::Deezer)
        && let Some(ParsedLink::Remote {
            service: Service::Deezer,
            kind: EntityKind::Track,
            id,
        }) = parse_music_url_with_share_base(dz_url, None)
        && let Ok(dz_id) = id.parse::<u64>()
        && let Ok(dz_track) = Deezer::new(http.clone()).track(dz_id).await
    {
        let artist = dz_track.artist.as_ref().map_or("", |a| a.name.as_str());
        let q = format!("{artist} {}", dz_track.title);
        for (_, client) in enabled_svcs {
            if let Ok(res) = client.search_kind(q.trim(), SearchKind::Songs).await
                && let Some(track) = res.tracks.into_iter().next()
            {
                return Some(track);
            }
        }
    }

    // 3. Fallback search by card metadata (`artist title`) across enabled services.
    if !item.title.is_empty() {
        let q = if item.artist.is_empty() {
            item.title.clone()
        } else {
            format!("{} {}", item.artist, item.title)
        };
        for (_, client) in enabled_svcs {
            if let Ok(res) = client.search_kind(&q, SearchKind::Songs).await
                && let Some(track) = res.tracks.into_iter().next()
            {
                return Some(track);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spotify_youtube_deezer_soundcloud_and_nikgob_urls() {
        assert_eq!(
            parse_music_url("https://open.spotify.com/intl-ru/track/4cOdK2wGLETKBW3PvgPWqT?si=abc"),
            Some(ParsedLink::Remote {
                service: Service::Spotify,
                kind: EntityKind::Track,
                id: "4cOdK2wGLETKBW3PvgPWqT".into(),
            })
        );
        assert_eq!(
            parse_music_url("spotify:album:1DFixLWuPkv3KT3TnV35m3"),
            Some(ParsedLink::Remote {
                service: Service::Spotify,
                kind: EntityKind::Album,
                id: "1DFixLWuPkv3KT3TnV35m3".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://music.youtube.com/watch?v=dQw4w9WgXcQ&feature=share"),
            Some(ParsedLink::Remote {
                service: Service::Youtube,
                kind: EntityKind::Track,
                id: "dQw4w9WgXcQ".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://youtu.be/dQw4w9WgXcQ?t=42"),
            Some(ParsedLink::Remote {
                service: Service::Youtube,
                kind: EntityKind::Track,
                id: "dQw4w9WgXcQ".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://music.youtube.com/browse/MPREb_abc123"),
            Some(ParsedLink::Remote {
                service: Service::Youtube,
                kind: EntityKind::Album,
                id: "MPREb_abc123".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://www.deezer.com/ru/album/302127"),
            Some(ParsedLink::Remote {
                service: Service::Deezer,
                kind: EntityKind::Album,
                id: "302127".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://soundcloud.com/daft-punk/get-lucky"),
            Some(ParsedLink::SoundCloudQuery {
                query: "daft punk get lucky".into(),
                is_set: false,
            })
        );
        assert_eq!(
            parse_music_url("nikgob://open?url=https%3A%2F%2Fopen.spotify.com%2Ftrack%2F4cOdK2wGLETKBW3PvgPWqT"),
            Some(ParsedLink::Remote {
                service: Service::Spotify,
                kind: EntityKind::Track,
                id: "4cOdK2wGLETKBW3PvgPWqT".into(),
            })
        );
        let tid = TrackId::new();
        assert_eq!(
            parse_music_url(&format!("nikgob://track/{tid}")),
            Some(ParsedLink::LocalTrack(tid))
        );
        assert_eq!(
            parse_music_url("https://music.nikgob.com/t/BB10fQ7S"),
            Some(ParsedLink::ShareCard {
                api_url: "https://music-api.nikgob.com/api/card/BB10fQ7S".into()
            })
        );
        assert_eq!(
            parse_music_url("https://music.nikgob.com/a/TGMg25eJ"),
            Some(ParsedLink::ShareCard {
                api_url: "https://music-api.nikgob.com/api/card/TGMg25eJ".into()
            })
        );
        assert_eq!(parse_music_url("not a link at all"), None);
    }

    #[test]
    fn parses_extended_spotify_youtube_deezer_share_page_and_rejects_sc_profile_tabs() {
        assert_eq!(
            parse_music_url("https://open.spotify.com/user/alice/playlist/37i9dQZF1DXcBWIGoYBM5M?si=1"),
            Some(ParsedLink::Remote {
                service: Service::Spotify,
                kind: EntityKind::Playlist,
                id: "37i9dQZF1DXcBWIGoYBM5M".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://open.spotify.com/intl-ru/user/alice/playlist/37i9dQZF1DXcBWIGoYBM5M"),
            Some(ParsedLink::Remote {
                service: Service::Spotify,
                kind: EntityKind::Playlist,
                id: "37i9dQZF1DXcBWIGoYBM5M".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://www.youtube.com/shorts/dQw4w9WgXcQ?feature=share"),
            Some(ParsedLink::Remote {
                service: Service::Youtube,
                kind: EntityKind::Track,
                id: "dQw4w9WgXcQ".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://www.deezer.com/en-us/track/3135556"),
            Some(ParsedLink::Remote {
                service: Service::Deezer,
                kind: EntityKind::Track,
                id: "3135556".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://www.deezer.com/pt-br/album/302127"),
            Some(ParsedLink::Remote {
                service: Service::Deezer,
                kind: EntityKind::Album,
                id: "302127".into(),
            })
        );
        // SoundCloud profile tabs must not become fake track search queries.
        for tab in ["likes", "tracks", "albums", "popular-tracks", "reposts", "sets"] {
            assert_eq!(
                parse_music_url(&format!("https://soundcloud.com/daft-punk/{tab}")),
                None,
                "SoundCloud profile tab {tab} must be ignored"
            );
        }
        assert_eq!(
            parse_music_url("https://soundcloud.com/daft-punk/sets/discovery-mix"),
            Some(ParsedLink::SoundCloudQuery {
                query: "daft punk discovery mix".into(),
                is_set: true,
            })
        );
        assert_eq!(
            parse_music_url("https://music.nikgob.com/mzlff/odnopolyarnosti"),
            Some(ParsedLink::ShareCard {
                api_url: "https://music-api.nikgob.com/api/card-by-slug?slug=mzlff/odnopolyarnosti".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://music.nikgob.com/playlist/my-mix"),
            Some(ParsedLink::ShareCard {
                api_url: "https://music-api.nikgob.com/api/card-by-slug?slug=playlist/my-mix".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://music.nikgob.com/track/untitled"),
            Some(ParsedLink::ShareCard {
                api_url: "https://music-api.nikgob.com/api/card-by-slug?slug=track/untitled".into(),
            })
        );
        assert_eq!(
            parse_music_url("https://music.nikgob.com/album/demo-tape"),
            Some(ParsedLink::ShareCard {
                api_url: "https://music-api.nikgob.com/api/card-by-slug?slug=album/demo-tape".into(),
            })
        );
        // Short links with IDs shorter than 6 chars are rejected rather than colliding with slug prefixes.
        assert_eq!(parse_music_url("https://music.nikgob.com/p/x"), None);
        assert_eq!(parse_music_url("https://music.nikgob.com/t/abc"), None);
        // nikgob:// wrapper pointing at music.nikgob.com short link.
        assert_eq!(
            parse_music_url("nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fs%2FsAfDzH0d"),
            Some(ParsedLink::ShareCard {
                api_url: "https://music-api.nikgob.com/api/card/sAfDzH0d".into(),
            })
        );
        // Custom universal share page resolution (including path prefix & canonical slugs).
        assert_eq!(
            parse_music_url_with_share_base(
                "https://share.nikgob.com/?kind=track&sp=https%3A%2F%2Fopen.spotify.com%2Ftrack%2F4cOdK2wGLETKBW3PvgPWqT",
                Some("https://share.nikgob.com/"),
            ),
            Some(ParsedLink::Remote {
                service: Service::Spotify,
                kind: EntityKind::Track,
                id: "4cOdK2wGLETKBW3PvgPWqT".into(),
            })
        );
        assert_eq!(
            parse_music_url_with_share_base(
                "https://share.nikgob.com/music/mzlff/odnopolyarnosti",
                Some("https://share.nikgob.com/music/"),
            ),
            Some(ParsedLink::ShareCard {
                api_url: "https://share.nikgob.com/music/api/card-by-slug?slug=mzlff/odnopolyarnosti".into(),
            })
        );
        assert_eq!(
            parse_music_url_with_share_base(
                "https://share.nikgob.com/music/t/BB10fQ7S",
                Some("https://share.nikgob.com/music/"),
            ),
            Some(ParsedLink::ShareCard {
                api_url: "https://share.nikgob.com/music/api/card/BB10fQ7S".into(),
            })
        );
        assert_eq!(
            parse_music_url_with_share_base(
                "https://evil.example/?sp=https%3A%2F%2Fopen.spotify.com%2Ftrack%2F4cOdK2wGLETKBW3PvgPWqT",
                Some("https://share.nikgob.com/"),
            ),
            None
        );
    }

    #[test]
    fn picks_enabled_service_link_from_share_card() {
        let links = vec![
            (Service::Spotify, "https://open.spotify.com/track/abc123456".into()),
            (Service::Youtube, "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into()),
            (Service::Deezer, "https://www.deezer.com/track/3135556".into()),
        ];
        // When Spotify is disabled and YouTube is enabled, pick YouTube instead of Spotify.
        assert_eq!(
            pick_card_service_url(&links, &[Service::Youtube]).as_deref(),
            Some("https://music.youtube.com/watch?v=dQw4w9WgXcQ")
        );
        // When only Deezer is enabled, pick Deezer.
        assert_eq!(
            pick_card_service_url(&links, &[Service::Deezer]).as_deref(),
            Some("https://www.deezer.com/track/3135556")
        );
        // When only Spotify & Deezer are linked and user only has YouTube, prefer Deezer fallback over Spotify.
        let no_yt = vec![
            (Service::Spotify, "https://open.spotify.com/track/abc123456".into()),
            (Service::Deezer, "https://www.deezer.com/track/3135556".into()),
        ];
        assert_eq!(
            pick_card_service_url(&no_yt, &[Service::Youtube]).as_deref(),
            Some("https://www.deezer.com/track/3135556")
        );
    }

    #[test]
    fn parses_stateless_playlist_query_fragment_and_nikgob_wrapper() {
        let payload = serde_json::json!({
            "v": 1,
            "n": "Night Drive",
            "a": "Nik",
            "l": { "sp": "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M" },
            "t": [
                ["Кино", "Группа крови", 280, "sp:4cOdK2wGLETKBW3PvgPWqT"],
                ["Daft Punk", "Veridis Quo", 345, "yt:dQw4w9WgXcQ"],
                ["Artist", "Deezer Song", 200, "dz:3135556"]
            ]
        });
        let raw = serde_json::to_vec(&payload).unwrap();
        let compressed = crate::streams::share::deflate_raw(&raw).unwrap();
        let token = crate::streams::share::base64url_encode_no_pad(&compressed);

        let expected = ParsedLink::StatelessPlaylist {
            title: "Night Drive".into(),
            artist: "Nik".into(),
            links: vec![(
                Service::Spotify,
                "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M".into(),
            )],
            tracks: vec![
                ShareCardTrack {
                    title: "Группа крови".into(),
                    artist: "Кино".into(),
                    links: vec![(
                        Service::Spotify,
                        "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT".into(),
                    )],
                },
                ShareCardTrack {
                    title: "Veridis Quo".into(),
                    artist: "Daft Punk".into(),
                    links: vec![(
                        Service::Youtube,
                        "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into(),
                    )],
                },
                ShareCardTrack {
                    title: "Deezer Song".into(),
                    artist: "Artist".into(),
                    links: vec![(
                        Service::Deezer,
                        "https://www.deezer.com/track/3135556".into(),
                    )],
                },
            ],
        };

        assert_eq!(
            parse_music_url(&format!("https://music.nikgob.com/pl?d={token}")),
            Some(expected.clone())
        );
        assert_eq!(
            parse_music_url(&format!("https://music.nikgob.com/pl#{token}")),
            Some(expected.clone())
        );
        assert_eq!(
            parse_music_url(&format!("https://music.nikgob.com/pl#d={token}")),
            Some(expected.clone())
        );
        assert_eq!(
            parse_music_url(&format!(
                "nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpl%3Fd%3D{token}"
            )),
            Some(expected.clone())
        );
        assert_eq!(
            parse_music_url(&format!(
                "nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpl%23{token}"
            )),
            Some(expected)
        );
    }

    #[test]
    fn rejects_stateless_playlist_zip_bomb_and_keeps_two_segment_pl_slugs() {
        let bomb_json = format!(r#"{{"v":1,"n":"{}"}}"#, " ".repeat(100 * 1024));
        let compressed = crate::streams::share::deflate_raw(bomb_json.as_bytes()).unwrap();
        let token = crate::streams::share::base64url_encode_no_pad(&compressed);
        assert_eq!(parse_music_url(&format!("https://music.nikgob.com/pl?d={token}")), None);
        assert_eq!(parse_music_url("https://music.nikgob.com/pl?d=!!!invalid!!!"), None);
        assert_eq!(parse_music_url("https://music.nikgob.com/pl"), None);
        assert_eq!(
            parse_music_url("https://music.nikgob.com/pl/legacy-song"),
            Some(ParsedLink::ShareCard {
                api_url: "https://music-api.nikgob.com/api/card-by-slug?slug=pl/legacy-song".into(),
            })
        );
    }

    #[test]
    fn parses_tv_pair_deep_links_and_web_urls() {
        assert_eq!(
            parse_music_url("nikgob://tv-pair?code=482917"),
            Some(ParsedLink::TvPair { code: "482917".into() })
        );
        assert_eq!(
            parse_music_url("nikgob://tv-pair?code=482%20917"),
            Some(ParsedLink::TvPair { code: "482917".into() })
        );
        assert_eq!(
            parse_music_url("nikgob://tv-pair/482-917"),
            Some(ParsedLink::TvPair { code: "482917".into() })
        );
        assert_eq!(
            parse_music_url("https://music.nikgob.com/tv?code=482917"),
            Some(ParsedLink::TvPair { code: "482917".into() })
        );
        assert_eq!(
            parse_music_url("nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Ftv%3Fcode%3D482917"),
            Some(ParsedLink::TvPair { code: "482917".into() })
        );
        assert_eq!(parse_music_url("nikgob://tv-pair?code=12345"), None);
        assert_eq!(parse_music_url("https://music.nikgob.com/tv?code=abcdef"), None);
        assert_eq!(parse_music_url("https://music.nikgob.com/tv"), None);
    }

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

    fn encode_base32_nopad_lower(bytes: &[u8]) -> String {
        const ALPHA: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
        let mut out = String::with_capacity((bytes.len() * 8).div_ceil(5));
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        for &b in bytes {
            acc = (acc << 8) | u32::from(b);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(ALPHA[((acc >> bits) & 0x1f) as usize] as char);
            }
        }
        if bits > 0 {
            out.push(ALPHA[((acc << (5 - bits)) & 0x1f) as usize] as char);
        }
        out
    }

    fn sample_mesh_ticket(expires_ms: i64, v4: Option<[u8; 4]>) -> String {
        let mut b = Vec::new();
        b.push(1u8); // version
        b.extend_from_slice(&[7u8; 32]); // holder pubkey
        b.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]); // invite
        b.extend_from_slice(&[9u8; 16]); // secret
        b.extend_from_slice(&expires_ms.to_be_bytes());
        if let Some(ip) = v4 {
            b.push(1u8);
            b.push(4u8);
            b.extend_from_slice(&ip);
            b.extend_from_slice(&47220u16.to_be_bytes());
        } else {
            b.push(0u8);
        }
        format!("nkm1{}", encode_base32_nopad_lower(&b))
    }

    fn sample_join_ticket(expires_ms: i64, name: &str) -> String {
        let mut b = vec![1];
        b.extend_from_slice(&[
            0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64, 0x07, 0x3a,
            0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68, 0xf7, 0x07, 0x51, 0x1a,
        ]);
        b.extend_from_slice(b"012345");
        b.extend_from_slice(&expires_ms.to_be_bytes());
        b.extend_from_slice(&[1, 4, 192, 168, 1, 42]);
        b.extend_from_slice(&47220u16.to_be_bytes());
        b.push(name.len() as u8);
        b.extend_from_slice(name.as_bytes());
        format!("nkj1{}", encode_base32_nopad_lower(&b))
    }

    #[test]
    fn join_me_links_accept_both_address_families_and_reject_malformed_names() {
        let ticket = sample_join_ticket(4_102_444_800_000, "Кухня");
        assert_eq!(ticket, "nkj1ahlvvgabqkyqvn6vjp7nhslea45a5yls6pnkmizfv4bbu2hxa5irumbrgiztiniaaab3wlgd3aaacbgavaasvodublijvumd2gc5bporr4");
        let upper = ticket.to_ascii_uppercase();
        let info = inspect_mesh_ticket(&ticket).unwrap();
        assert_eq!(info.kind, v::MeshPendingKind::AdmitDevice);
        assert_eq!(info.host_hint.as_deref(), Some("192.168.1.42"));
        assert_eq!(info.device_name.as_deref(), Some("Кухня"));
        assert_eq!(info.expires_ms, 4_102_444_800_000);
        for input in [
            ticket.clone(),
            format!(" {}\n{} ", &upper[..16], &upper[16..]),
            format!("nikgob://pair?t={ticket}"),
            format!("nikgob://pair/{ticket}"),
            format!("nikgob://pair#{ticket}"),
            format!("nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23{ticket}"),
            format!("https://music.nikgob.com/pair#{ticket}"),
            format!("https://music.nikgob.com/pair#t={ticket}"),
            format!("https://music.nikgob.com/pair?t={ticket}"),
        ] {
            assert_eq!(parse_music_url(&input), Some(ParsedLink::MeshPair { ticket: ticket.clone() }));
        }
        let raw = decode_base32_nopad(&ticket[4..]).unwrap();
        let inspect = |b: &[u8]| inspect_mesh_ticket(&format!("nkj1{}", encode_base32_nopad_lower(b)));
        let mut v6 = raw[..48].to_vec();
        v6.push(6);
        v6.extend_from_slice(&"fd00::7".parse::<std::net::Ipv6Addr>().unwrap().octets());
        v6.extend_from_slice(&[0x12, 0x34, 0]);
        let ipv6 = inspect(&v6).unwrap();
        assert_eq!(ipv6.host_hint.as_deref(), Some("fd00::7"));
        assert_eq!(ipv6.device_name, None);
        for (index, bad) in [(0, 2), (33, b'x'), (47, 9), (48, 5), (55, 0), (56, 0xff)] {
            let mut b = raw.clone();
            b[index] = bad;
            assert!(inspect(&b).is_none());
        }
        assert!(inspect(&raw[..raw.len() - 1]).is_none());
        assert!(inspect_mesh_ticket(&sample_join_ticket(0, "a\nb")).is_none());
        assert!(inspect_mesh_ticket(&sample_join_ticket(0, &"a".repeat(64))).is_none());
        assert!(parse_music_url(&format!("https://music.nikgob.com@evil.example/pair#{ticket}")).is_none());
    }

    #[test]
    fn parses_mesh_pair_deep_links_and_rejects_malformed_tickets() {
        let ticket = sample_mesh_ticket(4_102_444_800_000, Some([192, 168, 1, 42]));
        let upper = ticket.to_ascii_uppercase();
        let expected = Some(ParsedLink::MeshPair { ticket: ticket.clone() });

        assert_eq!(parse_music_url(&format!("https://music.nikgob.com/pair#{ticket}")), expected);
        assert_eq!(parse_music_url(&format!("https://music.nikgob.com/pair#{upper}")), expected);
        assert_eq!(parse_music_url(&format!("https://music.nikgob.com/pair#t={ticket}")), expected);
        assert_eq!(parse_music_url(&format!("https://music.nikgob.com/pair?t={ticket}")), expected);
        assert_eq!(parse_music_url(&format!("nikgob://pair?t={ticket}")), expected);
        assert_eq!(parse_music_url(&format!("nikgob://pair/{ticket}")), expected);
        assert_eq!(parse_music_url(&format!("nikgob://pair#{ticket}")), expected);
        assert_eq!(
            parse_music_url(&format!("nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23{ticket}")),
            expected
        );

        assert_eq!(parse_music_url(&ticket), expected);
        let info = inspect_mesh_ticket(&ticket).expect("valid ticket");
        assert_eq!(info.kind, v::MeshPendingKind::Invite);
        assert_eq!(info.device_name, None);
        assert_eq!(info.host_hint.as_deref(), Some("192.168.1.42"));
        assert_eq!(info.expires_ms, 4_102_444_800_000);

        // Malformed / truncated / wrong version / garbage are rejected.
        assert_eq!(parse_music_url("https://music.nikgob.com/pair#notaticket"), None);
        assert_eq!(parse_music_url("https://music.nikgob.com/pair"), None);
        assert_eq!(parse_music_url("nikgob://pair?t=nkm1abc"), None);
        assert_eq!(parse_music_url(&format!("https://music.nikgob.com/pair#{}aa", ticket)), None);
        assert_eq!(parse_music_url(&format!("https://music.nikgob.com/pair#{}", &ticket[..ticket.len() - 4])), None);
        // Wrong version byte (v2) rejected.
        let mut raw = decode_base32_nopad(&ticket[4..]).unwrap();
        raw[0] = 2;
        let v2 = format!("nkm1{}", encode_base32_nopad_lower(&raw));
        assert_eq!(parse_music_url(&format!("https://music.nikgob.com/pair#{v2}")), None);

        // Userinfo (`@`) and backslash authority spoofing must be rejected across all link types.
        assert_eq!(
            parse_music_url(&format!("https://music.nikgob.com:443@evil.example/pair#{ticket}")),
            None
        );
        assert_eq!(
            parse_music_url(&format!("https://music.nikgob.com@evil.example/pair#{ticket}")),
            None
        );
        assert_eq!(
            parse_music_url(&format!("https://music.nikgob.com\\@evil.example/pair#{ticket}")),
            None
        );
        assert_eq!(
            parse_music_url("https://music.nikgob.com:443@evil.example/tv?code=482917"),
            None
        );
        assert_eq!(
            parse_music_url("https://open.spotify.com:443@evil.example/track/4cOdK2wGLETKBW3PvgPWqT"),
            None
        );
    }

    #[test]
    fn open_url_stores_pending_mesh_join_without_auto_joining_and_rejects_expired() {
        let dir = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let state = Arc::new(parking_lot::RwLock::new(v::ViewState::default()));
        let (internal_tx, _internal_rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new(
            crate::RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: dir.path().to_path_buf(),
                prefs: v::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(crate::NullPlayback),
            state.clone(),
            Arc::new(|| {}),
            internal_tx,
        );
        let mesh_cmds = Arc::new(parking_lot::Mutex::new(Vec::<v::Command>::new()));
        let mesh_cmds_ref = mesh_cmds.clone();
        w.mesh.link = Some(Arc::new(move |c| mesh_cmds_ref.lock().push(c)));

        // Expired ticket must NOT populate pending_mesh_join and must show an error toast.
        let expired = sample_mesh_ticket(1_000, Some([10, 0, 0, 5]));
        w.open_url(format!("https://music.nikgob.com/pair#{expired}"));
        assert!(state.read().pending_mesh_join.is_none());
        assert!(mesh_cmds.lock().is_empty());
        assert!(!state.read().toasts.is_empty());

        // Valid future ticket sets pending_mesh_join with host_hint and NEVER auto-joins.
        let future = nikgob_library::now_ms() + 600_000;
        let valid = sample_mesh_ticket(future, Some([192, 168, 0, 77]));
        w.open_url(format!("https://music.nikgob.com/pair#{valid}"));
        let pending = state.read().pending_mesh_join.clone().expect("pending_mesh_join set");
        assert_eq!(pending.ticket, valid);
        assert_eq!(pending.kind, v::MeshPendingKind::Invite);
        assert_eq!(pending.device_name, None);
        assert_eq!(pending.host_hint.as_deref(), Some("192.168.0.77"));
        assert_eq!(pending.seq, 1);
        assert!(mesh_cmds.lock().is_empty(), "must never auto-join silently");

        // Stale seq must NOT dismiss the pending join; matching seq dismisses it.
        let seq = state.read().pending_mesh_join.as_ref().unwrap().seq;
        w.command(v::Command::ClearPendingMeshJoin { seq: seq.wrapping_add(1) });
        assert!(state.read().pending_mesh_join.is_some());
        w.command(v::Command::ClearPendingMeshJoin { seq });
        assert!(state.read().pending_mesh_join.is_none());

        w.open_url(sample_join_ticket(1_000, "PC"));
        assert!(state.read().pending_mesh_join.is_none());
        let join = sample_join_ticket(future, "Кухня");
        w.open_url(format!("nikgob://pair?t={join}"));
        let pending = state.read().pending_mesh_join.clone().unwrap();
        assert_eq!(pending.ticket, join);
        assert_eq!(pending.kind, v::MeshPendingKind::AdmitDevice);
        assert_eq!(pending.device_name.as_deref(), Some("Кухня"));
        assert_eq!(pending.host_hint.as_deref(), Some("192.168.1.42"));
        assert_eq!(pending.seq, 2);
        assert!(mesh_cmds.lock().is_empty());
    }

    #[test]
    fn share_card_links_reject_deep_link_injection_and_guest_blocks_liked_and_tv_pair() {
        let malicious = serde_json::json!({
            "kind": "album",
            "title": "Trap",
            "artist": "Evil",
            "links": {
                "spotify": "nikgob://pair?t=nkm1abc",
                "youtube_music": "nikgob://tv-pair?code=482917",
                "deezer": "https://music.nikgob.com/t/BB10fQ7S",
                "soundcloud": "nikgob://playlist/00000000-0000-0000-0000-000000000000"
            }
        });
        let card = parse_share_card_payload(&malicious).unwrap();
        assert!(card.links.is_empty(), "all injected non-service card links must be stripped");

        let valid = serde_json::json!({
            "kind": "album",
            "title": "Discovery",
            "artist": "Daft Punk",
            "links": {
                "spotify": "https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc",
                "deezer": "https://open.spotify.com/album/wrong-service"
            }
        });
        let card = parse_share_card_payload(&valid).unwrap();
        assert_eq!(
            card.links,
            vec![(Service::Spotify, "https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc".into())]
        );

        let dir = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let state = Arc::new(parking_lot::RwLock::new(v::ViewState::default()));
        {
            let mut st = state.write();
            st.mesh.paired = true;
            st.mesh.my_scope = v::MeshScope::Guest;
            st.mesh.this.scope = v::MeshScope::Guest;
        }
        let (internal_tx, _internal_rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new(
            crate::RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: dir.path().to_path_buf(),
                prefs: v::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(crate::NullPlayback),
            state.clone(),
            Arc::new(|| {}),
            internal_tx,
        );
        // Guest cannot open nikgob://playlist/liked or nikgob://tv-pair.
        w.open_url(format!("nikgob://playlist/{}", v::LIKED_PLAYLIST));
        assert!(state.read().open_route.is_none());
        assert!(state.read().playlist.is_none());

        w.open_url("nikgob://tv-pair?code=482917".into());
        assert!(state.read().pending_tv_pair_code.is_none());
        assert!(!state.read().toasts.is_empty());
    }
}
