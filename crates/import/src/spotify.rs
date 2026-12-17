//! Spotify library & data-export import: liked tracks, playlists, saved albums,
//! and followed artists from either an authenticated Spotify account or a
//! Spotify Account Data export (`YourLibrary.json`, `Follow.json`, `Playlist*.json`).
//!
//! Everything here is idempotent: running an import again matches existing
//! library rows by Spotify external id or normalized name, never duplicates
//! likes or playlists, and never re-likes items the user explicitly unliked.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use nikgob_core::model::{Artist, ArtistCredit, ArtistId, LikeTarget, Release, ReleaseId};
use nikgob_core::streaming::{
    AlbumRef, ArtistRef, EntityKind, PlaylistSyncMode, RemoteId, Service, StreamAlbum,
    StreamArtist, StreamPlaylist, StreamTrack,
};
use nikgob_library::{Library, LibraryError, PlaylistRemote, fold, now_ms};
use serde_json::Value;

/// A track parsed from a Spotify export (`YourLibrary.json` or `Playlist*.json`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpotifyTrackEntry {
    pub id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
}

/// A saved album parsed from `YourLibrary.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpotifyAlbumEntry {
    pub id: Option<String>,
    pub title: String,
    pub artist: String,
}

/// A followed artist parsed from `YourLibrary.json` or `Follow.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpotifyArtistEntry {
    pub id: Option<String>,
    pub name: String,
}

/// A playlist parsed from `Playlist*.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpotifyPlaylistEntry {
    pub id: Option<String>,
    pub name: String,
    pub tracks: Vec<SpotifyTrackEntry>,
}

/// Combined contents of a Spotify Account Data export.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpotifyLibraryExport {
    pub tracks: Vec<SpotifyTrackEntry>,
    pub albums: Vec<SpotifyAlbumEntry>,
    pub artists: Vec<SpotifyArtistEntry>,
    pub playlists: Vec<SpotifyPlaylistEntry>,
}

impl SpotifyLibraryExport {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
            && self.albums.is_empty()
            && self.artists.is_empty()
            && self.playlists.is_empty()
    }
}

/// Counts of items seen vs newly added when importing into a [`Library`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpotifyImportReport {
    pub tracks: usize,
    pub new_tracks_liked: usize,
    pub albums: usize,
    pub new_albums_liked: usize,
    pub artists: usize,
    pub new_artists_followed: usize,
    pub playlists: usize,
    pub new_playlists: usize,
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Extracts the base-62 Spotify id from `spotify:<kind>:<id>`, legacy
/// `spotify:user:<user>:playlist:<id>`, or `https://open.spotify.com/<kind>/<id>`.
pub fn parse_spotify_uri(raw: &str, expected_kind: &str) -> Option<String> {
    let s = raw.trim();
    let uri_prefix = format!("spotify:{expected_kind}:");
    if let Some(rest) = s.strip_prefix(&uri_prefix) {
        let id = rest.split(['?', '#', ':']).next()?.trim();
        return (!id.is_empty()).then(|| id.to_owned());
    }
    if expected_kind == "playlist"
        && let Some(rest) = s.strip_prefix("spotify:user:")
        && let Some((_, tail)) = rest.split_once(":playlist:")
    {
        let id = tail.split(['?', '#', ':']).next()?.trim();
        return (!id.is_empty()).then(|| id.to_owned());
    }
    if let Some(rest) = s
        .strip_prefix("https://open.spotify.com/")
        .or_else(|| s.strip_prefix("http://open.spotify.com/"))
        .or_else(|| s.strip_prefix("https://play.spotify.com/"))
        .or_else(|| s.strip_prefix("http://play.spotify.com/"))
    {
        // Strip optional locale segment like `intl-ru/`.
        let rest = if let Some((first, tail)) = rest.split_once('/')
            && first.starts_with("intl-")
        {
            tail
        } else {
            rest
        };
        // Strip optional legacy `user/<username>/` prefix for playlist URLs.
        let rest = if expected_kind == "playlist"
            && let Some(after_user) = rest.strip_prefix("user/")
            && let Some((_, tail)) = after_user.split_once('/')
        {
            tail
        } else {
            rest
        };
        let web_prefix = format!("{expected_kind}/");
        if let Some(tail) = rest.strip_prefix(&web_prefix) {
            let id = tail.split(['?', '#', '/']).next()?.trim();
            return (!id.is_empty()).then(|| id.to_owned());
        }
    }
    None
}

/// Parses Spotify Account Data `YourLibrary.json` (`tracks[]`, `albums[]`, `artists[]`).
pub fn parse_your_library(json: &Value) -> SpotifyLibraryExport {
    let mut out = SpotifyLibraryExport::default();
    if let Some(tracks) = json.get("tracks").and_then(Value::as_array) {
        let mut seen_ids = HashSet::new();
        let mut seen_named = HashSet::new();
        for t in tracks {
            let Some(title) = str_of(t, "track") else { continue };
            let artist = str_of(t, "artist").unwrap_or_default();
            let album = str_of(t, "album").map(str::to_owned);
            let id = str_of(t, "uri").and_then(|u| parse_spotify_uri(u, "track"));
            let unique = match &id {
                Some(id) => seen_ids.insert(id.clone()),
                None => seen_named.insert((fold(artist), fold(title))),
            };
            if unique {
                out.tracks.push(SpotifyTrackEntry {
                    id,
                    title: title.to_owned(),
                    artist: artist.to_owned(),
                    album,
                });
            }
        }
    }
    if let Some(albums) = json.get("albums").and_then(Value::as_array) {
        let mut seen_ids = HashSet::new();
        let mut seen_named = HashSet::new();
        for a in albums {
            let Some(title) = str_of(a, "album") else { continue };
            let artist = str_of(a, "artist").unwrap_or_default();
            let id = str_of(a, "uri").and_then(|u| parse_spotify_uri(u, "album"));
            let unique = match &id {
                Some(id) => seen_ids.insert(id.clone()),
                None => seen_named.insert((fold(artist), fold(title))),
            };
            if unique {
                out.albums.push(SpotifyAlbumEntry {
                    id,
                    title: title.to_owned(),
                    artist: artist.to_owned(),
                });
            }
        }
    }
    if let Some(artists) = json.get("artists").and_then(Value::as_array) {
        let mut seen_ids = HashSet::new();
        let mut seen_named = HashSet::new();
        for ar in artists {
            let Some(name) = str_of(ar, "name") else { continue };
            let id = str_of(ar, "uri").and_then(|u| parse_spotify_uri(u, "artist"));
            let unique = match &id {
                Some(id) => seen_ids.insert(id.clone()),
                None => seen_named.insert(fold(name)),
            };
            if unique {
                out.artists.push(SpotifyArtistEntry {
                    id,
                    name: name.to_owned(),
                });
            }
        }
    }
    out
}

/// Parses Spotify Account Data `Follow.json` (`userIsFollowing` or `artists`).
pub fn parse_follow_json(json: &Value) -> Vec<SpotifyArtistEntry> {
    let mut out: Vec<SpotifyArtistEntry> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for key in ["userIsFollowing", "artists"] {
        let Some(arr) = json.get(key).and_then(Value::as_array) else { continue };
        for entry in arr {
            let parsed = match entry {
                Value::String(name) => {
                    let trimmed = name.trim();
                    (!trimmed.is_empty()).then(|| SpotifyArtistEntry {
                        id: None,
                        name: trimmed.to_owned(),
                    })
                }
                Value::Object(_) => str_of(entry, "name").map(|name| SpotifyArtistEntry {
                    id: str_of(entry, "uri").and_then(|u| parse_spotify_uri(u, "artist")),
                    name: name.to_owned(),
                }),
                _ => None,
            };
            if let Some(artist) = parsed {
                let k = fold(&artist.name);
                if let Some(&idx) = index.get(&k) {
                    if out[idx].id.is_none() && artist.id.is_some() {
                        out[idx].id = artist.id;
                    }
                } else {
                    index.insert(k, out.len());
                    out.push(artist);
                }
            }
        }
    }
    out
}

/// Parses Spotify Account Data `Playlist*.json`.
pub fn parse_playlists_json(json: &Value) -> Vec<SpotifyPlaylistEntry> {
    let Some(list) = json.get("playlists").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|p| {
            let name = str_of(p, "name")?;
            let id = str_of(p, "uri").and_then(|u| parse_spotify_uri(u, "playlist"));
            let mut seen_ids = HashSet::new();
            let mut seen_named = HashSet::new();
            let mut tracks = Vec::new();
            for item in p.get("items").and_then(Value::as_array).into_iter().flatten() {
                let Some(t) = item.get("track").filter(|t| t.is_object()) else {
                    continue;
                };
                let Some(title) = str_of(t, "trackName").or_else(|| str_of(t, "name")) else {
                    continue;
                };
                let artist = str_of(t, "artistName")
                    .or_else(|| str_of(t, "artist"))
                    .unwrap_or_default();
                let album = str_of(t, "albumName")
                    .or_else(|| str_of(t, "album"))
                    .map(str::to_owned);
                let tid = str_of(t, "trackUri")
                    .or_else(|| str_of(t, "uri"))
                    .and_then(|u| parse_spotify_uri(u, "track"));
                let unique = match &tid {
                    Some(id) => seen_ids.insert(id.clone()),
                    None => seen_named.insert((fold(artist), fold(title))),
                };
                if unique {
                    tracks.push(SpotifyTrackEntry {
                        id: tid,
                        title: title.to_owned(),
                        artist: artist.to_owned(),
                        album,
                    });
                }
            }
            (!tracks.is_empty()).then(|| SpotifyPlaylistEntry {
                id,
                name: name.to_owned(),
                tracks,
            })
        })
        .collect()
}

/// Scans a Spotify Account Data directory (`YourLibrary.json`, `Follow.json`,
/// `Playlist*.json`) and returns merged, deduplicated library data.
pub fn read_spotify_export_dir(dir: &Path) -> Result<SpotifyLibraryExport, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut paths: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();

    let mut merged = SpotifyLibraryExport::default();
    let mut artist_index: HashMap<String, usize> = HashMap::new();
    let mut add_artist = |a: SpotifyArtistEntry, out: &mut Vec<SpotifyArtistEntry>| {
        let key = fold(&a.name);
        if let Some(&idx) = artist_index.get(&key) {
            if out[idx].id.is_none() && a.id.is_some() {
                out[idx].id = a.id;
            }
        } else {
            let idx = out.len();
            artist_index.insert(key, idx);
            out.push(a);
        }
    };

    for path in paths {
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if !lower.ends_with(".json") {
            continue;
        }
        let is_library = lower == "yourlibrary.json";
        let is_follow = lower == "follow.json";
        let is_playlist = lower.starts_with("playlist");
        if !is_library && !is_follow && !is_playlist {
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let trimmed = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        let json: Value = serde_json::from_slice(trimmed)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if is_library {
            let parsed = parse_your_library(&json);
            merged.tracks.extend(parsed.tracks);
            merged.albums.extend(parsed.albums);
            for a in parsed.artists {
                add_artist(a, &mut merged.artists);
            }
        } else if is_follow {
            for a in parse_follow_json(&json) {
                add_artist(a, &mut merged.artists);
            }
        } else if is_playlist {
            merged.playlists.extend(parse_playlists_json(&json));
        }
    }
    Ok(merged)
}

fn find_or_create_artist(
    lib: &Library,
    name_index: &mut HashMap<String, ArtistId>,
    remote_id: Option<&str>,
    name: &str,
    image_url: Option<&str>,
) -> Result<ArtistId, LibraryError> {
    let trimmed = name.trim();
    if let Some(rid) = remote_id
        && let Some(existing) = lib.artist_by_remote(&RemoteId::new(Service::Spotify, rid))?
    {
        return Ok(existing);
    }
    let key = fold(trimmed);
    if let Some(&existing) = name_index.get(&key) {
        if let Some(rid) = remote_id {
            lib.set_external_id(
                EntityKind::Artist,
                &RemoteId::new(Service::Spotify, rid),
                *existing.as_uuid(),
            )?;
        }
        return Ok(existing);
    }
    let mut artist = Artist::new(trimmed);
    if let Some(img) = image_url.filter(|s| !s.is_empty()) {
        artist.images.push(img.to_owned());
    }
    let stored = lib.upsert_artist(&artist)?;
    name_index.insert(key, stored.id);
    if let Some(rid) = remote_id {
        lib.set_external_id(
            EntityKind::Artist,
            &RemoteId::new(Service::Spotify, rid),
            *stored.id.as_uuid(),
        )?;
    }
    Ok(stored.id)
}

fn artist_name_index(lib: &Library) -> Result<HashMap<String, ArtistId>, LibraryError> {
    Ok(lib
        .artists_with_deleted(0, u32::MAX, nikgob_library::ArtistSort::asc(nikgob_library::ArtistSortKey::Name))?
        .into_iter()
        .map(|row| (fold(&row.artist.name), row.artist.id))
        .collect())
}

/// Imports followed Spotify artists (from API or export) as liked library
/// artists without re-liking any the user explicitly unliked.
pub fn import_followed_artists(
    lib: &Library,
    artists: &[StreamArtist],
) -> Result<usize, LibraryError> {
    if artists.is_empty() {
        return Ok(0);
    }
    let mut names = artist_name_index(lib)?;
    let mut newly_liked = 0;
    for ar in artists {
        if ar.name.trim().is_empty() {
            continue;
        }
        let remote = (!ar.id.id.is_empty()).then_some(ar.id.id.as_str());
        let id = find_or_create_artist(lib, &mut names, remote, &ar.name, ar.image_url.as_deref())?;
        if lib.like_state(LikeTarget::Artist(id))?.is_none() {
            lib.like(LikeTarget::Artist(id))?;
            newly_liked += 1;
        }
    }
    Ok(newly_liked)
}

/// Imports saved Spotify albums (from API or export) as liked library releases
/// (and links their Spotify album id). Never re-likes releases the user
/// explicitly unliked.
pub fn import_saved_albums(
    lib: &Library,
    albums: &[StreamAlbum],
) -> Result<usize, LibraryError> {
    if albums.is_empty() {
        return Ok(0);
    }
    let mut names = artist_name_index(lib)?;
    let mut newly_liked = 0;
    for al in albums {
        if al.title.trim().is_empty() {
            continue;
        }
        let remote_id = (!al.id.id.is_empty()).then_some(al.id.id.as_str());
        let release_id = find_or_create_album(lib, &mut names, remote_id, al)?;
        if lib.like_state(LikeTarget::Release(release_id))?.is_none() {
            lib.like(LikeTarget::Release(release_id))?;
            newly_liked += 1;
        }
    }
    Ok(newly_liked)
}

fn find_or_create_album(
    lib: &Library,
    names: &mut HashMap<String, ArtistId>,
    remote_id: Option<&str>,
    al: &StreamAlbum,
) -> Result<ReleaseId, LibraryError> {
    if let Some(rid) = remote_id
        && let Some(existing) = lib.release_by_remote(&RemoteId::new(Service::Spotify, rid))?
    {
        return Ok(existing);
    }
    let primary_artist = al
        .artists
        .first()
        .map(|a| a.name.as_str())
        .unwrap_or_default();
    let import_key = format!("spotify:album:{}:{}", fold(primary_artist), fold(&al.title));
    if remote_id.is_none()
        && let Some(u) = lib.import_key(EntityKind::Album, &import_key)?
    {
        return Ok(ReleaseId::from_uuid(u));
    }
    if !primary_artist.is_empty()
        && let Some(existing) = lib.find_release_named(&al.title, primary_artist)?
    {
        if let Some(rid) = remote_id {
            lib.set_external_id(
                EntityKind::Album,
                &RemoteId::new(Service::Spotify, rid),
                *existing.as_uuid(),
            )?;
        } else {
            let _ = lib.set_import_key(EntityKind::Album, &import_key, *existing.as_uuid());
        }
        return Ok(existing);
    }
    let mut credit = ArtistCredit::default();
    for ar in &al.artists {
        if ar.name.trim().is_empty() {
            continue;
        }
        let ar_remote = ar.id.as_ref().map(|r| r.id.as_str()).filter(|s| !s.is_empty());
        let aid = find_or_create_artist(lib, names, ar_remote, &ar.name, None)?;
        if credit.0.is_empty() {
            credit = ArtistCredit::single(&ar.name, Some(aid));
        } else {
            credit.push(", ", &ar.name, Some(aid));
        }
    }
    if credit.0.is_empty() {
        credit = ArtistCredit::single("Unknown Artist", None);
    }
    let mut rel = Release::new(&al.title, credit);
    rel.year = al.year;
    rel.release_type = al.release_type;
    rel.cover_ref = al.cover_url.clone();
    rel.total_tracks = al.total_tracks;
    let stored = lib.upsert_release(&rel)?;
    if let Some(rid) = remote_id {
        lib.set_external_id(
            EntityKind::Album,
            &RemoteId::new(Service::Spotify, rid),
            *stored.id.as_uuid(),
        )?;
    } else {
        let _ = lib.set_import_key(EntityKind::Album, &import_key, *stored.id.as_uuid());
    }
    Ok(stored.id)
}

fn track_entry_to_stream(entry: &SpotifyTrackEntry) -> Option<StreamTrack> {
    let id = entry.id.as_deref()?;
    let mut t = StreamTrack::new(RemoteId::new(Service::Spotify, id), &entry.title);
    if !entry.artist.is_empty() {
        t.artists.push(ArtistRef::new(None, &entry.artist));
    }
    if let Some(album) = &entry.album {
        let mut a = AlbumRef::new(None, album);
        a.artists = t.artists.clone();
        t.album = Some(a);
    }
    Some(t)
}

/// Imports a parsed [`SpotifyLibraryExport`] (liked tracks, saved albums,
/// followed artists, and playlists) directly into `lib`.
pub fn import_spotify_export(
    lib: &Library,
    export: &SpotifyLibraryExport,
) -> Result<SpotifyImportReport, LibraryError> {
    let mut report = SpotifyImportReport {
        tracks: export.tracks.len(),
        albums: export.albums.len(),
        artists: export.artists.len(),
        playlists: export.playlists.len(),
        ..Default::default()
    };

    // 1. Liked tracks (with Spotify ids).
    for entry in &export.tracks {
        let Some(stream) = track_entry_to_stream(entry) else {
            continue;
        };
        let tid = lib.upsert_stream_track(&stream)?;
        if lib.like_state(LikeTarget::Track(tid))?.is_none() {
            lib.like(LikeTarget::Track(tid))?;
            report.new_tracks_liked += 1;
        }
    }

    // 2. Saved albums.
    let stream_albums: Vec<StreamAlbum> = export
        .albums
        .iter()
        .map(|a| StreamAlbum {
            id: RemoteId::new(Service::Spotify, a.id.clone().unwrap_or_default()),
            title: a.title.clone(),
            artists: (!a.artist.is_empty())
                .then(|| vec![ArtistRef::new(None, &a.artist)])
                .unwrap_or_default(),
            year: None,
            release_date: None,
            release_type: nikgob_core::model::ReleaseType::Album,
            cover_url: None,
            total_tracks: None,
            tracks: Vec::new(),
        })
        .collect();
    report.new_albums_liked = import_saved_albums(lib, &stream_albums)?;

    // 3. Followed artists.
    let stream_artists: Vec<StreamArtist> = export
        .artists
        .iter()
        .map(|a| StreamArtist {
            id: RemoteId::new(Service::Spotify, a.id.clone().unwrap_or_default()),
            name: a.name.clone(),
            image_url: None,
            albums: Vec::new(),
        })
        .collect();
    report.new_artists_followed = import_followed_artists(lib, &stream_artists)?;

    // 4. Playlists (deduplicated by remote id or normalized name).
    let mut existing_by_name: HashMap<String, nikgob_core::model::PlaylistId> = lib
        .list_playlists()?
        .into_iter()
        .filter_map(|p| p.id.map(|id| (fold(&p.name), id)))
        .collect();
    let now = now_ms();
    for pl in &export.playlists {
        let track_ids: Vec<_> = pl
            .tracks
            .iter()
            .filter_map(track_entry_to_stream)
            .filter_map(|t| lib.upsert_stream_track(&t).ok())
            .collect();
        if track_ids.is_empty() {
            continue;
        }
        let existing_id = if let Some(rid) = &pl.id {
            lib.playlist_by_remote(&RemoteId::new(Service::Spotify, rid))?
                .map(|r| r.playlist_id)
        } else {
            None
        }
        .or_else(|| existing_by_name.get(&fold(&pl.name)).copied());

        let pid = match existing_id {
            Some(pid) => pid,
            None => {
                let created = lib.create_playlist(&pl.name)?;
                existing_by_name.insert(fold(&pl.name), created.id);
                if let Some(rid) = &pl.id {
                    lib.put_playlist_remote(&PlaylistRemote {
                        playlist_id: created.id,
                        remote: RemoteId::new(Service::Spotify, rid),
                        sync_mode: PlaylistSyncMode::Once,
                        remote_version: None,
                        synced_at: Some(now),
                        base_json: None,
                    })?;
                }
                report.new_playlists += 1;
                created.id
            }
        };
        let _ = lib.playlist_add_missing(pid, &track_ids)?;
    }

    Ok(report)
}

/// Imports authenticated Spotify API collections (liked tracks, playlists,
/// saved albums, followed artists) directly into `lib`.
pub fn import_spotify_account(
    lib: &Library,
    liked: &[StreamTrack],
    playlists: &[StreamPlaylist],
    saved_albums: &[StreamAlbum],
    followed_artists: &[StreamArtist],
) -> Result<SpotifyImportReport, LibraryError> {
    let mut report = SpotifyImportReport {
        tracks: liked.len(),
        albums: saved_albums.len(),
        artists: followed_artists.len(),
        playlists: playlists.len(),
        ..Default::default()
    };

    for t in liked {
        let tid = lib.upsert_stream_track(t)?;
        if lib.like_state(LikeTarget::Track(tid))?.is_none() {
            lib.like(LikeTarget::Track(tid))?;
            report.new_tracks_liked += 1;
        }
    }
    report.new_albums_liked = import_saved_albums(lib, saved_albums)?;
    report.new_artists_followed = import_followed_artists(lib, followed_artists)?;

    let now = now_ms();
    for pl in playlists {
        let track_ids: Vec<_> = pl
            .tracks
            .iter()
            .filter_map(|t| lib.upsert_stream_track(t).ok())
            .collect();
        let pid = match lib.playlist_by_remote(&pl.id)? {
            Some(r) => r.playlist_id,
            None => {
                let created = lib.create_playlist(&pl.name)?;
                lib.put_playlist_remote(&PlaylistRemote {
                    playlist_id: created.id,
                    remote: pl.id.clone(),
                    sync_mode: PlaylistSyncMode::Follow,
                    remote_version: pl.version.clone(),
                    synced_at: Some(now),
                    base_json: None,
                })?;
                report.new_playlists += 1;
                created.id
            }
        };
        if !track_ids.is_empty() {
            let _ = lib.playlist_add_missing(pid, &track_ids)?;
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spotify_uris_and_open_urls() {
        assert_eq!(
            parse_spotify_uri("spotify:track:0DiWol3AO6WpXZgp0goxAV", "track").as_deref(),
            Some("0DiWol3AO6WpXZgp0goxAV")
        );
        assert_eq!(
            parse_spotify_uri("https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc?si=abc", "album")
                .as_deref(),
            Some("2noRn2Aes5aoNVsU6iWThc")
        );
        assert_eq!(
            parse_spotify_uri("https://open.spotify.com/intl-ru/artist/4tZwfgrHOc3mvqYlEYSvVi", "artist")
                .as_deref(),
            Some("4tZwfgrHOc3mvqYlEYSvVi")
        );
        assert_eq!(
            parse_spotify_uri("spotify:user:alice:playlist:37i9dQZF1DXcBWIGoYBM5M", "playlist").as_deref(),
            Some("37i9dQZF1DXcBWIGoYBM5M")
        );
        assert_eq!(
            parse_spotify_uri("https://open.spotify.com/user/alice/playlist/37i9dQZF1DXcBWIGoYBM5M?si=x", "playlist")
                .as_deref(),
            Some("37i9dQZF1DXcBWIGoYBM5M")
        );
        assert_eq!(parse_spotify_uri("spotify:episode:123", "track"), None);

        let merged_follow = parse_follow_json(&serde_json::json!({
            "userIsFollowing": ["Daft Punk"],
            "artists": [{"name": "Daft Punk", "uri": "spotify:artist:4tZwfgrHOc3mvqYlEYSvVi"}]
        }));
        assert_eq!(merged_follow.len(), 1);
        assert_eq!(merged_follow[0].id.as_deref(), Some("4tZwfgrHOc3mvqYlEYSvVi"));
    }

    #[test]
    fn parses_your_library_follow_and_playlists_from_export_dir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("YourLibrary.json"),
            r#"{
                "tracks": [
                    {"artist": "Daft Punk", "album": "Discovery", "track": "One More Time", "uri": "spotify:track:0DiWol3AO6WpXZgp0goxAV"},
                    {"artist": "Daft Punk", "album": "Discovery", "track": "One More Time", "uri": "spotify:track:0DiWol3AO6WpXZgp0goxAV"}
                ],
                "albums": [
                    {"artist": "Daft Punk", "album": "Discovery", "uri": "spotify:album:2noRn2Aes5aoNVsU6iWThc"}
                ],
                "artists": [
                    {"name": "Daft Punk", "uri": "spotify:artist:4tZwfgrHOc3mvqYlEYSvVi"}
                ]
            }"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("Follow.json"),
            r#"{"userIsFollowing": ["Daft Punk", "Justice"]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("Playlist1.json"),
            r#"{
                "playlists": [{
                    "name": "Night Drive",
                    "uri": "spotify:playlist:pl123",
                    "items": [
                        {"track": {"trackName": "Aerodynamic", "artistName": "Daft Punk", "albumName": "Discovery", "trackUri": "spotify:track:3H3cOQ6z3b3a2c1d4e5f6g"}},
                        {"episode": {"episodeName": "Podcast"}}
                    ]
                }]
            }"#,
        )
        .unwrap();

        let export = read_spotify_export_dir(dir.path()).unwrap();
        assert_eq!(export.tracks.len(), 1);
        assert_eq!(export.albums.len(), 1);
        assert_eq!(export.artists.len(), 2);
        assert_eq!(export.playlists.len(), 1);
        assert_eq!(export.playlists[0].tracks.len(), 1);

        let lib = Library::open(&dir.path().join("library.sqlite")).unwrap();
        let first = import_spotify_export(&lib, &export).unwrap();
        assert_eq!(first.new_tracks_liked, 1);
        assert_eq!(first.new_albums_liked, 1);
        assert_eq!(first.new_artists_followed, 2);
        assert_eq!(first.new_playlists, 1);

        // Re-importing is idempotent.
        let second = import_spotify_export(&lib, &export).unwrap();
        assert_eq!(second.new_tracks_liked, 0);
        assert_eq!(second.new_albums_liked, 0);
        assert_eq!(second.new_artists_followed, 0);
        assert_eq!(second.new_playlists, 0);

        // Explicitly unliking an artist is respected on re-import.
        let daft = lib
            .artist_by_remote(&RemoteId::new(Service::Spotify, "4tZwfgrHOc3mvqYlEYSvVi"))
            .unwrap()
            .unwrap();
        lib.unlike(LikeTarget::Artist(daft)).unwrap();
        let third = import_spotify_export(&lib, &export).unwrap();
        assert_eq!(third.new_artists_followed, 0);
        assert!(!lib.is_liked(LikeTarget::Artist(daft)).unwrap());
    }
}
