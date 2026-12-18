//! Reading the library: the search, a track, an album, an artist, the
//! playlists and a song's text. Every read runs on the blocking pool (the
//! library's own read connections), never on the server's threads.

use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use serde::Serialize;
use utoipa::ToSchema;

use nikgob_core::model::{ArtistId, LikeTarget, PlaylistId, ReleaseId, TrackId};
use nikgob_library::{
    ArtistRow, ArtistSort, ArtistSortKey, Library, LibraryError, ReleaseRow, ReleaseSort, ReleaseSortKey,
    SearchResults, TrackFilter, TrackSort, TrackSortKey,
};
use nikgob_view::{ApiActor, LIKED_PLAYLIST, LyricLine};

use crate::Shared;
use crate::auth::Caller;
use crate::error::{ApiError, Json, query_value};

/// A library read on the blocking pool.
pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, ApiError> + Send + 'static) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| ApiError::internal(e.to_string()))?
}

pub(crate) fn db(e: LibraryError) -> ApiError {
    ApiError::internal(e.to_string())
}

fn gone() -> ApiError {
    ApiError::not_found("Not found")
}

fn bad_id() -> ApiError {
    ApiError::bad_request("Invalid id")
}

/// The id of Liked Songs in the API.
pub const LIKED_ID: &str = "liked";

fn ms(v: u32) -> i64 {
    i64::from(v)
}

fn cover_url(release: Option<ReleaseId>, has_cover: bool) -> Option<String> {
    release.filter(|_| has_cover).map(|id| format!("/v1/media/albums/{id}/cover"))
}

fn names(credit: &nikgob_core::model::ArtistCredit, display: &str) -> Vec<String> {
    let names: Vec<String> = credit.0.iter().map(|p| p.name.clone()).filter(|n| !n.trim().is_empty()).collect();
    if names.is_empty() && !display.trim().is_empty() { vec![display.to_owned()] } else { names }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub album_id: Option<String>,
    pub duration_ms: Option<i64>,
    pub liked: bool,
    /// It has a file here (`GET /v1/media/tracks/{id}/audio`).
    pub local: bool,
    /// The codec of what plays (`flac`, `opus`, `mp3`…).
    pub codec: Option<String>,
    /// `/v1/media/albums/{id}/cover` when the album has a cover.
    pub cover: Option<String>,
}

impl Track {
    pub fn of_row(r: &nikgob_library::TrackRow) -> Self {
        Self {
            id: r.id.to_string(),
            title: r.title.clone(),
            artists: names(&r.credit, &r.artist),
            album: r.album.clone(),
            album_id: r.release_id.map(|id| id.to_string()),
            duration_ms: r.duration_ms.map(ms),
            liked: r.liked,
            local: r.is_downloaded(),
            codec: r.codec.as_ref().map(|c| c.as_str().to_owned()),
            cover: cover_url(r.release_id, r.cover_ref.is_some()),
        }
    }

    pub fn for_guest(mut self, guest: bool) -> Self {
        if guest {
            self.liked = false;
        }
        self
    }

    pub fn of_view(r: &nikgob_view::TrackRow) -> Self {
        Self {
            id: r.id.to_string(),
            title: r.title.clone(),
            artists: crate::state::artists_of(r),
            album: r.album.clone(),
            album_id: r.release_id.map(|id| id.to_string()),
            duration_ms: r.duration.map(|d: Duration| i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
            liked: r.liked,
            local: r.has_local,
            codec: None,
            cover: cover_url(r.release_id, r.cover.as_ref().is_some_and(|c| c.file().is_some())),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct Album {
    pub id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub year: Option<i32>,
    /// `album`, `single`, `ep`, `compilation`, `other`.
    pub release_type: String,
    /// Songs of it the library knows.
    pub tracks_known: u32,
    /// Of them, the ones with a file here.
    pub tracks_local: u32,
    pub liked: bool,
    pub cover: Option<String>,
}

impl Album {
    pub fn of_row(r: &ReleaseRow) -> Self {
        let rel = &r.release;
        let display = rel.artist_credit.display();
        Self {
            id: rel.id.to_string(),
            title: rel.title.clone(),
            artists: names(&rel.artist_credit, &display),
            year: rel.year,
            release_type: rel.release_type.to_string(),
            tracks_known: r.known_tracks,
            tracks_local: r.local_tracks,
            liked: r.liked,
            cover: cover_url(Some(rel.id), rel.cover_ref.is_some()),
        }
    }

    pub fn for_guest(mut self, guest: bool) -> Self {
        if guest {
            self.liked = false;
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct AlbumDetail {
    pub album: Album,
    /// In album order.
    pub tracks: Vec<Track>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct Artist {
    pub id: String,
    pub name: String,
    pub liked: bool,
    pub releases: u32,
    /// Songs of theirs with a file here.
    pub tracks_local: u32,
}

impl Artist {
    pub fn of_row(a: &ArtistRow) -> Self {
        Self {
            id: a.artist.id.to_string(),
            name: a.artist.name.clone(),
            liked: a.liked,
            releases: a.release_count,
            tracks_local: a.local_track_count,
        }
    }

    pub fn for_guest(mut self, guest: bool) -> Self {
        if guest {
            self.liked = false;
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct ArtistDetail {
    pub artist: Artist,
    /// Newest first.
    pub albums: Vec<Album>,
    /// Their songs in the library, by album: the page asked for
    /// (`offset`, `limit`; the first 200 by default).
    pub tracks: Vec<Track>,
    /// Their songs in all.
    pub tracks_total: u32,
    /// Where the page starts.
    pub tracks_offset: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct Playlist {
    /// `liked` for Liked Songs.
    pub id: String,
    pub name: String,
    pub track_count: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct PlaylistDetail {
    pub playlist: Playlist,
    /// In its order: the page asked for (`offset`, `limit`; the first 5000
    /// by default). `playlist.track_count` is all of them.
    pub tracks: Vec<Track>,
    /// Where the page starts.
    pub tracks_offset: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, ToSchema)]
pub struct SearchAnswer {
    pub tracks: Vec<Track>,
    pub albums: Vec<Album>,
    pub artists: Vec<Artist>,
    pub playlists: Vec<Playlist>,
    /// Where each group's page starts.
    pub offset: u32,
    /// The songs that match in all.
    pub track_total: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, ToSchema)]
pub struct AlbumsPage {
    pub albums: Vec<Album>,
    pub offset: u32,
    pub total: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, ToSchema)]
pub struct ArtistsPage {
    pub artists: Vec<Artist>,
    pub offset: u32,
    pub total: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, ToSchema)]
pub struct TracksPage {
    pub tracks: Vec<Track>,
    pub offset: u32,
    pub total: u32,
}

fn bool_param(raw: Option<&str>, key: &str) -> bool {
    query_value(raw, key).is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// The page `offset`, `limit` of a query: `limit` defaults to `default`
/// and is at most `max`.
pub fn page_of(raw: Option<&str>, default: u32, max: u32) -> (u32, u32) {
    let offset = query_value(raw, "offset").and_then(|o| o.trim().parse::<u32>().ok()).unwrap_or(0);
    let limit = query_value(raw, "limit").and_then(|l| l.trim().parse::<u32>().ok()).unwrap_or(default).clamp(1, max);
    (offset, limit)
}

fn playlist_of(p: &nikgob_library::PlaylistSummary) -> Playlist {
    Playlist { id: p.id.map_or_else(|| LIKED_ID.to_owned(), |id| id.to_string()), name: p.name.clone(), track_count: p.track_count }
}

/// The search's answer, of `kind` only (`any`: everything), each group
/// from `offset` on.
#[cfg(test)]
pub fn search_answer(r: &SearchResults, kind: &str, offset: u32, track_total: u32) -> SearchAnswer {
    search_answer_for(r, kind, offset, track_total, false)
}

fn search_answer_for(r: &SearchResults, kind: &str, offset: u32, track_total: u32, guest: bool) -> SearchAnswer {
    let all = kind == "any" || kind.is_empty();
    let skip = offset as usize;
    SearchAnswer {
        tracks: if all || kind == "track" {
            r.tracks.iter().skip(skip).map(|t| Track::of_row(t).for_guest(guest)).collect()
        } else {
            Vec::new()
        },
        albums: if all || kind == "album" {
            r.releases.iter().skip(skip).map(|a| Album::of_row(a).for_guest(guest)).collect()
        } else {
            Vec::new()
        },
        artists: if all || kind == "artist" {
            r.artists.iter().skip(skip).map(|a| Artist::of_row(a).for_guest(guest)).collect()
        } else {
            Vec::new()
        },
        playlists: if all || kind == "playlist" {
            r.playlists
                .iter()
                .filter(|p| !guest || p.id.is_some())
                .skip(skip)
                .map(playlist_of)
                .collect()
        } else {
            Vec::new()
        },
        offset,
        track_total,
    }
}

/// How far a search may page (`offset` + `limit`).
const SEARCH_DEPTH: u32 = 250;

/// `GET /v1/search?q=&kind=&limit=`.
#[utoipa::path(
    get,
    path = "/v1/search",
    tag = "library",
    params(
        ("q" = String, Query, description = "What to find"),
        ("kind" = Option<String>, Query, description = "any (default), track, album, artist, playlist"),
        ("limit" = Option<u32>, Query, description = "How many per group, 1–50, 10 by default"),
        ("offset" = Option<u32>, Query, description = "Where each group starts (offset + limit is at most 250)"),
    ),
    responses((status = 200, body = SearchAnswer), (status = 400, body = crate::error::ErrorBody)),
    security(("bearer" = []))
)]
pub async fn search(State(sh): State<Arc<Shared>>, Extension(caller): Extension<Caller>, RawQuery(raw): RawQuery) -> Result<Json<SearchAnswer>, ApiError> {
    let guest = caller.actor == ApiActor::Guest;
    let q = query_value(raw.as_deref(), "q").unwrap_or_default();
    if q.trim().is_empty() {
        return Err(ApiError::bad_request("The q parameter is required"));
    }
    let kind = query_value(raw.as_deref(), "kind").unwrap_or_default().to_lowercase();
    if !["", "any", "track", "album", "artist", "playlist"].contains(&kind.as_str()) {
        return Err(ApiError::bad_request("kind: any, track, album, artist or playlist"));
    }
    let (offset, limit) = page_of(raw.as_deref(), 10, 50);
    if offset.saturating_add(limit) > SEARCH_DEPTH {
        return Err(ApiError::bad_request(format!("offset + limit is at most {SEARCH_DEPTH}")));
    }
    let lib = sh.lib.clone();
    let (found, total) = blocking(move || Ok((lib.search(&q, offset + limit).map_err(db)?, lib.search_track_count(&q).map_err(db)?))).await?;
    Ok(Json(search_answer_for(&found, &kind, offset, total, guest)))
}

/// `GET /v1/albums`: paginated catalog albums (for browsing without owner likes/recs).
#[utoipa::path(
    get,
    path = "/v1/albums",
    tag = "library",
    params(
        ("offset" = Option<u32>, Query, description = "From which album"),
        ("limit" = Option<u32>, Query, description = "How many albums, 1–100, 24 by default"),
        ("local_only" = Option<bool>, Query, description = "1/true: only albums with at least one local file"),
        ("sort" = Option<String>, Query, description = "added (default), artist, title, year"),
    ),
    responses((status = 200, body = AlbumsPage)),
    security(("bearer" = []))
)]
pub async fn albums(State(sh): State<Arc<Shared>>, Extension(caller): Extension<Caller>, RawQuery(raw): RawQuery) -> Result<Json<AlbumsPage>, ApiError> {
    let raw = raw.as_deref();
    let guest = caller.actor == ApiActor::Guest;
    let (offset, limit) = page_of(raw, 24, 100);
    let local_only = bool_param(raw, "local_only");
    let sort = match query_value(raw, "sort").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "artist" => ReleaseSort::asc(ReleaseSortKey::Artist),
        "title" => ReleaseSort::asc(ReleaseSortKey::Title),
        "year" => ReleaseSort::desc(ReleaseSortKey::Year),
        _ => ReleaseSort::desc(ReleaseSortKey::Added),
    };
    let lib = sh.lib.clone();
    let (albums, total) = blocking(move || {
        if local_only {
            let all: Vec<ReleaseRow> = lib.releases(0, 10_000, sort).map_err(db)?.into_iter().filter(|r| r.local_tracks > 0).collect();
            let total = u32::try_from(all.len()).unwrap_or(u32::MAX);
            let page = all.into_iter().skip(offset as usize).take(limit as usize).map(|r| Album::of_row(&r).for_guest(guest)).collect();
            Ok((page, total))
        } else {
            let total = lib.count_releases().map_err(db)?;
            let page = lib.releases(offset, limit, sort).map_err(db)?.iter().map(|r| Album::of_row(r).for_guest(guest)).collect();
            Ok((page, total))
        }
    })
    .await?;
    Ok(Json(AlbumsPage { albums, offset, total }))
}

/// `GET /v1/artists`: paginated catalog artists.
#[utoipa::path(
    get,
    path = "/v1/artists",
    tag = "library",
    params(
        ("offset" = Option<u32>, Query, description = "From which artist"),
        ("limit" = Option<u32>, Query, description = "How many artists, 1–100, 24 by default"),
        ("local_only" = Option<bool>, Query, description = "1/true: only artists with at least one local track"),
        ("sort" = Option<String>, Query, description = "name (default), added"),
    ),
    responses((status = 200, body = ArtistsPage)),
    security(("bearer" = []))
)]
pub async fn artists(State(sh): State<Arc<Shared>>, Extension(caller): Extension<Caller>, RawQuery(raw): RawQuery) -> Result<Json<ArtistsPage>, ApiError> {
    let raw = raw.as_deref();
    let guest = caller.actor == ApiActor::Guest;
    let (offset, limit) = page_of(raw, 24, 100);
    let local_only = bool_param(raw, "local_only");
    let sort = match query_value(raw, "sort").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "added" => ArtistSort::desc(ArtistSortKey::Added),
        _ => ArtistSort::asc(ArtistSortKey::Name),
    };
    let lib = sh.lib.clone();
    let (artists, total) = blocking(move || {
        if local_only {
            let all: Vec<ArtistRow> = lib.artists(0, 10_000, sort).map_err(db)?.into_iter().filter(|a| a.local_track_count > 0).collect();
            let total = u32::try_from(all.len()).unwrap_or(u32::MAX);
            let page = all.into_iter().skip(offset as usize).take(limit as usize).map(|a| Artist::of_row(&a).for_guest(guest)).collect();
            Ok((page, total))
        } else {
            let total = lib.count_artists().map_err(db)?;
            let page = lib.artists(offset, limit, sort).map_err(db)?.iter().map(|a| Artist::of_row(a).for_guest(guest)).collect();
            Ok((page, total))
        }
    })
    .await?;
    Ok(Json(ArtistsPage { artists, offset, total }))
}

/// `GET /v1/tracks`: paginated catalog tracks.
#[utoipa::path(
    get,
    path = "/v1/tracks",
    tag = "library",
    params(
        ("offset" = Option<u32>, Query, description = "From which track"),
        ("limit" = Option<u32>, Query, description = "How many tracks, 1–100, 24 by default"),
        ("local_only" = Option<bool>, Query, description = "1/true: only tracks with a local audio file"),
        ("sort" = Option<String>, Query, description = "added (default), title, artist, album"),
    ),
    responses((status = 200, body = TracksPage)),
    security(("bearer" = []))
)]
pub async fn tracks(State(sh): State<Arc<Shared>>, Extension(caller): Extension<Caller>, RawQuery(raw): RawQuery) -> Result<Json<TracksPage>, ApiError> {
    let raw = raw.as_deref();
    let guest = caller.actor == ApiActor::Guest;
    let (offset, limit) = page_of(raw, 24, 100);
    let filter = if bool_param(raw, "local_only") { TrackFilter::LocalOnly } else { TrackFilter::All };
    let sort = match query_value(raw, "sort").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "title" => TrackSort::asc(TrackSortKey::Title),
        "artist" => TrackSort::asc(TrackSortKey::Artist),
        "album" => TrackSort::asc(TrackSortKey::Album),
        _ => TrackSort::desc(TrackSortKey::Added),
    };
    let lib = sh.lib.clone();
    let (tracks, total) = blocking(move || {
        let total = lib.count_tracks(filter).map_err(db)?;
        let rows = lib.tracks_filtered(offset, limit, sort, filter).map_err(db)?;
        Ok((rows.iter().map(|r| Track::of_row(r).for_guest(guest)).collect(), total))
    })
    .await?;
    Ok(Json(TracksPage { tracks, offset, total }))
}

/// `GET /v1/tracks/{id}`.
#[utoipa::path(
    get,
    path = "/v1/tracks/{id}",
    tag = "library",
    params(("id" = String, Path, description = "the track's id")),
    responses((status = 200, body = Track), (status = 404, body = crate::error::ErrorBody)),
    security(("bearer" = []))
)]
pub async fn track(State(sh): State<Arc<Shared>>, Extension(caller): Extension<Caller>, Path(id): Path<String>) -> Result<Json<Track>, ApiError> {
    let guest = caller.actor == ApiActor::Guest;
    let id: TrackId = id.parse().map_err(|_| bad_id())?;
    let lib = sh.lib.clone();
    let row = blocking(move || lib.get_track_row(id).map_err(db)).await?.ok_or_else(gone)?;
    Ok(Json(Track::of_row(&row).for_guest(guest)))
}

/// `GET /v1/albums/{id}`.
#[utoipa::path(
    get,
    path = "/v1/albums/{id}",
    tag = "library",
    params(("id" = String, Path, description = "the album's id")),
    responses((status = 200, body = AlbumDetail), (status = 404, body = crate::error::ErrorBody)),
    security(("bearer" = []))
)]
pub async fn album(State(sh): State<Arc<Shared>>, Extension(caller): Extension<Caller>, Path(id): Path<String>) -> Result<Json<AlbumDetail>, ApiError> {
    let guest = caller.actor == ApiActor::Guest;
    let id: ReleaseId = id.parse().map_err(|_| bad_id())?;
    let lib = sh.lib.clone();
    let (row, tracks) = blocking(move || {
        let row = lib.get_release_row(id).map_err(db)?.ok_or_else(gone)?;
        let tracks = lib.tracks_of_release(id).map_err(db)?;
        Ok((row, tracks))
    })
    .await?;
    Ok(Json(AlbumDetail {
        album: Album::of_row(&row).for_guest(guest),
        tracks: tracks.iter().map(|t| Track::of_row(t).for_guest(guest)).collect(),
    }))
}

/// `GET /v1/artists/{id}`.
#[utoipa::path(
    get,
    path = "/v1/artists/{id}",
    tag = "library",
    params(
        ("id" = String, Path, description = "the artist's id"),
        ("offset" = Option<u32>, Query, description = "From which track"),
        ("limit" = Option<u32>, Query, description = "How many tracks, 1–500, 200 by default"),
    ),
    responses((status = 200, body = ArtistDetail), (status = 404, body = crate::error::ErrorBody)),
    security(("bearer" = []))
)]
pub async fn artist(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<ArtistDetail>, ApiError> {
    let guest = caller.actor == ApiActor::Guest;
    let id: ArtistId = id.parse().map_err(|_| bad_id())?;
    let (offset, limit) = page_of(raw.as_deref(), 200, 500);
    let lib = sh.lib.clone();
    blocking(move || artist_detail(&lib, id, offset, limit, guest)).await.map(Json)
}

fn artist_detail(lib: &Library, id: ArtistId, offset: u32, limit: u32, guest: bool) -> Result<ArtistDetail, ApiError> {
    let a = lib.get_artist(id).map_err(db)?.ok_or_else(gone)?;
    let albums = lib.releases_of_artist(id).map_err(db)?;
    let tracks = lib.tracks_of_artist(id, offset, limit).map_err(db)?;
    let total = lib.count_tracks_of_artist(id).map_err(db)?;
    let liked = if guest { false } else { lib.is_liked(LikeTarget::Artist(id)).map_err(db)? };
    let local = u32::try_from(albums.iter().map(|r| u64::from(r.local_tracks)).sum::<u64>()).unwrap_or(u32::MAX);
    Ok(ArtistDetail {
        artist: Artist {
            id: a.id.to_string(),
            name: a.name,
            liked,
            releases: u32::try_from(albums.len()).unwrap_or(u32::MAX),
            tracks_local: local,
        },
        albums: albums.iter().map(|r| Album::of_row(r).for_guest(guest)).collect(),
        tracks: tracks.iter().map(|t| Track::of_row(t).for_guest(guest)).collect(),
        tracks_total: total,
        tracks_offset: offset,
    })
}

/// `GET /v1/playlists`.
#[utoipa::path(
    get,
    path = "/v1/playlists",
    tag = "library",
    responses((status = 200, body = Vec<Playlist>)),
    security(("bearer" = []))
)]
pub async fn playlists(State(sh): State<Arc<Shared>>, Extension(caller): Extension<Caller>) -> Result<Json<Vec<Playlist>>, ApiError> {
    let guest = caller.actor == ApiActor::Guest;
    let lib = sh.lib.clone();
    let all = blocking(move || lib.list_playlists().map_err(db)).await?;
    Ok(Json(all.iter().filter(|p| !guest || p.id.is_some()).map(playlist_of).collect()))
}

/// `GET /v1/playlists/{id}`.
#[utoipa::path(
    get,
    path = "/v1/playlists/{id}",
    tag = "library",
    params(
        ("id" = String, Path, description = "the playlist's id or liked"),
        ("offset" = Option<u32>, Query, description = "From which track"),
        ("limit" = Option<u32>, Query, description = "How many tracks, 1–5000, 5000 by default"),
    ),
    responses((status = 200, body = PlaylistDetail), (status = 403, body = crate::error::ErrorBody), (status = 404, body = crate::error::ErrorBody)),
    security(("bearer" = []))
)]
pub async fn playlist(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<PlaylistDetail>, ApiError> {
    let guest = caller.actor == ApiActor::Guest;
    let (offset, limit) = page_of(raw.as_deref(), 5000, 5000);
    let lib = sh.lib.clone();
    if id.eq_ignore_ascii_case(LIKED_ID) || id == LIKED_PLAYLIST.to_string() {
        if guest {
            return Err(ApiError::of(StatusCode::FORBIDDEN, "forbidden", "Liked songs are not available in guest mode"));
        }
        let (count, rows) = blocking(move || Ok((lib.liked_count().map_err(db)?, lib.liked_tracks(offset, limit).map_err(db)?))).await?;
        return Ok(Json(PlaylistDetail {
            playlist: Playlist { id: LIKED_ID.to_owned(), name: nikgob_library::LIKED_PLAYLIST_NAME.to_owned(), track_count: count },
            tracks: rows.iter().map(Track::of_row).collect(),
            tracks_offset: offset,
        }));
    }
    let id: PlaylistId = id.parse().map_err(|_| bad_id())?;
    let (p, count, entries) = blocking(move || {
        let p = lib.get_playlist(id).map_err(db)?.ok_or_else(gone)?;
        let count = lib.playlist_len(id).map_err(db)?;
        let entries = lib.playlist_entries(id, offset, limit).map_err(db)?;
        Ok((p, count, entries))
    })
    .await?;
    Ok(Json(PlaylistDetail {
        playlist: Playlist { id: p.id.to_string(), name: p.name, track_count: count },
        tracks: entries.iter().map(|e| Track::of_row(&e.track).for_guest(guest)).collect(),
        tracks_offset: offset,
    }))
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct LyricsWord {
    pub start_ms: i64,
    pub end_ms: i64,
    /// With its spaces: the words of a line joined are the line.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct LyricsLine {
    pub start_ms: i64,
    pub end_ms: Option<i64>,
    /// Empty: an instrumental break.
    pub text: String,
    /// Word (syllable) timing; empty for a line-timed text.
    pub words: Vec<LyricsWord>,
    /// Background vocals.
    pub background: bool,
}

/// `GET /v1/tracks/{id}/lyrics`.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct Lyrics {
    pub track_id: String,
    /// Where the text comes from (`file`, `lrclib`, `lyricsplus`…), when
    /// known.
    pub source: Option<String>,
    /// `words`, `lines` or `none`.
    pub timing: String,
    pub lines: Vec<LyricsLine>,
    /// The text without timing, when there is no timed one.
    pub plain: Option<String>,
    pub instrumental: bool,
}

fn dur_ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// Timed lines as the API gives them.
pub fn lines_of(lines: &[LyricLine]) -> (String, Vec<LyricsLine>) {
    let out: Vec<LyricsLine> = lines
        .iter()
        .map(|l| LyricsLine {
            start_ms: dur_ms(l.start),
            end_ms: l.end.map(dur_ms),
            text: l.text.clone(),
            words: l.words.iter().map(|w| LyricsWord { start_ms: dur_ms(w.start), end_ms: dur_ms(w.end), text: w.text.clone() }).collect(),
            background: l.background,
        })
        .collect();
    let timing = if out.iter().any(|l| !l.words.is_empty()) {
        "words"
    } else if out.is_empty() {
        "none"
    } else {
        "lines"
    };
    (timing.to_owned(), out)
}

#[utoipa::path(
    get,
    path = "/v1/tracks/{id}/lyrics",
    tag = "library",
    params(("id" = String, Path, description = "the track's id")),
    responses((status = 200, body = Lyrics), (status = 404, body = crate::error::ErrorBody)),
    security(("bearer" = []))
)]
pub async fn lyrics(State(sh): State<Arc<Shared>>, Path(id): Path<String>) -> Result<Json<Lyrics>, ApiError> {
    let id: TrackId = id.parse().map_err(|_| bad_id())?;
    // The song playing: the text its screen shows, with the timing shown.
    let shown = {
        let st = sh.rt.state();
        let l = &st.lyrics;
        (l.track == Some(id) && (!l.lines.is_empty() || l.plain.is_some()))
            .then(|| (l.source.map(|s| s.key().to_owned()), lines_of(&l.lines), l.plain.clone()))
    };
    if let Some((source, (timing, lines), plain)) = shown {
        let plain = if lines.is_empty() { plain } else { None };
        return Ok(Json(Lyrics { track_id: id.to_string(), source, timing, lines, plain, instrumental: false }));
    }
    // Any other: what the lookup kept of it.
    let lib = sh.lib.clone();
    let (exists, stored) = blocking(move || Ok((lib.get_track_row(id).map_err(db)?.is_some(), lib.lyrics(id).map_err(db)?))).await?;
    if !exists {
        return Err(gone());
    }
    let Some(stored) = stored.filter(|s| !s.is_miss()) else {
        return Err(ApiError::not_found("No lyrics"));
    };
    let parsed = stored.synced.as_deref().map(nikgob_metadata::parse_lrc_lines).unwrap_or_default();
    let (timing, lines) = lines_of(&parsed);
    let plain = if lines.is_empty() { stored.plain.clone() } else { None };
    Ok(Json(Lyrics { track_id: id.to_string(), source: Some("lrclib".to_owned()), timing, lines, plain, instrumental: stored.instrumental }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_and_word_timing() {
        let mut word = LyricLine::new(Duration::from_millis(1_000), "Hel lo");
        word.words = vec![
            nikgob_view::LyricWord { start: Duration::from_millis(1_000), end: Duration::from_millis(1_400), text: "Hel".into() },
            nikgob_view::LyricWord { start: Duration::from_millis(1_400), end: Duration::from_millis(2_000), text: " lo".into() },
        ];
        let (timing, lines) = lines_of(&[word]);
        assert_eq!(timing, "words");
        assert_eq!(lines[0].words[1].start_ms, 1_400);
        let (timing, lines) = lines_of(&[LyricLine::new(Duration::from_millis(500), "a"), LyricLine::new(Duration::from_millis(900), "")]);
        assert_eq!((timing.as_str(), lines.len(), lines[0].end_ms), ("lines", 2, None));
        assert_eq!(lines_of(&[]).0, "none");
    }

    #[test]
    fn a_search_of_one_kind_has_only_it() {
        let r = SearchResults::default();
        let a = search_answer(&r, "track", 0, 0);
        assert!(a.tracks.is_empty() && a.albums.is_empty());
        let v = serde_json::to_value(search_answer(&r, "any", 0, 0)).unwrap();
        for k in ["tracks", "albums", "artists", "playlists"] {
            assert!(v[k].is_array(), "{k}");
        }
        assert_eq!((v["offset"].as_u64(), v["track_total"].as_u64()), (Some(0), Some(0)));
        assert_eq!(page_of(Some("offset=200&limit=100"), 200, 500), (200, 100));
        assert_eq!(page_of(None, 200, 500), (0, 200));
        assert_eq!(page_of(Some("limit=9999"), 200, 500), (0, 500));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn guest_isolation_blocks_personal_routes_and_serves_clean_catalog() {
        use axum::body::Body;
        use axum::http::Request;
        use nikgob_core::model::{Artist as CoreArtist, ArtistCredit, Codec, Release, Source, SourceKind, Track as CoreTrack};
        use nikgob_view::ApiPreset;
        use serde_json::{Value, json};

        let tmp = tempfile::tempdir().unwrap();
        let lib = Library::open_in_memory().unwrap();
        let art = lib.upsert_artist(&CoreArtist::new("Кино")).unwrap();
        let credit = ArtistCredit::single("Кино", Some(art.id));
        let rel = lib.upsert_release(&Release::new("Звезда по имени Солнце", credit.clone())).unwrap();
        let mut t1 = CoreTrack::new("Пачка сигарет", credit.clone());
        t1.release_id = Some(rel.id);
        let t1 = lib.upsert_track(&t1).unwrap();
        lib.add_source(&Source::new(t1.id, SourceKind::LocalFile, "music/pack.flac", Codec::Flac)).unwrap();
        let t2 = lib.upsert_track(&CoreTrack::new("Стрим-трек", credit)).unwrap();
        lib.add_source(&Source::new(t2.id, SourceKind::Youtube, "yt:abc", Codec::Opus)).unwrap();
        lib.like(LikeTarget::Track(t1.id)).unwrap();
        lib.like(LikeTarget::Release(rel.id)).unwrap();
        lib.like(LikeTarget::Artist(art.id)).unwrap();
        lib.put_lyrics(t1.id, Some("[00:01.00]Если есть в кармане пачка"), None, false).unwrap();
        let pl = lib.create_playlist("Вечер в гостиной").unwrap();
        lib.playlist_add_many(pl.id, &[t1.id]).unwrap();

        let wake = crate::Wake::new();
        let w = wake.clone();
        let rt = nikgob_runtime::Runtime::start(
            nikgob_runtime::RuntimeConfig {
                library: lib.clone(),
                streams: Vec::new(),
                library_dir: tmp.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(nikgob_runtime::NullPlayback),
            Arc::new(move || w.wake()),
        );
        let ctx = crate::ApiContext { runtime: rt.handle(), library: lib.clone(), wake, media_roots: Vec::new() };
        let local = crate::LocalApi::new(Arc::new(Shared::new(ctx)));
        let guest = Caller { token_id: "tok_tv".into(), name: "TV".into(), preset: ApiPreset::Full, actor: ApiActor::Guest };
        let owner = Caller { token_id: "tok_owner".into(), name: "Owner".into(), preset: ApiPreset::Full, actor: ApiActor::Owner };

        let call = |caller: Caller, req: Request<Body>| {
            let local = local.clone();
            async move {
                let r = local.call(caller, req).await;
                let st = r.status();
                let bytes = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
                (st, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
            }
        };

        // Owner-only endpoints must return 403 for Guest.
        for path in [
            "/v1/stats/listening",
            "/v1/stats/forgotten",
            "/v1/stats/health",
            "/v1/stats/similar",
            "/v1/downloads",
            "/v1/downloads/sources?track_id=x",
            "/v1/mesh",
            "/v1/discover/search?q=kino",
            "/v1/discover/identify?clue=kino",
            "/v1/outputs",
            "/v1/player/snapshot",
            "/v1/events?zone=1",
            "/v1/playlists/liked",
        ] {
            let (st, _) = call(guest.clone(), Request::get(path).body(Body::empty()).unwrap()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "GET {path} must be forbidden for guest");
        }
        let (st, _) = call(
            guest.clone(),
            Request::put("/v1/player/speed")
                .header("content-type", "application/json")
                .body(Body::from(json!({"speed": "fast"}).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "PUT /v1/player/speed must be forbidden for guest");
        let (st, _) = call(
            guest.clone(),
            Request::put("/v1/player/output")
                .header("content-type", "application/json")
                .body(Body::from(json!({"output": "local:default"}).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "PUT /v1/player/output must be forbidden for guest");

        // Personal mixes / My Wave / Liked playback must return 403 for Guest.
        for body in [
            json!({"kind": "wave"}),
            json!({"kind": "part", "id": "0"}),
            json!({"kind": "liked"}),
            json!({"kind": "playlist", "id": "liked"}),
            json!({"query": "моя волна"}),
            json!({"query": "доброе утро"}),
            json!({"query": "любимые"}),
            json!({"kind": "track", "id": t1.id.to_string(), "output": "local:default"}),
        ] {
            let (st, _) = call(
                guest.clone(),
                Request::post("/v1/player/play")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
            assert_eq!(st, StatusCode::FORBIDDEN, "POST /v1/player/play {body} must be forbidden for guest");
        }

        // Guest catalog browse works cleanly with liked scrubbed and Liked playlist hidden.
        let (st, v) = call(guest.clone(), Request::get("/v1/playlists").body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let pls = v.as_array().unwrap();
        assert_eq!(pls.len(), 1);
        assert_eq!(pls[0]["id"], pl.id.to_string());

        let (st, v) = call(guest.clone(), Request::get("/v1/albums?local_only=1").body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["total"], 1);
        assert_eq!(v["albums"][0]["id"], rel.id.to_string());
        assert_eq!(v["albums"][0]["liked"], false);

        let (st, v) = call(guest.clone(), Request::get("/v1/artists").body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["total"], 1);
        assert_eq!(v["artists"][0]["id"], art.id.to_string());
        assert_eq!(v["artists"][0]["liked"], false);

        let (st, v) = call(guest.clone(), Request::get("/v1/tracks?local_only=1").body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["total"], 1);
        assert_eq!(v["tracks"][0]["id"], t1.id.to_string());
        assert_eq!(v["tracks"][0]["liked"], false);

        let (st, v) = call(guest.clone(), Request::get(format!("/v1/tracks/{}", t1.id)).body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["liked"], false);

        let (st, v) = call(guest.clone(), Request::get(format!("/v1/albums/{}", rel.id)).body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["album"]["liked"], false);
        assert_eq!(v["tracks"][0]["liked"], false);

        let (st, v) = call(guest.clone(), Request::get(format!("/v1/artists/{}", art.id)).body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["artist"]["liked"], false);
        assert_eq!(v["albums"][0]["liked"], false);

        let (st, v) = call(guest.clone(), Request::get("/v1/lyrics/search?q=%D0%BA%D0%B0%D1%80%D0%BC%D0%B0%D0%BD%D0%B5").body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["hits"][0]["liked"], false);

        // Owner still sees Liked playlist, likes, and stats.
        let (st, v) = call(owner.clone(), Request::get("/v1/playlists").body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v.as_array().unwrap().len(), 2);
        let (st, v) = call(owner.clone(), Request::get(format!("/v1/tracks/{}", t1.id)).body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["liked"], true);
        let (st, _) = call(owner, Request::get("/v1/stats/health").body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK);

        drop(rt);
    }
}
