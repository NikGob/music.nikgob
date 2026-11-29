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

use nikgob_core::i18n::activity::{activity_in, fmt_link_track_failed_in};
use nikgob_core::model::{ArtistId, PlaylistId, ReleaseId, TrackId};
use nikgob_core::streaming::{EntityKind, RemoteId, SearchKind, Service, StreamTrack};
use nikgob_metadata::{Deezer, Http, MetadataConfig};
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

fn split_host_and_path(without_scheme: &str) -> (String, &str) {
    let (host_port, rest) = match without_scheme.find('/') {
        Some(idx) => (&without_scheme[..idx], &without_scheme[idx + 1..]),
        None => (without_scheme, ""),
    };
    let host = host_port.split(':').next().unwrap_or(host_port).to_ascii_lowercase();
    (host, rest)
}

fn matches_share_base(host: &str, path_only: &str, share_base: &str) -> bool {
    let Some(base_rest) = strip_http_scheme(share_base.trim()) else {
        return false;
    };
    let (base_host, base_path_and_q) = split_host_and_path(base_rest);
    if host != base_host {
        return false;
    }
    let base_path = base_path_and_q
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('/');
    base_path.is_empty()
        || path_only == base_path
        || path_only
            .strip_prefix(base_path)
            .is_some_and(|rest| rest.starts_with('/'))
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

    // 1. Custom `nikgob://` scheme.
    if let Some(rest) = strip_prefix_ci(clean, "nikgob://") {
        let (path_part, query_part) = rest.split_once('?').unwrap_or((rest, ""));
        let path_part = path_part.split('#').next().unwrap_or(path_part).trim_matches('/');
        let segs: Vec<&str> = path_part.split('/').filter(|s| !s.is_empty()).collect();
        if matches!(segs.first().copied(), Some("open") | None)
            && let Some(inner) = query_param(query_part, "url")
        {
            let decoded = percent_decode(inner);
            return parse_music_url_depth(&decoded, share_base, depth + 1);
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
    let (host, path_and_query) = split_host_and_path(without_scheme);
    let (path_only, query) = path_and_query.split_once('?').unwrap_or((path_and_query, ""));
    let query = query.split('#').next().unwrap_or(query);
    let path_only = path_only.split('#').next().unwrap_or(path_only).trim_matches('/');
    let segs: Vec<&str> = path_only.split('/').filter(|s| !s.is_empty()).collect();

    // Custom universal share page (`metadata.share_page_url`).
    if let Some(base) = share_base.filter(|b| !b.trim().is_empty())
        && matches_share_base(&host, path_only, base)
    {
        for key in ["url", "sp", "yt", "dz", "sc"] {
            if let Some(raw_target) = query_param(query, key) {
                let decoded = percent_decode(raw_target);
                if let Some(parsed) = parse_music_url_depth(&decoded, None, depth + 1) {
                    return Some(parsed);
                }
            }
        }
        return None;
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
        }
    }

    fn open_remote_link(&mut self, remote: RemoteId, kind: EntityKind) {
        let loc = self.locale();
        // Priority 1: Check local library first for instant local playback/navigation.
        match kind {
            EntityKind::Track => {
                if let Ok(Some(tid)) = self.lib.track_by_remote(&remote) {
                    self.play_tracks(&[tid], Some(0), v::QueueOrigin::Search { service: None });
                    return;
                }
            }
            EntityKind::Album => {
                if let Ok(Some(rid)) = self.lib.release_by_remote(&remote) {
                    self.load_release(rid);
                    self.request_route(v::Route::Release(rid));
                    return;
                }
            }
            EntityKind::Artist => {
                if let Ok(Some(aid)) = self.lib.artist_by_remote(&remote) {
                    self.load_artist(aid);
                    self.request_route(v::Route::Artist(aid));
                    return;
                }
            }
            EntityKind::Playlist => {
                if let Ok(Some(pl)) = self.lib.playlist_by_remote(&remote) {
                    self.load_playlist(pl.playlist_id);
                    self.request_route(v::Route::Playlist(pl.playlist_id));
                    return;
                }
            }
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
                let contact = self.state.read().prefs.metadata_contact.clone();
                let intent = self.bump_play_intent();
                self.toast_work(activity_in(loc).link_opening, None);
                let later = self.later_tx.clone();
                self.streaming.rt.spawn(async move {
                    let found: Option<StreamTrack> = if let Some(s) = svc {
                        s.track(&remote.id).await.ok()
                    } else if remote.service == Service::Deezer
                        && let Ok(dz_id) = remote.id.parse::<u64>()
                        && let Ok(http) = Http::new(&MetadataConfig::new(contact))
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
        self.toast_work(activity_in(loc).link_opening_soundcloud, None);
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
        // Custom universal share page resolution.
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
                "https://evil.example/?sp=https%3A%2F%2Fopen.spotify.com%2Ftrack%2F4cOdK2wGLETKBW3PvgPWqT",
                Some("https://share.nikgob.com/"),
            ),
            None
        );
    }
}
