//! ListenBrainz: open data of its listeners' sessions (the graph of similar
//! music). The labs need no key; the popularity wants
//! the user's own free token since autumn 2026 (it answers 401 without
//! one), sent as `Authorization: Token …` with every request when set.
//!
//! * `labs.api.listenbrainz.org/similar-artists/json` and
//!   `similar-recordings/json`: the artists and recordings heard in the
//!   same sessions as an artist or recording (by MusicBrainz id), the most
//!   first;
//! * `api.listenbrainz.org/1/popularity/top-recordings-for-artist/<mbid>`:
//!   an artist's recordings by how many listen to them (with the token).
//!
//! An id ListenBrainz does not know answers an empty list (some of its
//! labs answer 400 for it).

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{MetadataError, Result};
use crate::http::{Http, Service, base_url, build_url};

/// A track payload submitted to scrobbling services (ListenBrainz / Last.fm).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleTrack {
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    pub duration_ms: Option<u32>,
    /// Unix timestamp in seconds when playback started.
    pub started_unix_s: i64,
}

const LABS_BASE: &str = "https://labs.api.listenbrainz.org/";
const API_BASE: &str = "https://api.listenbrainz.org/1/";
/// The labs' datasets the lists come from.
const ARTISTS_ALGORITHM: &str = "session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30";
const RECORDINGS_ALGORITHM: &str = "session_based_days_9000_session_300_contribution_5_threshold_15_limit_50_skip_30";

/// One entry of a list: its MusicBrainz id, name and artist (a
/// recording's), as ListenBrainz gives them.
#[derive(Clone, Debug, PartialEq)]
pub struct Similar {
    pub mbid: String,
    pub name: String,
    pub artist: String,
    pub score: f32,
}

#[derive(Clone)]
pub struct ListenBrainz {
    http: Http,
    labs: Url,
    api: Url,
    /// The user's token, if any.
    token: Option<String>,
}

// The token is a secret: never print it.
impl std::fmt::Debug for ListenBrainz {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListenBrainz")
            .field("labs", &self.labs.as_str())
            .field("api", &self.api.as_str())
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

#[derive(Deserialize)]
struct RawArtist {
    artist_mbid: String,
    name: String,
    #[serde(default)]
    score: f32,
}

#[derive(Deserialize)]
struct RawRecording {
    recording_mbid: String,
    #[serde(default)]
    recording_name: String,
    #[serde(default, alias = "artist_name")]
    artist_credit_name: String,
    #[serde(default, alias = "total_listen_count")]
    score: f32,
}

fn mbid_ok(mbid: &str) -> Result<()> {
    if mbid.len() == 36 && mbid.chars().all(|c| c == '-' || c.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(MetadataError::InvalidArgument(format!("not a MusicBrainz id: {mbid:?}")))
    }
}

/// An id it does not know is an empty list.
fn unknown_is_empty<T>(r: Result<Vec<T>>) -> Result<Vec<T>> {
    match r {
        Err(MetadataError::NotFound | MetadataError::Status { status: 400, .. }) => Ok(Vec::new()),
        other => other,
    }
}

impl ListenBrainz {
    pub fn new(http: Http) -> Self {
        Self { http, labs: base_url(LABS_BASE).expect("valid"), api: base_url(API_BASE).expect("valid"), token: None }
    }

    /// Points the client at other servers (tests).
    pub fn with_base_urls(http: Http, labs: &str, api: &str) -> Result<Self> {
        Ok(Self { http, labs: base_url(labs)?, api: base_url(api)?, token: None })
    }

    /// The client with the user's token (none or empty: without one).
    #[must_use]
    pub fn with_token(mut self, token: Option<&str>) -> Self {
        self.token = token.map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
        self
    }

    /// Whether a token is set: the popularity is asked only with one.
    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, url: Url) -> Result<T> {
        let auth = self.token.as_ref().map(|t| format!("Token {t}"));
        self.http.get_json_auth(Service::ListenBrainz, url, auth.as_deref()).await
    }

    /// The artists heard with the artist `mbid`, the most first.
    pub async fn similar_artists(&self, mbid: &str) -> Result<Vec<Similar>> {
        mbid_ok(mbid)?;
        let url = build_url(&self.labs, "similar-artists/json", &[("artist_mbids", mbid), ("algorithm", ARTISTS_ALGORITHM)])?;
        let raw: Result<Vec<RawArtist>> = self.get(url).await;
        Ok(unknown_is_empty(raw)?
            .into_iter()
            .filter(|a| a.artist_mbid != mbid)
            .map(|a| Similar { mbid: a.artist_mbid, name: a.name, artist: String::new(), score: a.score })
            .collect())
    }

    /// The recordings heard with the recording `mbid`, the most first.
    pub async fn similar_recordings(&self, mbid: &str) -> Result<Vec<Similar>> {
        mbid_ok(mbid)?;
        let url = build_url(&self.labs, "similar-recordings/json", &[("recording_mbids", mbid), ("algorithm", RECORDINGS_ALGORITHM)])?;
        let raw: Result<Vec<RawRecording>> = self.get(url).await;
        Ok(unknown_is_empty(raw)?.into_iter().filter(|r| r.recording_mbid != mbid).map(recording).collect())
    }

    /// The recordings of the artist `mbid` by how many listen to them.
    pub async fn top_recordings(&self, mbid: &str) -> Result<Vec<Similar>> {
        mbid_ok(mbid)?;
        let url = build_url(&self.api, &format!("popularity/top-recordings-for-artist/{mbid}"), &[])?;
        let raw: Result<Vec<RawRecording>> = self.get(url).await;
        Ok(unknown_is_empty(raw)?.into_iter().map(recording).collect())
    }

    /// Submits a `playing_now` notification to ListenBrainz. Requires a token.
    pub async fn submit_playing_now(&self, track: &ScrobbleTrack) -> Result<()> {
        self.submit_listen_kind("playing_now", track).await
    }

    /// Submits a completed listen (`single`) to ListenBrainz. Requires a token.
    pub async fn submit_listen(&self, track: &ScrobbleTrack) -> Result<()> {
        self.submit_listen_kind("single", track).await
    }

    async fn submit_listen_kind(&self, listen_type: &str, track: &ScrobbleTrack) -> Result<()> {
        let Some(token) = self.token.as_deref() else {
            return Err(MetadataError::InvalidArgument("ListenBrainz token is missing".into()));
        };
        let url = build_url(&self.api, "submit-listens", &[])?;
        let body = build_listen_payload(listen_type, track);
        let auth = format!("Token {token}");
        let _ = self.http.post_json_auth(Service::ListenBrainz, url, Some(&auth), &body).await?;
        Ok(())
    }
}

fn build_listen_payload(listen_type: &str, track: &ScrobbleTrack) -> serde_json::Value {
    let mut additional = serde_json::Map::new();
    additional.insert("media_player".into(), serde_json::Value::String("music.nikgob".into()));
    if let Some(ms) = track.duration_ms {
        additional.insert("duration_ms".into(), serde_json::Value::Number(serde_json::Number::from(ms)));
    }
    let mut meta = serde_json::Map::new();
    meta.insert("artist_name".into(), serde_json::Value::String(track.artist.clone()));
    meta.insert("track_name".into(), serde_json::Value::String(track.title.clone()));
    if let Some(alb) = track.album.as_deref().filter(|a| !a.trim().is_empty()) {
        meta.insert("release_name".into(), serde_json::Value::String(alb.to_owned()));
    }
    meta.insert("additional_info".into(), serde_json::Value::Object(additional));
    let mut item = serde_json::Map::new();
    if listen_type == "single" {
        item.insert("listened_at".into(), serde_json::Value::Number(serde_json::Number::from(track.started_unix_s)));
    }
    item.insert("track_metadata".into(), serde_json::Value::Object(meta));
    serde_json::json!({
        "listen_type": listen_type,
        "payload": [serde_json::Value::Object(item)],
    })
}

fn recording(r: RawRecording) -> Similar {
    Similar { mbid: r.recording_mbid, name: r.recording_name, artist: r.artist_credit_name, score: r.score }
}

/// Whether a ListenBrainz submission error is permanent (bad payload or invalid/unauthorized token)
/// and should not be retried.
pub fn is_permanent_error(err: &MetadataError) -> bool {
    matches!(
        err,
        MetadataError::InvalidArgument(_)
            | MetadataError::Status {
                status: 400 | 401 | 403,
                ..
            }
    )
}

/// Whether a ListenBrainz submission error indicates an invalid or unauthorized token.
pub fn is_auth_error(err: &MetadataError) -> bool {
    matches!(
        err,
        MetadataError::Status {
            status: 401 | 403,
            ..
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listen_payload_formats_now_playing_and_single() {
        let track = ScrobbleTrack {
            artist: "Кино".into(),
            title: "Группа крови".into(),
            album: Some("Группа крови".into()),
            duration_ms: Some(285_000),
            started_unix_s: 1_700_000_000,
        };
        let np = build_listen_payload("playing_now", &track);
        assert_eq!(np["listen_type"], "playing_now");
        assert!(np["payload"][0].get("listened_at").is_none());
        assert_eq!(np["payload"][0]["track_metadata"]["artist_name"], "Кино");

        let single = build_listen_payload("single", &track);
        assert_eq!(single["listen_type"], "single");
        assert_eq!(single["payload"][0]["listened_at"], 1_700_000_000);
        assert_eq!(single["payload"][0]["track_metadata"]["release_name"], "Группа крови");
    }

    #[test]
    fn permanent_and_auth_error_classification() {
        for status in [400, 401, 403] {
            let err = MetadataError::Status { status, body: String::new() };
            assert!(is_permanent_error(&err));
            assert_eq!(is_auth_error(&err), status != 400);
        }
        assert!(is_permanent_error(&MetadataError::InvalidArgument("missing".into())));
        assert!(!is_permanent_error(&MetadataError::Status { status: 503, body: String::new() }));
        assert!(!is_permanent_error(&MetadataError::Network("timeout".into())));
        assert!(!is_permanent_error(&MetadataError::RateLimited(None)));
    }
}
