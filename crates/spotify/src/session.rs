//! The librespot session: one per account, created lazily, reused, and
//! replaced once when Spotify drops it. Plus the catalogue reads it serves,
//! which spend no Web API quota.
//!
//! The reads are ported (subset) from Spotifast `src/session_reads.rs`
//! (https://github.com/crmne/spotifast).
//! Copyright (c) 2026 Carmine Paolino, MIT License.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use librespot_core::authentication::Credentials;
use librespot_core::config::SessionConfig;
use librespot_core::spotify_id::SpotifyId;
use librespot_core::{Error, FileId, Session, SpotifyUri};
use librespot_metadata::Metadata as _;
use librespot_protocol::extended_metadata::{
    BatchedEntityRequest, BatchedExtensionResponse, EntityRequest, ExtensionQuery,
};
use librespot_protocol::extension_kind::ExtensionKind;
use nikgob_core::model::ReleaseType;
use nikgob_core::streaming::{
    AlbumRef, ArtistRef, StreamAlbum, StreamArtist, StreamPlaylist, StreamTrack,
};
use protobuf::{EnumOrUnknown, Message as _};

use crate::convert::{isrc, rid};

const IMAGE_HOST: &str = "https://i.scdn.co/image/";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Tracks per extended-metadata request.
const METADATA_BATCH: usize = 200;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One session at a time: every connect waits for the one before it (so
/// concurrent callers share one session and a reconnect never shuts down a
/// newer session), and a connect started before a [`Sessions::close`]
/// (sign-out, another account) is shut down when it ends instead of being
/// installed. Callers pass the [`Sessions::generation`] read together with
/// the credential they connect with.
pub struct Sessions {
    current: Mutex<Option<Session>>,
    /// Serializes connecting, so concurrent callers share one session.
    connecting: tokio::sync::Mutex<()>,
    /// Bumped by [`Sessions::close`], under the `current` lock.
    generation: AtomicU64,
    device_id: String,
    tmp_dir: PathBuf,
    /// librespot's file cache for the next session: its folder and size
    /// limit (0 = off). It keeps the files **encrypted**, as Spotify sends
    /// them, like the official client; the key is fetched on every play.
    audio_cache: Mutex<(Option<PathBuf>, u64)>,
}

impl Sessions {
    pub fn new(device_id: String, tmp_dir: PathBuf) -> Self {
        Self {
            current: Mutex::new(None),
            connecting: tokio::sync::Mutex::new(()),
            generation: AtomicU64::new(0),
            device_id,
            tmp_dir,
            audio_cache: Mutex::new((None, crate::DEFAULT_CACHE_LIMIT)),
        }
    }

    /// Where the encrypted audio cache lives (used by sessions made later).
    pub fn set_cache_dir(&self, dir: PathBuf) {
        lock(&self.audio_cache).0 = Some(dir);
    }

    /// Updates the encrypted audio cache size limit (`0` disables caching).
    /// Takes effect immediately: when set to `0`, purges existing cached files
    /// and shuts down any live session holding a `Cache` so the next operation
    /// reconnects without disk caching; when lowered to a smaller positive
    /// budget, trims oldest files on disk down to `bytes`.
    pub fn set_cache_limit(&self, bytes: u64) {
        let (dir, prev) = {
            let mut cfg = lock(&self.audio_cache);
            let prev = cfg.1;
            cfg.1 = bytes;
            (cfg.0.clone(), prev)
        };
        if bytes == 0 {
            if let Some(dir) = &dir {
                purge_cache_dir(dir);
            }
            if prev > 0 {
                let mut current = lock(&self.current);
                if let Some(old) = current.take() {
                    old.shutdown();
                    log::info!("spotify: audio cache disabled; live session reset");
                }
            }
        } else if bytes < prev
            && let Some(dir) = &dir
        {
            trim_cache_dir(dir, bytes);
        }
    }

    pub fn cache_dir(&self) -> Option<PathBuf> {
        lock(&self.audio_cache).0.clone()
    }

    fn cache(&self) -> Option<librespot_core::cache::Cache> {
        let (dir, limit) = lock(&self.audio_cache).clone();
        let dir = dir.filter(|_| limit > 0)?;
        match librespot_core::cache::Cache::new(None, None, Some(&dir), Some(limit)) {
            Ok(c) => Some(c),
            Err(e) => {
                log::info!("spotify: no audio cache in {}: {e}", dir.display());
                None
            }
        }
    }

    /// The session, if one is up.
    pub fn current(&self) -> Option<Session> {
        lock(&self.current).clone().filter(|s| !s.is_invalid())
    }

    /// Read with the credential a connect will use: a close after it makes
    /// that connect void.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// The session, connecting with `credentials` (read at `generation`)
    /// when none is up.
    pub async fn get(&self, credentials: Credentials, generation: u64) -> Result<Session, Error> {
        if let Some(s) = self.current() {
            return Ok(s);
        }
        let _serial = self.connecting.lock().await;
        if let Some(s) = self.current() {
            return Ok(s);
        }
        self.connect_locked(credentials, generation).await
    }

    /// A new session for a fresh login, replacing the current one only once
    /// `accept` (run with the connected candidate, nothing else seeing it)
    /// says so; refused, the candidate is shut down and the current session
    /// is left as it was.
    pub async fn connect_checked(
        &self,
        credentials: Credentials,
        generation: u64,
        accept: impl FnOnce(&Session) -> bool,
    ) -> Result<Session, Error> {
        let _serial = self.connecting.lock().await;
        let candidate = self.candidate(credentials, generation).await?;
        if !accept(&candidate) {
            candidate.shutdown();
            return Err(Error::cancelled("the new session was not accepted"));
        }
        self.install(candidate, generation)
    }

    /// A new session in place of `dropped`, which Spotify dropped; the one
    /// another caller connected meanwhile, if any (one reconnect, not one
    /// per waiting track).
    pub async fn reconnect(&self, credentials: Credentials, generation: u64, dropped: &Session) -> Result<Session, Error> {
        let _serial = self.connecting.lock().await;
        if let Some(s) = self.current()
            && s.session_id() != dropped.session_id()
        {
            return Ok(s);
        }
        self.connect_locked(credentials, generation).await
    }

    /// Connects (the caller holds `connecting`) and installs the session,
    /// unless a close came since `generation`.
    async fn connect_locked(&self, credentials: Credentials, generation: u64) -> Result<Session, Error> {
        let session = self.candidate(credentials, generation).await?;
        self.install(session, generation)
    }

    /// A connected session nobody sees yet (the caller holds `connecting`).
    async fn candidate(&self, credentials: Credentials, generation: u64) -> Result<Session, Error> {
        if self.generation() != generation {
            return Err(Error::cancelled("signed out before connecting"));
        }
        let config = SessionConfig {
            device_id: self.device_id.clone(),
            tmp_dir: self.tmp_dir.clone(),
            ..SessionConfig::default()
        };
        let _ = std::fs::create_dir_all(&self.tmp_dir);
        let session = Session::new(config, self.cache());
        match tokio::time::timeout(CONNECT_TIMEOUT, session.connect(credentials, false)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err(Error::deadline_exceeded("connecting to Spotify")),
        }
        Ok(session)
    }

    /// Makes a connected `session` the current one, shutting down the one
    /// before; a session connected for a `generation` a close has ended is
    /// shut down instead.
    fn install(&self, session: Session, generation: u64) -> Result<Session, Error> {
        let mut current = lock(&self.current);
        if self.generation() != generation {
            drop(current);
            log::info!("spotify: signed out while connecting; the new session is dropped");
            session.shutdown();
            return Err(Error::cancelled("signed out while connecting"));
        }
        log::info!("spotify: session connected");
        if let Some(old) = current.replace(session.clone()) {
            old.shutdown();
        }
        Ok(session)
    }

    /// Drops the session (logout, another account) and voids connects in
    /// flight. No network.
    pub fn close(&self) {
        let mut current = lock(&self.current);
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(s) = current.take() {
            s.shutdown();
        }
    }
}

fn purge_cache_dir(dir: &std::path::Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = entry.path();
        let _ = if p.is_dir() {
            std::fs::remove_dir_all(&p)
        } else {
            std::fs::remove_file(&p)
        };
    }
}

fn collect_cache_files(dir: &std::path::Path, out: &mut Vec<(std::time::SystemTime, u64, PathBuf)>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            collect_cache_files(&p, out);
        } else if meta.is_file() {
            let ts = meta
                .accessed()
                .or_else(|_| meta.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            out.push((ts, meta.len(), p));
        }
    }
}

fn trim_cache_dir(dir: &std::path::Path, limit_bytes: u64) {
    let mut files = Vec::new();
    collect_cache_files(dir, &mut files);
    let mut total: u64 = files.iter().map(|(_, len, _)| *len).sum();
    if total <= limit_bytes {
        return;
    }
    files.sort_by_key(|(ts, _, _)| *ts);
    for (_, len, path) in files {
        if total <= limit_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// The account type the session reports, waiting a little for the product
/// attributes Spotify sends right after connecting.
pub async fn premium(session: &Session) -> Option<bool> {
    premium_within(session, Duration::from_secs(5)).await
}

/// Like [`premium`], bounded to `wait`.
pub async fn premium_within(session: &Session, wait: Duration) -> Option<bool> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if let Some(kind) = session.get_user_attribute("type") {
            return Some(kind == "premium");
        }
        if session.is_invalid() || tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn base62(uri: &SpotifyUri) -> Option<String> {
    uri.to_id().ok()
}

fn track_uri(id: &str) -> Result<SpotifyUri, Error> {
    Ok(SpotifyUri::Track {
        id: SpotifyId::from_base62(id)?,
    })
}

fn image_url(file: &FileId) -> String {
    format!("{IMAGE_HOST}{file}")
}

/// A session track as a core track.
pub fn track(t: &librespot_metadata::Track) -> Option<StreamTrack> {
    let id = base62(&t.id)?;
    let mut s = StreamTrack::new(rid(&id), t.name.clone());
    s.artists = t
        .artists
        .iter()
        .map(|a| ArtistRef::new(base62(&a.id).map(|i| rid(&i)), a.name.clone()))
        .collect();
    let album = &t.album;
    if !album.name.is_empty() {
        let mut r = AlbumRef::new(base62(&album.id).map(|i| rid(&i)), album.name.clone());
        r.artists = album
            .artists
            .iter()
            .map(|a| ArtistRef::new(base62(&a.id).map(|i| rid(&i)), a.name.clone()))
            .collect();
        r.year = Some(album.date.year()).filter(|y| *y > 1);
        s.album = Some(r);
    }
    s.duration_ms = u64::try_from(t.duration).ok().filter(|d| *d > 0);
    s.isrc = isrc(
        t.external_ids
            .iter()
            .find(|e| e.external_type.eq_ignore_ascii_case("isrc"))
            .map(|e| e.id.as_str()),
    );
    s.track_no = u32::try_from(t.number).ok().filter(|n| *n > 0);
    s.disc_no = u32::try_from(t.disc_number).ok().filter(|n| *n > 0);
    // The largest cover no wider than 640 px (Spotify's DEFAULT is 300,
    // LARGE 640).
    s.cover_url = album
        .covers
        .iter()
        .filter(|c| c.width <= crate::convert::COVER_MAX as i32)
        .max_by_key(|c| c.width)
        .or_else(|| album.covers.first())
        .map(|c| image_url(&c.id));
    Some(s)
}

pub async fn track_by_id(session: &Session, id: &str) -> Result<StreamTrack, Error> {
    let t = librespot_metadata::Track::get(session, &track_uri(id)?).await?;
    track(&t).ok_or_else(|| Error::not_found("track"))
}

/// Details of many tracks, by id, in batched requests. Ids Spotify has no
/// track for are absent.
pub async fn tracks(
    session: &Session,
    ids: &[String],
) -> Result<HashMap<String, StreamTrack>, Error> {
    let mut out = HashMap::new();
    let uris: Vec<SpotifyUri> = ids.iter().filter_map(|id| track_uri(id).ok()).collect();
    for chunk in uris.chunks(METADATA_BATCH) {
        let (request, asked) = batch(chunk);
        if asked.is_empty() {
            continue;
        }
        let response = session.spclient().get_extended_metadata(request).await?;
        out.extend(answers(response));
    }
    Ok(out)
}

/// One request for the details of every track among `uris`, asked once each.
fn batch(uris: &[SpotifyUri]) -> (BatchedEntityRequest, BTreeSet<String>) {
    let mut request = BatchedEntityRequest::new();
    let mut asked = BTreeSet::new();
    for uri in uris {
        let Ok(text) = uri.to_uri() else { continue };
        if !matches!(uri, SpotifyUri::Track { .. }) || !asked.insert(text.clone()) {
            continue;
        }
        request.entity_request.push(EntityRequest {
            entity_uri: text,
            query: vec![ExtensionQuery {
                extension_kind: EnumOrUnknown::new(ExtensionKind::TRACK_V4),
                ..Default::default()
            }],
            ..Default::default()
        });
    }
    (request, asked)
}

/// The tracks Spotify answered with, by base-62 id. A refused or unreadable
/// entry is left out (the caller keeps what it had).
fn answers(response: BatchedExtensionResponse) -> HashMap<String, StreamTrack> {
    let mut out = HashMap::new();
    for array in response.extended_metadata {
        if array.extension_kind.enum_value() != Ok(ExtensionKind::TRACK_V4) {
            continue;
        }
        for data in array.extension_data {
            if !matches!(data.header.status_code, 0 | 200) {
                continue;
            }
            let Some(any) = data.extension_data.as_ref() else {
                continue;
            };
            let Ok(message) = librespot_protocol::metadata::Track::parse_from_bytes(&any.value)
            else {
                continue;
            };
            let Ok(t) = librespot_metadata::Track::try_from(&message) else {
                continue;
            };
            if let Some(s) = track(&t) {
                out.insert(s.id.id.clone(), s);
            }
        }
    }
    out
}

/// A session album (from the artist's groups) as a core album, without
/// its tracks.
fn album(a: &librespot_metadata::Album) -> Option<StreamAlbum> {
    use librespot_metadata::album::AlbumType;
    let id = base62(&a.id)?;
    let release_type = match a.album_type {
        AlbumType::SINGLE => ReleaseType::Single,
        AlbumType::EP => ReleaseType::Ep,
        AlbumType::COMPILATION => ReleaseType::Compilation,
        AlbumType::ALBUM => ReleaseType::Album,
        _ => ReleaseType::Other,
    };
    let tracks = a.tracks().count();
    Some(StreamAlbum {
        id: rid(&id),
        title: a.name.clone(),
        artists: a
            .artists
            .iter()
            .map(|ar| ArtistRef::new(base62(&ar.id).map(|i| rid(&i)), ar.name.clone()))
            .collect(),
        year: Some(a.date.year()).filter(|y| *y > 1),
        release_date: None,
        release_type,
        cover_url: a
            .covers
            .iter()
            .filter(|c| c.width <= crate::convert::COVER_MAX as i32)
            .max_by_key(|c| c.width)
            .or_else(|| a.covers.first())
            .map(|c| image_url(&c.id)),
        total_tracks: u32::try_from(tracks).ok().filter(|n| *n > 0),
        tracks: Vec::new(),
    })
}

/// Albums by uri in batched extended-metadata requests (one per
/// [`METADATA_BATCH`]), by base-62 id. Refused entries are absent.
async fn albums(session: &Session, uris: &[SpotifyUri]) -> Result<HashMap<String, StreamAlbum>, Error> {
    let mut out = HashMap::new();
    for chunk in uris.chunks(METADATA_BATCH) {
        let mut request = BatchedEntityRequest::new();
        for uri in chunk {
            let Ok(text) = uri.to_uri() else { continue };
            request.entity_request.push(EntityRequest {
                entity_uri: text,
                query: vec![ExtensionQuery {
                    extension_kind: EnumOrUnknown::new(ExtensionKind::ALBUM_V4),
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
        if request.entity_request.is_empty() {
            continue;
        }
        let response = session.spclient().get_extended_metadata(request).await?;
        for array in response.extended_metadata {
            if array.extension_kind.enum_value() != Ok(ExtensionKind::ALBUM_V4) {
                continue;
            }
            for data in array.extension_data {
                if !matches!(data.header.status_code, 0 | 200) {
                    continue;
                }
                let Some(any) = data.extension_data.as_ref() else { continue };
                let Ok(message) = librespot_protocol::metadata::Album::parse_from_bytes(&any.value)
                else {
                    continue;
                };
                let Ok(a) = librespot_metadata::Album::try_from(&message) else { continue };
                if let Some(s) = album(&a) {
                    out.insert(s.id.id.clone(), s);
                }
            }
        }
    }
    Ok(out)
}

/// An artist with its discography (albums, singles, compilations; the
/// current release of each, newest first), read over the session: two
/// requests, no Web API quota.
pub async fn artist(session: &Session, id: &str) -> Result<StreamArtist, Error> {
    let uri = SpotifyUri::Artist {
        id: SpotifyId::from_base62(id)?,
    };
    let a = librespot_metadata::Artist::get(session, &uri).await?;
    let uris: Vec<SpotifyUri> = a
        .albums
        .current_releases()
        .chain(a.singles.current_releases())
        .chain(a.compilations.current_releases())
        .cloned()
        .collect();
    let found = albums(session, &uris).await?;
    if found.is_empty() && !uris.is_empty() {
        return Err(Error::unavailable("no album metadata"));
    }
    let mut list: Vec<StreamAlbum> = uris
        .iter()
        .filter_map(base62)
        .filter_map(|id| found.get(&id).cloned())
        .collect();
    list.sort_by_key(|a| std::cmp::Reverse(a.year));
    let image = a
        .portraits
        .iter()
        .filter(|c| c.width <= crate::convert::COVER_MAX as i32)
        .max_by_key(|c| c.width)
        .or_else(|| a.portraits.first())
        .map(|c| image_url(&c.id));
    Ok(StreamArtist {
        id: rid(id),
        name: a.name.clone(),
        image_url: image,
        albums: list,
    })
}

/// The artist's most popular tracks in the account's market (or worldwide),
/// in Spotify's order. The Web API removed this endpoint in February 2026.
pub async fn artist_top_tracks(session: &Session, id: &str) -> Result<Vec<StreamTrack>, Error> {
    let uri = SpotifyUri::Artist {
        id: SpotifyId::from_base62(id)?,
    };
    let artist = librespot_metadata::Artist::get(session, &uri).await?;
    let country = session.country();
    let Some(top) = artist
        .top_tracks
        .iter()
        .find(|t| t.country == country && !t.tracks.is_empty())
        .or_else(|| artist.top_tracks.iter().find(|t| t.country == "ZZ" && !t.tracks.is_empty()))
        .or_else(|| artist.top_tracks.iter().find(|t| !t.tracks.is_empty()))
    else {
        return Ok(Vec::new());
    };
    let ids: Vec<String> = top.tracks.iter().take(10).filter_map(base62).collect();
    let found = tracks(session, &ids).await?;
    Ok(ids.iter().filter_map(|id| found.get(id).cloned()).collect())
}

/// A whole playlist with its tracks. `me` (the account's user id) decides
/// whether it is editable. A list Spotify sent truncated is an error, so the
/// caller pages it over the Web API instead.
pub async fn playlist(
    session: &Session,
    id: &str,
    me: Option<&str>,
) -> Result<StreamPlaylist, Error> {
    let uri = SpotifyUri::Playlist {
        id: SpotifyId::from_base62(id)?,
        user: None,
    };
    let list = librespot_metadata::Playlist::get(session, &uri).await?;
    let items = &list.contents.items;
    let length = usize::try_from(list.length).unwrap_or(0);
    if list.contents.is_truncated || items.len() < length {
        return Err(Error::unavailable("truncated playlist"));
    }
    let owner = match &list.id {
        SpotifyUri::Playlist { user: Some(u), .. } if !u.is_empty() => Some(u.clone()),
        _ => None,
    };
    let ids: Vec<String> = items
        .iter()
        .filter(|i| matches!(i.id, SpotifyUri::Track { .. }))
        .filter_map(|i| base62(&i.id))
        .collect();
    let found = tracks(session, &ids).await?;
    let tracks = ids.iter().filter_map(|id| found.get(id).cloned()).collect();
    let attributes = &list.attributes;
    let owner_name = match owner.as_deref() {
        Some(user) => user_name(session, user).await.or_else(|| owner.clone()),
        None => None,
    };
    let cover = attributes
        .picture_sizes
        .iter()
        .find(|p| p.target_name == "large")
        .or_else(|| {
            attributes
                .picture_sizes
                .iter()
                .find(|p| p.target_name == "default")
        })
        .and_then(|p| picture_url(&p.url))
        .or_else(|| {
            (!attributes.picture.is_empty())
                .then(|| image_url(&FileId::from_raw(&attributes.picture)))
        });
    Ok(StreamPlaylist {
        id: rid(id),
        name: attributes.name.clone(),
        editable: attributes.is_collaborative || (owner.is_some() && owner.as_deref() == me),
        owner: owner_name,
        cover_url: cover,
        // The Web API's snapshot id is the revision in base64, so both
        // sources give the same version.
        version: Some(base64::engine::general_purpose::STANDARD_NO_PAD.encode(&list.revision)),
        total_tracks: u32::try_from(list.length).ok(),
        tracks,
    })
}

/// A picture reference as a playlist gives it: a web address, or an image
/// URI naming a file on Spotify's image host.
fn picture_url(reference: &str) -> Option<String> {
    if reference.starts_with("https://") || reference.starts_with("http://") {
        return Some(reference.into());
    }
    reference
        .strip_prefix("spotify:image:")
        .map(|hex| format!("{IMAGE_HOST}{hex}"))
}

/// A user's display name from their profile view.
async fn user_name(session: &Session, user: &str) -> Option<String> {
    if user == "spotify" {
        return Some("Spotify".into());
    }
    let bytes = session
        .spclient()
        .get_user_profile(user, Some(0), Some(0))
        .await
        .ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    json["name"]
        .as_str()
        .filter(|n| !n.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use librespot_protocol::entity_extension_data::EntityExtensionData;
    use librespot_protocol::extended_metadata::EntityExtensionDataArray;

    fn track_message(gid: u8, isrc: &str) -> librespot_protocol::metadata::Track {
        let mut t = librespot_protocol::metadata::Track::new();
        t.set_gid(vec![gid; 16]);
        t.set_name(format!("Song {gid}"));
        t.set_duration(180_000);
        t.set_number(3);
        t.set_disc_number(1);
        let mut ext = librespot_protocol::metadata::ExternalId::new();
        ext.set_type("isrc".into());
        ext.set_id(isrc.into());
        t.external_id.push(ext);
        let mut artist = librespot_protocol::metadata::Artist::new();
        artist.set_gid(vec![9; 16]);
        artist.set_name("Artist".into());
        t.artist.push(artist);
        let mut album = librespot_protocol::metadata::Album::new();
        album.set_gid(vec![8; 16]);
        album.set_name("Album".into());
        let mut group = librespot_protocol::metadata::ImageGroup::new();
        for (file, width) in [(1u8, 300), (2, 640), (3, 1280)] {
            let mut image = librespot_protocol::metadata::Image::new();
            image.set_file_id(vec![file; 20]);
            image.set_width(width);
            image.set_height(width);
            group.image.push(image);
        }
        album.cover_group = protobuf::MessageField::some(group);
        t.album = protobuf::MessageField::some(album);
        t
    }

    fn id_of(gid: u8) -> String {
        SpotifyId::from_raw(&[gid; 16])
            .unwrap()
            .to_base62()
            .unwrap()
    }

    #[test]
    fn session_tracks_map_with_isrc_and_a_640_cover() {
        let message = track_message(1, "us-abc-12-34567");
        let t = librespot_metadata::Track::try_from(&message).unwrap();
        let s = track(&t).unwrap();
        assert_eq!(s.id.id, id_of(1));
        assert_eq!(s.isrc.as_deref(), Some("USABC1234567"));
        assert_eq!(s.duration_ms, Some(180_000));
        assert_eq!((s.disc_no, s.track_no), (Some(1), Some(3)));
        assert_eq!(s.artist_line(), "Artist");
        assert_eq!(s.album.as_ref().unwrap().title, "Album");
        assert_eq!(
            s.cover_url.as_deref(),
            Some(format!("{IMAGE_HOST}{}", "02".repeat(20)).as_str())
        );
    }

    #[test]
    fn a_batch_is_read_by_kind_and_refusals_are_left_out() {
        let uris: Vec<SpotifyUri> = [1u8, 2, 1]
            .iter()
            .map(|g| track_uri(&id_of(*g)).unwrap())
            .collect();
        let (request, asked) = batch(&uris);
        assert_eq!(asked.len(), 2, "a repeated song is asked once");
        assert_eq!(request.entity_request.len(), 2);

        let mut array = EntityExtensionDataArray::new();
        array.extension_kind = EnumOrUnknown::new(ExtensionKind::TRACK_V4);
        for (gid, status) in [(1u8, 200), (2, 451)] {
            let mut data = EntityExtensionData::new();
            data.entity_uri = format!("spotify:track:{}", id_of(gid));
            data.header.mut_or_insert_default().status_code = status;
            let mut any = protobuf::well_known_types::any::Any::new();
            any.value = track_message(gid, "ZZ0000000001").write_to_bytes().unwrap();
            data.extension_data = protobuf::MessageField::some(any);
            array.extension_data.push(data);
        }
        let mut response = BatchedExtensionResponse::new();
        response.extended_metadata.push(array);
        let found = answers(response);
        assert_eq!(found.len(), 1);
        assert!(found.contains_key(&id_of(1)));
    }

    struct TestDir(PathBuf);
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sessions() -> (Sessions, TestDir) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "nikgob-spotify-session-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::create_dir_all(&dir);
        (Sessions::new("0".repeat(40), dir.clone()), TestDir(dir))
    }

    /// A session as a connect would hand it over (never connected here).
    fn session() -> Session {
        Session::new(SessionConfig::default(), None)
    }

    #[tokio::test]
    async fn a_close_voids_connects_in_flight_and_never_a_newer_session() {
        let (s, _dir) = sessions();
        let g = s.generation();
        let first = s.install(session(), g).unwrap();
        assert_eq!(s.current().unwrap().session_id(), first.session_id());
        // A later connect replaces it and shuts it down.
        let second = s.install(session(), g).unwrap();
        assert!(first.is_invalid());
        assert_eq!(s.current().unwrap().session_id(), second.session_id());
        // Sign-out: the session goes, and a connect that started before it
        // (with the old account's credential) is shut down when it ends.
        s.close();
        assert!(second.is_invalid() && s.current().is_none());
        let late = session();
        assert!(s.install(late.clone(), g).is_err());
        assert!(late.is_invalid());
        assert!(s.current().is_none(), "nothing of the old account comes back");
        // Nor does one that only starts now with what was read before.
        let refused = s.get(Credentials::with_access_token("x"), g).await;
        assert!(matches!(refused, Err(e) if e.kind == librespot_core::error::ErrorKind::Cancelled));
        // The next login's session (read after the close) is installed.
        let next = s.install(session(), s.generation()).unwrap();
        assert!(!next.is_invalid());
        // A login with what was read before the close is refused before it
        // connects (no network) and leaves the current session alone.
        let refused = s.connect_checked(Credentials::with_access_token("x"), g, |_| true).await;
        assert!(refused.is_err());
        assert_eq!(s.current().unwrap().session_id(), next.session_id());
        assert!(!next.is_invalid());
    }

    #[tokio::test]
    async fn a_reconnect_uses_a_session_another_caller_connected_meanwhile() {
        let (s, _dir) = sessions();
        let g = s.generation();
        let dropped = session();
        let fresh = s.install(session(), g).unwrap();
        // No network: the current session is not the dropped one.
        let got = s.reconnect(Credentials::with_access_token("x"), g, &dropped).await.unwrap();
        assert_eq!(got.session_id(), fresh.session_id());
    }

    #[test]
    fn playlist_pictures_resolve_to_the_image_host() {
        assert_eq!(
            picture_url("spotify:image:ab67").as_deref(),
            Some("https://i.scdn.co/image/ab67")
        );
        assert_eq!(
            picture_url("https://mosaic.scdn.co/640/x").as_deref(),
            Some("https://mosaic.scdn.co/640/x")
        );
        assert_eq!(picture_url("nonsense"), None);
    }

    #[tokio::test]
    async fn set_cache_limit_zero_resets_live_session_and_purges_files() {
        let (s, dir) = sessions();
        let cache = dir.0.join("audio-cache");
        std::fs::create_dir_all(&cache).unwrap();
        let f1 = cache.join("a.bin");
        let f2 = cache.join("b.bin");
        std::fs::write(&f1, vec![1u8; 4096]).unwrap();
        std::fs::write(&f2, vec![2u8; 4096]).unwrap();
        s.set_cache_dir(cache.clone());
        s.set_cache_limit(10_000);
        let live = s.install(session(), s.generation()).unwrap();
        assert!(s.current().is_some());

        // Lowering limit trims files down to budget without disrupting the session.
        s.set_cache_limit(4096);
        let remaining: u64 = std::fs::read_dir(&cache)
            .unwrap()
            .flatten()
            .filter_map(|e| e.metadata().ok().map(|m| m.len()))
            .sum();
        assert!(remaining <= 4096, "expected trimmed cache <= 4096, got {remaining}");
        assert!(s.current().is_some());

        // Disabling cache (0) clears remaining files and shuts down the live session.
        s.set_cache_limit(0);
        assert!(live.is_invalid());
        assert!(s.current().is_none());
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
    }
}
