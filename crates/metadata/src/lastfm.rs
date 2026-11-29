//! Last.fm: similar tracks and artists from its scrobbles
//! (`track.getSimilar`, `artist.getSimilar`) and an artist's tracks by its
//! listeners (`artist.getTopTracks`), only with the user's own free
//! API key (Settings, settings.toml; empty by default). The key is a query
//! parameter: it never reaches a log (errors carry no URL).

use serde::Deserialize;
use url::Url;

use crate::error::{MetadataError, Result};
use crate::http::{Http, Service, base_url, build_url, parse_json};

const DEFAULT_BASE: &str = "https://ws.audioscrobbler.com/2.0/";
/// Entries asked of a list.
const LIMIT: &str = "50";
/// Last.fm's error for what it does not know.
const NOT_FOUND: i64 = 6;

/// One similar track or artist.
#[derive(Clone, Debug, PartialEq)]
pub struct LastFmSimilar {
    pub name: String,
    /// A track's artist; empty for an artist.
    pub artist: String,
    pub mbid: Option<String>,
    /// Last.fm's `match`, 0…1 (a top track's listeners).
    pub score: f32,
}

#[derive(Clone)]
pub struct LastFm {
    http: Http,
    base: Url,
    key: String,
    secret: Option<String>,
    session_key: Option<String>,
}

impl std::fmt::Debug for LastFm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastFm")
            .field("base", &self.base.as_str())
            .field("key", &"<redacted>")
            .field("has_secret", &self.secret.is_some())
            .field("has_session", &self.session_key.is_some())
            .finish()
    }
}

#[derive(Debug, Deserialize)]
struct RawArtistRef {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct RawEntry {
    name: String,
    #[serde(default)]
    mbid: Option<String>,
    #[serde(default, rename = "match", deserialize_with = "number")]
    score: f32,
    /// A top track's listeners.
    #[serde(default, deserialize_with = "number")]
    listeners: f32,
    #[serde(default)]
    artist: Option<RawArtistRef>,
}

#[derive(Debug, Deserialize)]
struct RawTracks {
    #[serde(default)]
    track: Vec<RawEntry>,
}

#[derive(Debug, Deserialize)]
struct RawArtists {
    #[serde(default)]
    artist: Vec<RawEntry>,
}

#[derive(Debug, Deserialize)]
struct RawAnswer {
    #[serde(default)]
    error: Option<i64>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    similartracks: Option<RawTracks>,
    #[serde(default)]
    similarartists: Option<RawArtists>,
    #[serde(default)]
    toptracks: Option<RawTracks>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    session: Option<RawSession>,
}

#[derive(Debug, Deserialize)]
struct RawSession {
    name: String,
    key: String,
}

/// Last.fm writes numbers as numbers or as strings.
fn number<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<f32, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum N {
        F(f32),
        S(String),
    }
    Ok(match N::deserialize(d)? {
        N::F(x) => x,
        N::S(s) => s.trim().parse().unwrap_or(0.0),
    })
}

impl LastFm {
    /// A client with the user's key; none for an empty key.
    pub fn new(http: Http, key: &str) -> Option<Self> {
        Self::with_base_url(http, DEFAULT_BASE, key).ok().flatten()
    }

    /// Points the client at another server (tests).
    pub fn with_base_url(http: Http, base: &str, key: &str) -> Result<Option<Self>> {
        let key = key.trim();
        if key.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self { http, base: base_url(base)?, key: key.to_owned(), secret: None, session_key: None }))
    }

    /// Attaches API shared secret and optional user session key for signed scrobbling requests.
    #[must_use]
    pub fn with_auth(mut self, secret: Option<&str>, session_key: Option<&str>) -> Self {
        self.secret = secret.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        self.session_key = session_key.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        self
    }

    /// URL where the user authorizes the token in their browser.
    pub fn auth_url(&self, token: &str) -> String {
        let mut url = Url::parse("https://www.last.fm/api/auth/").expect("valid Last.fm auth URL");
        url.query_pairs_mut()
            .append_pair("api_key", &self.key)
            .append_pair("token", token);
        url.into()
    }

    async fn ask_signed(&self, params: &[(&str, &str)], post: bool) -> Result<RawAnswer> {
        let Some(secret) = self.secret.as_deref() else {
            return Err(MetadataError::InvalidArgument("Last.fm API secret is missing".into()));
        };
        let mut signed: Vec<(&str, &str)> = vec![("api_key", self.key.as_str())];
        signed.extend_from_slice(params);
        let sig = api_sig(&signed, secret);
        signed.push(("api_sig", sig.as_str()));
        signed.push(("format", "json"));
        let res = if post {
            self.http.post_form(Service::LastFm, self.base.clone(), &signed).await
        } else {
            let url = build_url(&self.base, "", &signed)?;
            self.http.get_body(Service::LastFm, url).await
        };
        decode_lastfm_response(res, false)
    }

    /// Step 1 of Last.fm desktop auth: fetches a temporary unauthorized token.
    pub async fn get_token(&self) -> Result<String> {
        let a = self.ask_signed(&[("method", "auth.getToken")], false).await?;
        a.token
            .filter(|t| !t.is_empty())
            .ok_or_else(|| MetadataError::Parse("Last.fm auth.getToken returned no token".into()))
    }

    /// Step 2 of Last.fm desktop auth: exchanges an approved token for `(session_key, username)`.
    pub async fn get_session(&self, token: &str) -> Result<(String, String)> {
        let a = self.ask_signed(&[("method", "auth.getSession"), ("token", token)], false).await?;
        let s = a.session.ok_or_else(|| MetadataError::Parse("Last.fm auth.getSession returned no session".into()))?;
        Ok((s.key, s.name))
    }

    /// Sends `track.updateNowPlaying` to Last.fm. Requires API key, secret, and session key.
    pub async fn update_now_playing(&self, track: &crate::listenbrainz::ScrobbleTrack) -> Result<()> {
        let Some(sk) = self.session_key.as_deref() else {
            return Err(MetadataError::InvalidArgument("Last.fm session key is missing".into()));
        };
        let dur_s = track.duration_ms.map(|ms| (ms / 1000).to_string());
        let mut params: Vec<(&str, &str)> = vec![
            ("method", "track.updateNowPlaying"),
            ("sk", sk),
            ("artist", track.artist.as_str()),
            ("track", track.title.as_str()),
        ];
        if let Some(alb) = track.album.as_deref().filter(|a| !a.trim().is_empty()) {
            params.push(("album", alb));
        }
        if let Some(d) = dur_s.as_deref() {
            params.push(("duration", d));
        }
        let _ = self.ask_signed(&params, true).await?;
        Ok(())
    }

    /// Sends `track.scrobble` to Last.fm. Requires API key, secret, and session key.
    pub async fn scrobble(&self, track: &crate::listenbrainz::ScrobbleTrack) -> Result<()> {
        let Some(sk) = self.session_key.as_deref() else {
            return Err(MetadataError::InvalidArgument("Last.fm session key is missing".into()));
        };
        let ts = track.started_unix_s.to_string();
        let dur_s = track.duration_ms.map(|ms| (ms / 1000).to_string());
        let mut params: Vec<(&str, &str)> = vec![
            ("method", "track.scrobble"),
            ("sk", sk),
            ("artist", track.artist.as_str()),
            ("track", track.title.as_str()),
            ("timestamp", ts.as_str()),
        ];
        if let Some(alb) = track.album.as_deref().filter(|a| !a.trim().is_empty()) {
            params.push(("album", alb));
        }
        if let Some(d) = dur_s.as_deref() {
            params.push(("duration", d));
        }
        let _ = self.ask_signed(&params, true).await?;
        Ok(())
    }

    async fn ask(&self, params: &[(&str, &str)]) -> Result<RawAnswer> {
        let mut all: Vec<(&str, &str)> = vec![("api_key", self.key.as_str()), ("format", "json"), ("autocorrect", "1"), ("limit", LIMIT)];
        all.extend_from_slice(params);
        let url = build_url(&self.base, "", &all)?;
        let res = self.http.get_body(Service::LastFm, url).await;
        decode_lastfm_response(res, true)
    }

    /// The tracks like `title` by `artist`, the most first.
    pub async fn similar_tracks(&self, artist: &str, title: &str) -> Result<Vec<LastFmSimilar>> {
        let a = self.ask(&[("method", "track.getsimilar"), ("artist", artist), ("track", title)]).await?;
        Ok(a.similartracks
            .map(|l| l.track)
            .unwrap_or_default()
            .into_iter()
            .map(|e| LastFmSimilar {
                artist: e.artist.map(|a| a.name).unwrap_or_default(),
                name: e.name,
                mbid: e.mbid.filter(|m| !m.is_empty()),
                score: e.score,
            })
            .collect())
    }

    /// The tracks of `artist` by how many listen to them, the most first.
    pub async fn top_tracks(&self, artist: &str) -> Result<Vec<LastFmSimilar>> {
        let a = self.ask(&[("method", "artist.gettoptracks"), ("artist", artist)]).await?;
        Ok(a.toptracks
            .map(|l| l.track)
            .unwrap_or_default()
            .into_iter()
            .map(|e| LastFmSimilar {
                artist: e.artist.map(|a| a.name).unwrap_or_default(),
                name: e.name,
                mbid: e.mbid.filter(|m| !m.is_empty()),
                score: e.listeners,
            })
            .collect())
    }

    /// The artists like `artist`, the most first.
    pub async fn similar_artists(&self, artist: &str) -> Result<Vec<LastFmSimilar>> {
        let a = self.ask(&[("method", "artist.getsimilar"), ("artist", artist)]).await?;
        Ok(a.similarartists
            .map(|l| l.artist)
            .unwrap_or_default()
            .into_iter()
            .map(|e| LastFmSimilar { name: e.name, artist: String::new(), mbid: e.mbid.filter(|m| !m.is_empty()), score: e.score })
            .collect())
    }
}

/// Decodes a Last.fm HTTP result: on non-2xx responses, extracts structured
/// Last.fm JSON error codes when present, and otherwise preserves the original
/// [`MetadataError::Status`] (e.g. HTML 502 gateway errors) instead of losing
/// the HTTP status to a JSON parse error.
fn decode_lastfm_response(res: Result<Vec<u8>>, allow_not_found: bool) -> Result<RawAnswer> {
    match res {
        Ok(body) => {
            let answer: RawAnswer = parse_json(&body)?;
            match answer.error {
                None => Ok(answer),
                Some(NOT_FOUND) if allow_not_found => Ok(answer),
                Some(code) => Err(MetadataError::Service(format!(
                    "Last.fm error {code}: {}",
                    answer.message.unwrap_or_default()
                ))),
            }
        }
        Err(MetadataError::Status { status, body }) => {
            if let Ok(answer) = parse_json::<RawAnswer>(body.as_bytes()) {
                match answer.error {
                    Some(NOT_FOUND) if allow_not_found => return Ok(answer),
                    Some(code) => {
                        return Err(MetadataError::Service(format!(
                            "Last.fm error {code}: {}",
                            answer.message.unwrap_or_default()
                        )));
                    }
                    None => {}
                }
            }
            Err(MetadataError::Status { status, body })
        }
        Err(e) => Err(e),
    }
}

/// Extracts the numeric Last.fm error code from a [`MetadataError::Service`]
/// returned by [`LastFm`], if present.
pub fn error_code(err: &MetadataError) -> Option<i64> {
    let MetadataError::Service(msg) = err else {
        return None;
    };
    let rest = msg.strip_prefix("Last.fm error ")?;
    rest.split(':').next()?.trim().parse().ok()
}

/// Computes Last.fm `api_sig`: parameters sorted alphabetically by key
/// (excluding `format` and `callback`), concatenated as `key+value`, followed by
/// `secret`, hashed with MD5 (hex lowercase).
pub fn api_sig(params: &[(&str, &str)], secret: &str) -> String {
    let mut sorted: Vec<(&str, &str)> = params
        .iter()
        .copied()
        .filter(|(k, _)| *k != "format" && *k != "callback")
        .collect();
    sorted.sort_by_key(|(k, _)| *k);
    let mut buf = String::new();
    for (k, v) in sorted {
        buf.push_str(k);
        buf.push_str(v);
    }
    buf.push_str(secret);
    md5_hex(buf.as_bytes())
}

/// Pure-Rust RFC 1321 MD5 hex digest (used strictly for Last.fm API signatures).
fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5,  9, 14, 20, 5,  9, 14, 20, 5,  9, 14, 20, 5,  9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (0x6745_2301u32, 0xefcd_ab89u32, 0x98ba_dcfeu32, 0x1032_5476u32);
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            m[i] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let tmp = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(tmp.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for w in [a0, b0, c0, d0] {
        for byte in w.to_le_bytes() {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
    }

    #[test]
    fn api_sig_sorts_keys_and_excludes_format() {
        let sig1 = api_sig(&[("method", "auth.getToken"), ("api_key", "key123"), ("format", "json")], "sec456");
        let sig2 = api_sig(&[("api_key", "key123"), ("method", "auth.getToken")], "sec456");
        assert_eq!(sig1, sig2);
        assert_eq!(sig1, md5_hex(b"api_keykey123methodauth.getTokensec456"));
    }

    #[test]
    fn auth_url_percent_encodes_key_and_token() {
        let http = Http::new(&crate::MetadataConfig::new("test@example.com")).unwrap();
        let lfm = LastFm::new(http, "k&bad=1 #x").unwrap();
        let raw = lfm.auth_url("tok&evil=2#frag /+");
        let parsed = Url::parse(&raw).unwrap();
        assert_eq!(parsed.scheme(), "https");
        assert_eq!(parsed.host_str(), Some("www.last.fm"));
        let pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("api_key".to_owned(), "k&bad=1 #x".to_owned()),
                ("token".to_owned(), "tok&evil=2#frag /+".to_owned()),
            ]
        );
        assert!(!raw.contains("&bad=1"));
        assert!(!raw.contains("&evil=2"));
    }

    #[test]
    fn decode_response_preserves_http_status_on_html_and_extracts_long_json_error() {
        let html_err = decode_lastfm_response(
            Err(MetadataError::Status {
                status: 502,
                body: "<html>502 Bad Gateway</html>".into(),
            }),
            false,
        )
        .unwrap_err();
        assert!(matches!(html_err, MetadataError::Status { status: 502, .. }));

        let long_msg = "m".repeat(250);
        let json_body = format!(r#"{{"message":"{long_msg}","error":9}}"#);
        let api_err = decode_lastfm_response(
            Err(MetadataError::Status {
                status: 403,
                body: json_body,
            }),
            false,
        )
        .unwrap_err();
        assert_eq!(error_code(&api_err), Some(9));
    }
}
