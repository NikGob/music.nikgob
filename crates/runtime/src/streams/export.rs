//! Reading the services' export files (cold start):
//! a folder or a `.zip` (or a folder of `.zip`s, as Google Takeout splits
//! big exports), recognised by file name and structure rather than by exact
//! folder names, since Takeout localises those.
//!
//! | File | What it gives |
//! |---|---|
//! | `Streaming_History_Audio_*.json`, `endsong_*.json` (Spotify Extended Streaming History) | plays with the track uri |
//! | `StreamingHistory*.json` (Spotify Account data; `_podcast_` / `_video_` ones skipped) | plays by artist + title, used only when no extended history is in the same export |
//! | `YourLibrary.json` (Spotify Account data) | liked tracks (`tracks[]`) |
//! | `Playlist*.json` (Spotify Account data) | playlists with their tracks |
//! | any `.json` under a `YouTube…` folder (or called `watch-history.json` / `история просмотра.json` anywhere) that is a list of `{header: "YouTube Music", titleUrl: …watch?v=…, time}` | YouTube Music plays |
//! | any `.html` that is a My Activity page (`watch-history.html`, Takeout's default format): `outer-cell` entries headed «YouTube Music» | YouTube Music plays |
//! | `.csv` in a playlist folder under a `YouTube…` folder (`playlists/`, `плейлисты/`), or any `.csv` headed `Video ID,Playlist Video Creation Timestamp` | playlists by video id; the liked-music one ([`LIKED_NAMES`]) gives likes, «Watch later» ([`WATCH_LATER_NAMES`]) is left out |
//! | a `.csv` headed `Playlist ID,…,Playlist Title (Original),…` (`playlists.csv`) | the names and ids of the playlists above |
//! | a `.csv` headed `Video ID,Song Title,Album Title,Artist Name 1,…` (`music library songs.csv`) | the songs saved in the library, with their titles, albums and artists: no likes ([`ExportData::saved`]) |
//!
//! CSV and HTML files are told by their first line / bytes, so loose files
//! (no `Takeout/YouTube…` folders around them, the « (1)» a browser adds to
//! a name downloaded twice) work too, and anything else with those
//! extensions (a game's save, the search history) is skipped.
//! Entries of plain YouTube (header «YouTube») are read as plays too, and
//! their videos remembered ([`ExportData::plain_watched`]): the import
//! keeps of either kind only what is music ([`is_music_play`])
//! and tells playlists of music from playlists of
//! videos by them. A history that does not say how a play ended (YouTube's)
//! gets the end its gap to the next entry tells ([`infer_outcomes`]).
//!
//! Everything here is plain parsing, without the library or the network;
//! the cold-start import ([`super::cold`]) turns the result into tracks,
//! events, likes and playlists.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use nikgob_core::i18n::Locale;
use nikgob_core::model::UnixMs;
use nikgob_core::streaming::Service;
use serde_json::Value;

/// Plays shorter than this count as skipped.
pub(crate) const SKIP_BELOW_MS: u64 = 30_000;
/// Export files bigger than this are not read (an export file is a few MB).
const MAX_FILE: u64 = 512 << 20;
/// Total uncompressed bytes allowed across all entries read from one `.zip`.
const MAX_ZIP_TOTAL: u64 = 1024 << 20;

/// Names (folded, as the CSV file is called without `.csv` / `-videos`) of
/// the YouTube Music playlist of liked songs in Takeout, in the languages
/// seen so far. Matching is exact after folding.
pub(crate) const LIKED_NAMES: &[&str] = &[
    "liked music",
    "liked songs",
    "понравившаяся музыка",
    "понравилось",
    "мне понравилось",
    "понравившиеся треки",
    "любимая музыка",
    "понравившееся",
    "вподобана музика",
    "música que me gusta",
    "musique que j'aime",
    "titres likés",
    "musik, die ich mag",
    "mag ich",
];

/// Names (folded) of regular YouTube's «Liked videos» (`LL`) playlist, which
/// holds all liked videos (not only music) and requires independent musical
/// evidence before entering music likes or confirmed music ids.
pub(crate) const LIKED_VIDEOS_NAMES: &[&str] = &[
    "liked videos",
    "понравившиеся видео",
    "вподобані відео",
    "videos que me gustan",
    "vidéos j'aime",
    "positiv bewertete videos",
    "video piaciuti",
    "vídeos marcados com gostei",
    "filmy, które mi się podobają",
    "高く評価した動画",
    "좋아요 표시한 동영상",
];

/// Names (folded) of YouTube's «Watch later» list, which is not music and
/// is not imported (its id is `WL` where a file names it).
pub(crate) const WATCH_LATER_NAMES: &[&str] = &[
    "watch later",
    "смотреть позже",
    "посмотреть позже",
    "переглянути пізніше",
    "später ansehen",
    "à regarder plus tard",
    "ver más tarde",
    "guarda più tardi",
    "assistir mais tarde",
    "do obejrzenia",
    "あとで見る",
    "나중에 볼 동영상",
];

/// Bytes read from a CSV or HTML file to tell what it is.
const HEAD: u64 = 64 << 10;

/// A track as an export file names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) service: Service,
    /// Spotify track id / YouTube video id, when the file has it.
    pub(crate) id: Option<String>,
    /// Empty when the file does not say (a YouTube playlist lists ids only).
    pub(crate) title: String,
    pub(crate) artist: String,
    /// The other artists of the credit, when the file lists them apart.
    pub(crate) featured: Vec<String>,
    pub(crate) album: Option<String>,
}

impl Item {
    fn new(service: Service, id: Option<String>, title: &str, artist: &str, album: Option<&str>) -> Self {
        Self {
            service,
            id: id.filter(|i| !i.is_empty()),
            title: title.trim().to_owned(),
            artist: artist.trim().to_owned(),
            featured: Vec::new(),
            album: album.map(str::trim).filter(|a| !a.is_empty()).map(str::to_owned),
        }
    }
}

/// How a play ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Complete,
    Skip,
    /// The file does not say (YouTube history).
    Unknown,
}

/// Timestamp precision of an imported play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PlayPrecision {
    /// Millisecond / exact precision (Spotify Extended Streaming History, YouTube Takeout JSON).
    #[default]
    Exact,
    /// Second-precision timestamp (YouTube Takeout HTML My Activity).
    Second,
    /// Minute-precision UTC `endTime` (Spotify Account Data `StreamingHistory_music_*.json`).
    Minute,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Play {
    pub(crate) item: Item,
    /// When it started (unix ms).
    pub(crate) start_ms: UnixMs,
    /// How long it played, when the file says.
    pub(crate) ms_played: Option<u64>,
    pub(crate) outcome: Outcome,
    /// An entry of a watch history: where it was watched and by whom.
    pub(crate) watched: Option<Watched>,
    /// Timestamp granularity of the export entry.
    pub(crate) precision: PlayPrecision,
}

/// What a watch history's entry says beyond the video.
pub(crate) type Watched = nikgob_import::TakeoutWatchMeta;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExportPlaylist {
    pub(crate) service: Service,
    pub(crate) name: String,
    /// The playlist's id in the service, when the file has it.
    pub(crate) remote: Option<String>,
    pub(crate) items: Vec<Item>,
    /// Explicitly user-curated music playlist (e.g. M3U/M3U8), never filtered by YouTube video heuristics.
    pub(crate) explicit_music: bool,
}

/// What an export holds.
#[derive(Clone, Debug, Default)]
pub(crate) struct ExportData {
    pub(crate) plays: Vec<Play>,
    pub(crate) likes: Vec<Item>,
    /// Saved albums from Spotify `YourLibrary.json`.
    pub(crate) albums: Vec<nikgob_import::SpotifyAlbumEntry>,
    /// Followed artists from Spotify `YourLibrary.json` and `Follow.json`.
    pub(crate) artists: Vec<nikgob_import::SpotifyArtistEntry>,
    /// Songs saved in the service's library (YouTube Music's «music library
    /// songs»): no likes, what the user keeps there teaches the taste only.
    /// Liked ones are in [`Self::likes`] alone.
    pub(crate) saved: Vec<Item>,
    /// Entries from regular YouTube «Liked videos» (`LL`): kept separate from
    /// YouTube Music's `LM` likes so non-music videos require independent
    /// musical evidence before entering likes or listening history.
    pub(crate) liked_video_candidates: Vec<Item>,
    pub(crate) playlists: Vec<ExportPlaylist>,
    /// YouTube videos watched on plain YouTube (not YouTube Music).
    pub(crate) plain_watched: HashSet<String>,
    /// Counts of ads, Shorts, and deleted entries filtered while parsing Takeout watch history.
    pub(crate) takeout_stats: nikgob_import::TakeoutParseStats,
    /// The files that were recognised and read (paths inside the export).
    pub(crate) files: Vec<String>,
    /// Recognised files that could not be read, with the reason.
    pub(crate) problems: Vec<String>,
}

impl ExportData {
    pub(crate) fn is_empty(&self) -> bool {
        self.plays.is_empty()
            && self.likes.is_empty()
            && self.liked_video_candidates.is_empty()
            && self.albums.is_empty()
            && self.artists.is_empty()
            && self.saved.is_empty()
            && self.playlists.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Extended,
    OldHistory,
    Library,
    SpotifyFollow,
    SpotifyPlaylists,
    /// A JSON under a YouTube folder: a watch history if its content says so.
    YoutubeJson,
    /// An HTML file: a My Activity page if its content says so.
    YoutubeHtml,
    YoutubePlaylist,
    /// A CSV elsewhere: what it is depends on its header ([`csv_kind`]).
    Csv,
    /// `playlists.csv`: playlist ids and names.
    PlaylistIndex,
    /// `music library songs.csv`.
    MusicLibrary,
    /// Standard `.m3u` / `.m3u8` playlist file.
    M3uPlaylist,
}

/// Lower case, `ё` → `е`, trimmed.
fn fold(s: &str) -> String {
    nikgob_library::fold(s.trim())
}

/// What a file is, from its path inside the export (`/` separated).
fn kind_of(path: &str) -> Option<Kind> {
    let lower = fold(path);
    let mut parts: Vec<&str> = lower.split('/').filter(|p| !p.is_empty()).collect();
    let name = parts.pop()?;
    let in_youtube = parts.iter().any(|p| p.contains("youtube"));
    if let Some(stem) = name.strip_suffix(".json") {
        let base = without_copy_number(stem);
        if base.starts_with("streaming_history_audio") || base.starts_with("endsong") {
            return Some(Kind::Extended);
        }
        if base.starts_with("streaming_history_") {
            return None; // video / podcast parts of the extended history
        }
        if base.starts_with("streaminghistory") {
            return (!base.contains("podcast") && !base.contains("video") && !base.contains("audiobook"))
                .then_some(Kind::OldHistory);
        }
        if base == "yourlibrary" {
            return Some(Kind::Library);
        }
        if base == "follow" {
            return Some(Kind::SpotifyFollow);
        }
        if nikgob_import::is_takeout_search_history_stem(base) {
            return None;
        }
        if in_youtube || nikgob_import::is_takeout_watch_history_stem(base) {
            return Some(Kind::YoutubeJson);
        }
        if base.starts_with("playlist") {
            return Some(Kind::SpotifyPlaylists);
        }
        return None;
    }
    if name.ends_with(".csv") {
        let dir = parts.last().copied().unwrap_or("");
        let playlist_dir = ["playlist", "плейлист", "списки", "wiedergabeliste", "lista", "liste"]
            .iter()
            .any(|w| dir.contains(w));
        return Some(if in_youtube && playlist_dir { Kind::YoutubePlaylist } else { Kind::Csv });
    }
    if let Some(stem) = name.strip_suffix(".html").or_else(|| name.strip_suffix(".htm")) {
        let base = without_copy_number(stem);
        if nikgob_import::is_takeout_search_history_stem(base) {
            return None;
        }
        return Some(Kind::YoutubeHtml);
    }
    if name.ends_with(".m3u") || name.ends_with(".m3u8") {
        return Some(Kind::M3uPlaylist);
    }
    None
}

/// What a file of kind `kind` (by its name) is after a look at its first
/// bytes; `None`: not an export file after all.
fn sniff(kind: Kind, head: &[u8]) -> Option<Kind> {
    match kind {
        Kind::Csv | Kind::YoutubePlaylist => {
            let text = String::from_utf8_lossy(strip_bom(head));
            let first = text.lines().next().unwrap_or("");
            // A playlist folder also holds the old layout, whose header is localised.
            csv_kind(first).or((kind == Kind::YoutubePlaylist).then_some(kind))
        }
        // My Activity pages are styled with Material Design Lite.
        Kind::YoutubeHtml => head.windows(4).any(|w| w == b"mdl-").then_some(kind),
        k => Some(k),
    }
}

/// What a Takeout CSV is from its header line (the newer files have the
/// same English headers in every language).
fn csv_kind(header: &str) -> Option<Kind> {
    let cols: Vec<String> = header.split(',').map(|c| fold(c.trim_matches('"'))).collect();
    let col = |i: usize| cols.get(i).map_or("", String::as_str);
    let has = |name: &str| cols.iter().any(|c| c == name);
    match col(0) {
        "video id" if has("song title") => Some(Kind::MusicLibrary),
        "video id" if col(1).starts_with("playlist video") => Some(Kind::YoutubePlaylist),
        "playlist id" if cols.iter().any(|c| c.starts_with("playlist title")) => Some(Kind::PlaylistIndex),
        // The older layout's metadata block.
        "playlist id" if col(1) == "channel id" => Some(Kind::YoutubePlaylist),
        _ => None,
    }
}

/// Shared decompression byte budget across all ZIP archives read in one export
/// import. Every decompressed byte (including header probes, rejected entries,
/// oversized reads, and partial reads ending in an error) is charged against
/// both `max_entry` and `max_total`.
pub(crate) struct ImportBudget {
    max_entry: u64,
    max_total: u64,
    total_read: u64,
    exceeded_total: bool,
}

impl ImportBudget {
    pub(crate) fn new(max_entry: u64, max_total: u64) -> Self {
        Self {
            max_entry,
            max_total,
            total_read: 0,
            exceeded_total: false,
        }
    }

    fn remaining_total(&self) -> u64 {
        self.max_total.saturating_sub(self.total_read)
    }

    fn exhausted(&self) -> bool {
        self.exceeded_total || self.total_read >= self.max_total
    }

    fn charge(&mut self, bytes: u64) {
        self.total_read = self.total_read.saturating_add(bytes);
    }
}

struct BudgetedReader<'a, R> {
    inner: R,
    budget: &'a mut ImportBudget,
    entry_read: u64,
    entry_exceeded: bool,
    total_exceeded: bool,
}

impl<'a, R: Read> BudgetedReader<'a, R> {
    fn new(inner: R, budget: &'a mut ImportBudget) -> Self {
        Self {
            inner,
            budget,
            entry_read: 0,
            entry_exceeded: false,
            total_exceeded: false,
        }
    }
}

impl<R: Read> Read for BudgetedReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.entry_exceeded {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("entry exceeds {} bytes limit", self.budget.max_entry),
            ));
        }
        if self.total_exceeded || self.budget.exceeded_total {
            self.total_exceeded = true;
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("reached {} bytes total decompression limit", self.budget.max_total),
            ));
        }
        let rem_entry = self.budget.max_entry.saturating_sub(self.entry_read);
        let rem_total = self.budget.remaining_total();
        let allowed = rem_entry.min(rem_total).saturating_add(1);
        let cap = usize::try_from(allowed).unwrap_or(usize::MAX).min(buf.len());
        let n = self.inner.read(&mut buf[..cap])?;
        if n > 0 {
            self.entry_read = self.entry_read.saturating_add(n as u64);
            self.budget.charge(n as u64);
            if self.entry_read > self.budget.max_entry {
                self.entry_exceeded = true;
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("entry exceeds {} bytes limit", self.budget.max_entry),
                ));
            }
            if self.budget.total_read > self.budget.max_total {
                self.total_exceeded = true;
                self.budget.exceeded_total = true;
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("reached {} bytes total decompression limit", self.budget.max_total),
                ));
            }
        }
        Ok(n)
    }
}

struct ExportAccumulator {
    out: ExportData,
    saved: bool,
    has_extended: bool,
    old_spotify_plays: Vec<Play>,
    old_spotify_files: Vec<String>,
    yt_playlists: Vec<Option<ExportPlaylist>>,
    index: Vec<(String, String)>,
}

impl ExportAccumulator {
    fn new(saved: bool) -> Self {
        Self {
            out: ExportData::default(),
            saved,
            has_extended: false,
            old_spotify_plays: Vec::new(),
            old_spotify_files: Vec::new(),
            yt_playlists: Vec::new(),
            index: Vec::new(),
        }
    }

    fn record_problem(&mut self, name: &str, err: impl std::fmt::Display) {
        log::warn!("export file {name}: {err}");
        self.out.problems.push(format!("{name}: {err}"));
    }

    fn process_youtube_json_reader(&mut self, name: String, reader: impl Read) {
        let plays_before = self.out.plays.len();
        let res = nikgob_import::youtube_takeout::parse_watch_history_json_reader(
            std::io::BufReader::new(reader),
            |entry| {
                let w = entry.meta;
                self.out.plays.push(Play {
                    item: Item::new(
                        Service::Youtube,
                        Some(entry.video_id),
                        &entry.title,
                        &entry.artist,
                        None,
                    ),
                    start_ms: entry.start_ms,
                    ms_played: None,
                    outcome: Outcome::Unknown,
                    watched: Some(w),
                    precision: PlayPrecision::Exact,
                });
            },
        );
        match res {
            Ok(stats) => {
                let added_entries = self.out.plays.len() > plays_before;
                for p in &self.out.plays[plays_before..] {
                    if let Some(w) = p.watched
                        && !w.music_app
                        && !w.music_url
                        && !w.topic
                        && !w.vevo
                        && !w.removed
                        && let Some(id) = &p.item.id
                    {
                        self.out.plain_watched.insert(id.clone());
                    }
                }
                self.out.takeout_stats.merge(&stats);
                let found = added_entries
                    || stats.filtered_ads > 0
                    || stats.filtered_shorts > 0
                    || stats.filtered_removed_no_url > 0;
                if found {
                    self.out.files.push(name);
                }
            }
            Err(e) => {
                self.out.plays.truncate(plays_before);
                self.record_problem(&name, e);
            }
        }
    }

    fn process_bytes(&mut self, name: String, kind: Kind, bytes: &[u8]) {
        if kind == Kind::YoutubeJson {
            self.process_youtube_json_reader(name, bytes);
            return;
        }
        if kind == Kind::OldHistory && self.has_extended {
            return;
        }
        let parsed = match kind {
            Kind::YoutubePlaylist => {
                let text = String::from_utf8_lossy(bytes);
                self.yt_playlists.push(youtube_playlist(&name, &text));
                Ok(true)
            }
            Kind::PlaylistIndex => {
                self.index.extend(playlist_index(&String::from_utf8_lossy(bytes)));
                Ok(true)
            }
            Kind::MusicLibrary if !self.saved => Ok(false),
            Kind::MusicLibrary => {
                let songs = library_songs(&String::from_utf8_lossy(bytes));
                let found = !songs.is_empty();
                self.out.saved.extend(songs);
                Ok(found)
            }
            Kind::YoutubeHtml => Ok(html_history(&String::from_utf8_lossy(bytes), &mut self.out)),
            Kind::M3uPlaylist => match m3u_playlist(&name, &String::from_utf8_lossy(strip_bom(bytes))) {
                Some(p) => {
                    merge_playlist(&mut self.out.playlists, p);
                    Ok(true)
                }
                None => Ok(false),
            },
            Kind::Csv => Ok(false),
            Kind::OldHistory => match serde_json::from_slice::<Value>(strip_bom(bytes)) {
                Ok(json) => {
                    self.old_spotify_plays
                        .extend(json.as_array().into_iter().flatten().filter_map(old_play));
                    self.old_spotify_files.push(name.clone());
                    Ok(false)
                }
                Err(e) => Err(e.to_string()),
            },
            Kind::Extended => match serde_json::from_slice::<Value>(strip_bom(bytes)) {
                Ok(json) => {
                    self.has_extended = true;
                    self.old_spotify_plays.clear();
                    self.old_spotify_files.clear();
                    Ok(apply_json(kind, &json, &mut self.out))
                }
                Err(e) => Err(e.to_string()),
            },
            _ => match serde_json::from_slice::<Value>(strip_bom(bytes)) {
                Ok(json) => Ok(apply_json(kind, &json, &mut self.out)),
                Err(e) => Err(e.to_string()),
            },
        };
        match parsed {
            Ok(true) => self.out.files.push(name),
            Ok(false) => {}
            Err(e) => self.record_problem(&name, e),
        }
    }

    fn finish(mut self) -> ExportData {
        if !self.has_extended {
            self.out.plays.extend(self.old_spotify_plays);
            self.out.files.extend(self.old_spotify_files);
        }
        let mut out = self.out;
        // YouTube Music's `LM` liked-music playlist enters `likes`; regular
        // YouTube `LL` liked videos stay separate in `liked_video_candidates`
        // until independent musical evidence confirms them; «Watch later» and
        // podcast «Episodes for later» are dropped.
        for mut p in self.yt_playlists.into_iter().flatten() {
            name_from_index(&mut p, &self.index);
            let folded = fold(&p.name);
            if p.remote.as_deref() == Some("LL")
                || (p.remote.is_none() && LIKED_VIDEOS_NAMES.contains(&folded.as_str()))
            {
                out.liked_video_candidates.extend(p.items);
            } else if p.remote.as_deref() == Some("LM") || LIKED_NAMES.contains(&folded.as_str()) {
                out.likes.extend(p.items);
            } else if WATCH_LATER_NAMES.contains(&folded.as_str())
                || matches!(p.remote.as_deref(), Some("WL" | "SE"))
                || matches!(
                    folded.as_str(),
                    "episodes for later" | "выпуски для отложенного прослушивания"
                )
            {
                log::debug!("export: «{}» left out", p.name);
            } else if !p.items.is_empty() {
                merge_playlist(&mut out.playlists, p);
            }
        }
        // Deduplicate playlists read from duplicate archives while preserving order.
        let raw_playlists = std::mem::take(&mut out.playlists);
        for p in raw_playlists {
            merge_playlist(&mut out.playlists, p);
        }
        // Canonicalize duplicate and mixed HTML/JSON representations BEFORE
        // title backfilling, outcome/gap inference, and DB matching.
        canonicalize_youtube_plays(&mut out.plays);
        fill_youtube_titles(&mut out);
        // A song is liked or saved once; a liked one is not saved besides.
        // Deduplicate `liked_video_candidates` against `likes` (and itself),
        // NOT against `saved` (a song saved in `music library songs.csv` and
        // also liked in `LL` has independent musical evidence to become a like).
        let mut liked_ids = HashSet::new();
        let mut liked_named = HashSet::new();
        out.likes.retain(|i| match &i.id {
            Some(id) => liked_ids.insert((i.service, id.clone())),
            None => liked_named.insert((i.service, fold(&i.artist), fold(&i.title))),
        });
        let mut seen_ids = liked_ids.clone();
        let mut seen_named = liked_named.clone();
        out.saved.retain(|i| match &i.id {
            Some(id) => seen_ids.insert((i.service, id.clone())),
            None => seen_named.insert((i.service, fold(&i.artist), fold(&i.title))),
        });
        let mut cand_ids = liked_ids;
        let mut cand_named = liked_named;
        out.liked_video_candidates.retain(|i| match &i.id {
            Some(id) => cand_ids.insert((i.service, id.clone())),
            None => cand_named.insert((i.service, fold(&i.artist), fold(&i.title))),
        });
        let mut seen_album_ids = HashSet::new();
        let mut seen_album_named = HashSet::new();
        out.albums.retain(|a| match &a.id {
            Some(id) => seen_album_ids.insert(id.clone()),
            None => seen_album_named.insert((fold(&a.artist), fold(&a.title))),
        });
        let mut merged_artists: Vec<nikgob_import::SpotifyArtistEntry> = Vec::new();
        let mut artist_index: HashMap<String, usize> = HashMap::new();
        for a in std::mem::take(&mut out.artists) {
            let key = fold(&a.name);
            if let Some(&idx) = artist_index.get(&key) {
                if merged_artists[idx].id.is_none() && a.id.is_some() {
                    merged_artists[idx].id = a.id;
                }
            } else {
                artist_index.insert(key, merged_artists.len());
                merged_artists.push(a);
            }
        }
        out.artists = merged_artists;
        out
    }
}

/// Reads every export file in `path` (a folder, a `.zip`, or a folder with
/// `.zip`s in it). Files it does not recognise are ignored, and so is the
/// music library's songs file unless `saved`.
pub(crate) fn read_export(path: &Path, saved: bool, loc: Locale) -> Result<ExportData, String> {
    let mut budget = ImportBudget::new(MAX_FILE, MAX_ZIP_TOTAL);
    read_export_with_budget(path, saved, loc, &mut budget)
}

pub(crate) fn read_export_with_budget(
    path: &Path,
    saved: bool,
    loc: Locale,
    budget: &mut ImportBudget,
) -> Result<ExportData, String> {
    let mut acc = ExportAccumulator::new(saved);
    if path.is_dir() {
        walk(path, path, 0, &mut acc, budget, loc)?;
    } else if is_zip(path) {
        read_zip(path, &mut acc, budget)?;
    } else {
        // A single export file.
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let not_export = || nikgob_core::i18n::misc_toasts::fmt_not_export_file_in(loc, &name);
        let kind = kind_of(&name).ok_or_else(not_export)?;
        let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        if len > budget.max_entry {
            let shown = path.display().to_string();
            return Err(nikgob_core::i18n::misc_toasts::fmt_file_too_large_in(loc, &shown));
        }
        if kind == Kind::YoutubeJson {
            let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            acc.process_youtube_json_reader(name, file);
        } else {
            let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let kind = sniff(kind, &bytes[..bytes.len().min(HEAD as usize)]).ok_or_else(not_export)?;
            acc.process_bytes(name, kind, &bytes);
        }
    }
    Ok(acc.finish())
}

/// Appends `p` into `list`, merging its items into an existing playlist when
/// split or duplicate export archives contain the same playlist.
fn merge_playlist(list: &mut Vec<ExportPlaylist>, mut p: ExportPlaylist) {
    dedup_items(&mut p.items);
    if p.items.is_empty() {
        return;
    }
    let key = fold(&p.name);
    let existing = list.iter_mut().find(|e| {
        e.service == p.service
            && match (&e.remote, &p.remote) {
                (Some(a), Some(b)) => a == b,
                _ => fold(&e.name) == key,
            }
    });
    match existing {
        Some(dst) => {
            if dst.remote.is_none() {
                dst.remote = p.remote;
            }
            dst.items.extend(p.items);
            dedup_items(&mut dst.items);
        }
        None => list.push(p),
    }
}

/// Removes duplicate items in a playlist, keeping the first occurrence.
fn dedup_items(items: &mut Vec<Item>) {
    let mut seen_ids = HashSet::new();
    let mut seen_named = HashSet::new();
    items.retain(|i| match &i.id {
        Some(id) => seen_ids.insert(id.clone()),
        None => seen_named.insert((fold(&i.artist), fold(&i.title))),
    });
}

/// A playlist CSV of the newer layout names neither its id nor (but by its
/// file name) its title: `playlists.csv` has both. Takeout makes the file
/// name from the title with the characters a file name cannot hold
/// replaced by `_`.
fn name_from_index(p: &mut ExportPlaylist, index: &[(String, String)]) {
    if p.remote.is_some() {
        return;
    }
    let stem = fold(&p.name);
    let file_safe = |t: &str| -> String {
        t.chars()
            .map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
            .collect()
    };
    if let Some((id, title)) = index.iter().find(|(_, t)| {
        let safe = file_safe(t);
        fold(t) == stem
            || fold(&safe) == stem
            || fold(safe.trim_end_matches(['.', ' '])) == stem
    }) {
        p.remote = Some(id.clone());
        p.name.clone_from(title);
    }
}

/// `playlists.csv`: (id, original title) of each playlist.
fn playlist_index(text: &str) -> Vec<(String, String)> {
    let rows = csv_rows(text);
    let Some(header) = rows.first() else { return Vec::new() };
    let header: Vec<String> = header.iter().map(|h| fold(h)).collect();
    let id_col = header.iter().position(|h| h == "playlist id");
    let title_col = header
        .iter()
        .position(|h| h == "playlist title (original)")
        .or_else(|| header.iter().position(|h| h.starts_with("playlist title") && !h.contains("language")));
    let (Some(id_col), Some(title_col)) = (id_col, title_col) else { return Vec::new() };
    rows[1..]
        .iter()
        .filter_map(|r| {
            let id = normalize_yt_playlist_id(r.get(id_col)?.trim());
            let title = r.get(title_col)?.trim();
            (!id.is_empty() && !title.is_empty()).then(|| (id.to_owned(), title.to_owned()))
        })
        .collect()
}

/// Strips YouTube's browse prefix (`VLPL…` → `PL…`) when present.
fn normalize_yt_playlist_id(id: &str) -> &str {
    match id.strip_prefix("VL") {
        Some(rest) if rest.starts_with("PL") || rest.starts_with("OL") || matches!(rest, "LM" | "LL" | "WL" | "SE") => {
            rest
        }
        _ => id,
    }
}

/// `music library songs.csv`: the songs of the YouTube Music library (the
/// liked ones among them, which the file does not tell) with their titles,
/// albums and up to nine artists. Some ids come with a leading space.
fn library_songs(text: &str) -> Vec<Item> {
    let rows = csv_rows(text);
    let Some(header) = rows.first() else { return Vec::new() };
    let header: Vec<String> = header.iter().map(|h| fold(h)).collect();
    let col = |name: &str| header.iter().position(|h| h == name);
    let (Some(id_col), Some(title_col)) = (col("video id"), col("song title")) else {
        return Vec::new();
    };
    let album_col = col("album title");
    let artist_cols: Vec<usize> = (0..header.len()).filter(|&i| header[i].starts_with("artist name")).collect();
    rows[1..]
        .iter()
        .filter_map(|r| {
            let id = r.get(id_col)?.trim();
            if !is_video_id(id) {
                return None;
            }
            let mut artists: Vec<&str> = Vec::new();
            for a in artist_cols.iter().filter_map(|&c| r.get(c)).map(|a| a.trim()) {
                if !a.is_empty() && !artists.contains(&a) {
                    artists.push(a);
                }
            }
            let album = album_col.and_then(|c| r.get(c)).map(String::as_str);
            let mut item = Item::new(
                Service::Youtube,
                Some(id.to_owned()),
                r.get(title_col)?,
                artists.first().copied().unwrap_or_default(),
                album,
            );
            item.featured = artists.iter().skip(1).map(|a| (*a).to_owned()).collect();
            Some(item)
        })
        .collect()
}

fn strip_bom(b: &[u8]) -> &[u8] {
    b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(b)
}

fn is_zip(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

fn read_file(path: &Path, max_file: u64, loc: Locale) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > max_file {
        let shown = path.display().to_string();
        return Err(nikgob_core::i18n::misc_toasts::fmt_file_too_large_in(loc, &shown));
    }
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::new();
    std::fs::File::open(path)?.take(HEAD).read_to_end(&mut head)?;
    Ok(head)
}

const MAX_WALK_DEPTH: usize = 16;

fn is_link_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn skip_export_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.starts_with('.')
        || name.eq_ignore_ascii_case("$RECYCLE.BIN")
        || name.eq_ignore_ascii_case("System Volume Information")
}

fn walk(
    root: &Path,
    dir: &Path,
    depth: usize,
    acc: &mut ExportAccumulator,
    budget: &mut ImportBudget,
    loc: Locale,
) -> Result<(), String> {
    if depth > MAX_WALK_DEPTH {
        return Ok(());
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if depth == 0 => return Err(format!("{}: {e}", dir.display())),
        Err(e) => {
            log::warn!("export: skipping unreadable folder {}: {e}", dir.display());
            acc.out.problems.push(format!("{}: {e}", dir.display()));
            return Ok(());
        }
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if is_link_or_reparse(&meta) {
            continue;
        }
        if meta.is_dir() {
            if skip_export_dir(&p) {
                continue;
            }
            walk(root, &p, depth + 1, acc, budget, loc)?;
        } else if !meta.is_file() {
            continue;
        } else if is_zip(&p) {
            if budget.exhausted() {
                log::warn!(
                    "{}: skipped archive after reaching {} bytes total decompression limit",
                    p.display(),
                    budget.max_total
                );
                acc.out.problems.push(format!(
                    "{}: reached {} bytes total decompression limit",
                    p.display(),
                    budget.max_total
                ));
                continue;
            }
            if let Err(e) = read_zip(&p, acc, budget) {
                log::warn!("export: {e}");
                acc.out.problems.push(e);
            }
        } else {
            let rel = p.strip_prefix(root).unwrap_or(&p);
            let rel = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            // The folder itself may be the YouTube one: its name counts.
            let named = match root.file_name() {
                Some(n) => format!("{}/{rel}", n.to_string_lossy()),
                None => rel,
            };
            let Some(kind) = kind_of(&named) else { continue };
            let kind = match kind {
                // Any CSV or HTML may be one: a look at its start first, and
                // one that cannot be read is not an export file.
                Kind::Csv | Kind::YoutubeHtml | Kind::YoutubePlaylist => {
                    match read_head(&p).map(|head| sniff(kind, &head)) {
                        Ok(Some(k)) => k,
                        Ok(None) => continue,
                        Err(e) => {
                            log::debug!("export: {}: {e}", p.display());
                            continue;
                        }
                    }
                }
                k => k,
            };
            if kind == Kind::MusicLibrary && !acc.saved {
                continue;
            }
            if kind == Kind::OldHistory && acc.has_extended {
                continue;
            }
            if kind == Kind::YoutubeJson {
                if meta.len() > budget.max_entry {
                    let shown = p.display().to_string();
                    let err = nikgob_core::i18n::misc_toasts::fmt_file_too_large_in(loc, &shown);
                    log::warn!("export: skipping {named}: {err}");
                    acc.out.problems.push(format!("{named}: {err}"));
                    continue;
                }
                match std::fs::File::open(&p) {
                    Ok(file) => acc.process_youtube_json_reader(named, file),
                    Err(e) => {
                        log::warn!("export: skipping {named}: {e}");
                        acc.out.problems.push(format!("{named}: {e}"));
                    }
                }
                continue;
            }
            match read_file(&p, budget.max_entry, loc) {
                Ok(bytes) => acc.process_bytes(named, kind, &bytes),
                Err(e) => {
                    log::warn!("export: skipping {named}: {e}");
                    acc.out.problems.push(format!("{named}: {e}"));
                }
            }
        }
    }
    Ok(())
}

fn read_zip(path: &Path, acc: &mut ExportAccumulator, budget: &mut ImportBudget) -> Result<(), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // Filter strictly by central-directory name BEFORE opening any entry,
    // so multi-gigabyte video files in ZIP64 Takeout archives are never
    // seeked or decompressed, and sort candidates for deterministic processing
    // one entry at a time.
    let mut candidates: Vec<(String, Kind, usize)> = Vec::new();
    for i in 0..zip.len() {
        let Some(raw_name) = zip.name_for_index(i) else { continue };
        let name = raw_name.replace('\\', "/");
        if name.ends_with('/') {
            continue;
        }
        if let Some(kind) = kind_of(&name) {
            candidates.push((name, kind, i));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));

    for (name, kind, i) in candidates {
        if budget.exhausted() {
            log::warn!(
                "{}: reached {} bytes total decompression limit",
                path.display(),
                budget.max_total
            );
            acc.out.problems.push(format!(
                "{}: reached {} bytes total decompression limit",
                path.display(),
                budget.max_total
            ));
            break;
        }
        if kind == Kind::OldHistory && acc.has_extended {
            continue;
        }
        let mut entry = match zip.by_index(i) {
            Ok(e) => e,
            Err(e) => {
                log::warn!("{}: {name}: {e}", path.display());
                continue;
            }
        };
        if entry.is_dir() {
            continue;
        }
        let entry_size = entry.size();
        if entry_size > budget.max_entry {
            log::warn!("{}: {name}: exceeds {} bytes entry limit", path.display(), budget.max_entry);
            acc.out.problems.push(format!("{name}: exceeds {} bytes limit", budget.max_entry));
            continue;
        }
        let mut budgeted = BudgetedReader::new(&mut entry, budget);
        if kind == Kind::YoutubeJson {
            // Stream watch-history JSON directly from the budgeted ZIP entry
            // without buffering the entire file or building a `Value` DOM.
            acc.process_youtube_json_reader(name, &mut budgeted);
            if budgeted.total_exceeded {
                break;
            }
            continue;
        }

        let needs_sniff = matches!(kind, Kind::Csv | Kind::YoutubeHtml | Kind::YoutubePlaylist);
        let cap = usize::try_from(entry_size).unwrap_or(0).min(if needs_sniff { HEAD as usize } else { 16 << 20 });
        let mut bytes = Vec::with_capacity(cap);
        let final_kind = if needs_sniff {
            // Sniff the head through `BudgetedReader` so rejected probes and
            // errored reads are ALWAYS charged against the shared budget.
            let head_res = (&mut budgeted).take(HEAD).read_to_end(&mut bytes);
            if let Err(e) = head_res {
                log::warn!("{}: {name}: {e}", path.display());
                if budgeted.entry_exceeded || budgeted.total_exceeded {
                    acc.out.problems.push(format!("{name}: {e}"));
                }
                if budgeted.total_exceeded {
                    break;
                }
                continue;
            }
            let Some(sniffed) = sniff(kind, &bytes) else {
                continue;
            };
            if sniffed == Kind::MusicLibrary && !acc.saved {
                continue;
            }
            sniffed
        } else {
            kind
        };

        let rest_res = budgeted.read_to_end(&mut bytes);
        if let Err(e) = rest_res {
            log::warn!("{}: {name}: {e}", path.display());
            acc.out.problems.push(format!("{name}: {e}"));
            if budgeted.total_exceeded {
                break;
            }
            continue;
        }
        acc.process_bytes(name, final_kind, &bytes);
    }
    Ok(())
}

/// Parses one JSON file into `out`; `false` when it turned out not to be
/// an export file after all.
fn apply_json(kind: Kind, json: &Value, out: &mut ExportData) -> bool {
    match kind {
        Kind::Extended => {
            out.plays.extend(json.as_array().into_iter().flatten().filter_map(extended_play));
            true
        }
        Kind::Library => {
            out.likes.extend(
                json.get("tracks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(library_track),
            );
            let parsed = nikgob_import::parse_your_library(json);
            out.albums.extend(parsed.albums);
            out.artists.extend(parsed.artists);
            true
        }
        Kind::SpotifyFollow => {
            let artists = nikgob_import::parse_follow_json(json);
            let found = !artists.is_empty();
            out.artists.extend(artists);
            found
        }
        Kind::SpotifyPlaylists => match json.get("playlists").and_then(Value::as_array) {
            Some(list) => {
                out.playlists.extend(list.iter().filter_map(spotify_playlist));
                true
            }
            None => false,
        },
        Kind::OldHistory
        | Kind::YoutubeJson
        | Kind::YoutubePlaylist
        | Kind::YoutubeHtml
        | Kind::Csv
        | Kind::PlaylistIndex
        | Kind::MusicLibrary
        | Kind::M3uPlaylist => false,
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

/// `spotify:track:ID` or `https://open.spotify.com/track/ID` → `ID`
/// (local files and episodes have none).
fn spotify_id(uri: Option<&str>) -> Option<String> {
    nikgob_import::parse_spotify_uri(uri?, "track")
}

/// ISO-8601 (`2019-08-12T14:19:43Z`, fractions allowed) or the account
/// data's `2019-08-12 14:19` (UTC), as unix ms.
pub(crate) fn parse_time(s: &str) -> Option<UnixMs> {
    let s = s.trim();
    if let Ok(ts) = s.parse::<jiff::Timestamp>() {
        return Some(ts.as_millisecond());
    }
    let civil = s.replacen(' ', "T", 1);
    let civil = if civil.len() == 16 { format!("{civil}:00") } else { civil };
    let dt: jiff::civil::DateTime = civil.parse().ok()?;
    dt.to_zoned(jiff::tz::TimeZone::UTC).ok().map(|z| z.timestamp().as_millisecond())
}

fn extended_play(v: &Value) -> Option<Play> {
    // Podcasts and audiobooks are never music plays.
    if str_of(v, "episode_name").is_some()
        || str_of(v, "spotify_episode_uri").is_some()
        || str_of(v, "audiobook_title").is_some()
        || str_of(v, "audiobook_uri").is_some()
    {
        return None;
    }
    let uri = str_of(v, "spotify_track_uri");
    if uri.is_some_and(|u| u.starts_with("spotify:episode:") || u.starts_with("spotify:show:")) {
        return None;
    }
    let title = str_of(v, "master_metadata_track_name")?;
    let artist = str_of(v, "master_metadata_album_artist_name").unwrap_or_default();
    let album = str_of(v, "master_metadata_album_album_name");
    let end = parse_time(str_of(v, "ts")?)?;
    let ms = v.get("ms_played").and_then(Value::as_u64).unwrap_or(0);
    let reason_end = str_of(v, "reason_end");
    let done = reason_end == Some("trackdone");
    // Older Spotify exports (`endsong_*.json`) leave `skipped` null; fall back
    // to `reason_end == "fwdbtn"` only when `skipped` is absent/null.
    let skipped = v
        .get("skipped")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| reason_end == Some("fwdbtn"));
    let outcome = if done {
        Outcome::Complete
    } else if skipped || ms < SKIP_BELOW_MS {
        Outcome::Skip
    } else {
        Outcome::Complete
    };
    Some(Play {
        item: Item::new(Service::Spotify, spotify_id(uri), title, artist, album),
        start_ms: end.saturating_sub(i64::try_from(ms).unwrap_or(0)),
        ms_played: Some(ms),
        outcome,
        watched: None,
        precision: PlayPrecision::Exact,
    })
}

fn old_play(v: &Value) -> Option<Play> {
    let title = str_of(v, "trackName")?;
    let artist = str_of(v, "artistName").unwrap_or_default();
    if title == "Unknown Track" {
        return None;
    }
    let end = parse_time(str_of(v, "endTime")?)?;
    let ms = v.get("msPlayed").and_then(Value::as_u64).unwrap_or(0);
    Some(Play {
        item: Item::new(Service::Spotify, None, title, artist, None),
        start_ms: end.saturating_sub(i64::try_from(ms).unwrap_or(0)),
        ms_played: Some(ms),
        outcome: if ms >= SKIP_BELOW_MS { Outcome::Complete } else { Outcome::Skip },
        watched: None,
        precision: PlayPrecision::Minute,
    })
}

fn library_track(v: &Value) -> Option<Item> {
    let title = str_of(v, "track")?;
    Some(Item::new(
        Service::Spotify,
        spotify_id(str_of(v, "uri")),
        title,
        str_of(v, "artist").unwrap_or_default(),
        str_of(v, "album"),
    ))
}

fn spotify_playlist(v: &Value) -> Option<ExportPlaylist> {
    let name = str_of(v, "name")?;
    let items: Vec<Item> = v
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let t = i
                .get("track")
                .or_else(|| i.get("item"))
                .filter(|t| t.is_object())?;
            let title = str_of(t, "trackName").or_else(|| str_of(t, "name"))?;
            let artist = str_of(t, "artistName")
                .or_else(|| str_of(t, "artist"))
                .unwrap_or_default();
            let album = str_of(t, "albumName").or_else(|| str_of(t, "album"));
            let uri = str_of(t, "trackUri").or_else(|| str_of(t, "uri"));
            Some(Item::new(Service::Spotify, spotify_id(uri), title, artist, album))
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    Some(ExportPlaylist {
        service: Service::Spotify,
        name: name.to_owned(),
        remote: str_of(v, "uri").and_then(|u| nikgob_import::parse_spotify_uri(u, "playlist")),
        items,
        explicit_music: false,
    })
}

/// The `v=` of a YouTube `/watch` URL (rejecting `/shorts/`, channels, posts).
fn video_id(url: &str) -> Option<String> {
    nikgob_import::parse_youtube_watch_url(url).map(|u| u.video_id)
}

/// Looks like a YouTube video id.
fn is_video_id(s: &str) -> bool {
    nikgob_import::is_youtube_video_id(s)
}

/// A playlist id in a Takeout CSV (`PL…`, `VL…`, `OL…`, or system ids `LM`, `LL`, `WL`, `SE`).
fn is_playlist_id(s: &str) -> bool {
    matches!(s, "LM" | "LL" | "WL" | "SE" | "VLLM" | "VLLL" | "VLWL" | "VLSE")
        || (s.len() >= 13
            && ["PL", "VL", "LM", "OL"].iter().any(|p| s.starts_with(p))
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

/// "Artist - Topic" (the auto-generated channel) → "Artist"; "ArtistVEVO" → "Artist".
pub(crate) fn channel_artist(name: &str) -> String {
    nikgob_import::extract_channel_artist(name)
}

/// "Watched Song" / "Просмотрено видео «Song»" → "Song"; removed entries → "".
#[cfg(test)]
fn watched_title(title: &str) -> String {
    nikgob_import::strip_watched_title(title)
}

/// Sub-2 s rounding window for canonicalizing Takeout HTML (second precision)
/// against Takeout JSON (millisecond precision) for the same play.
const YT_HTML_JSON_DUP_MS: i64 = 2_000;

/// Canonicalizes duplicate plays and equivalent HTML (second-precision) vs JSON
/// (millisecond-precision) representations of the same YouTube play BEFORE
/// outcome/gap inference and database matching, preserving the higher-precision
/// JSON timestamp. Safe to run in both preview and commit (idempotent).
pub(crate) fn canonicalize_youtube_plays(plays: &mut Vec<Play>) {
    if plays.len() < 2 {
        return;
    }
    let mut exact_yt: HashMap<(String, UnixMs), usize> = HashMap::new();
    let mut exact_other: HashSet<(Service, Option<String>, String, String, UnixMs)> = HashSet::new();
    let mut drop_mask = vec![false; plays.len()];

    for idx in 0..plays.len() {
        let is_yt_id = plays[idx].item.service == Service::Youtube && plays[idx].item.id.is_some();
        if is_yt_id {
            let key = (
                plays[idx].item.id.clone().unwrap_or_default(),
                plays[idx].start_ms,
            );
            if let Some(&prev) = exact_yt.get(&key) {
                let prefer_new = plays[idx].precision == PlayPrecision::Exact
                    && plays[prev].precision == PlayPrecision::Second;
                let (winner, loser) = if prefer_new {
                    exact_yt.insert(key, idx);
                    (idx, prev)
                } else {
                    (prev, idx)
                };
                if plays[winner].item.title.is_empty() && !plays[loser].item.title.is_empty() {
                    let t = plays[loser].item.title.clone();
                    plays[winner].item.title = t;
                }
                if plays[winner].item.artist.is_empty() && !plays[loser].item.artist.is_empty() {
                    let a = plays[loser].item.artist.clone();
                    plays[winner].item.artist = a;
                }
                drop_mask[loser] = true;
            } else {
                exact_yt.insert(key, idx);
            }
        } else {
            let key = (
                plays[idx].item.service,
                plays[idx].item.id.clone(),
                fold(&plays[idx].item.artist),
                fold(&plays[idx].item.title),
                plays[idx].start_ms,
            );
            if !exact_other.insert(key) {
                drop_mask[idx] = true;
            }
        }
    }

    let mut by_video: HashMap<String, (Vec<usize>, Vec<usize>)> = HashMap::new();
    for (idx, p) in plays.iter().enumerate() {
        if drop_mask[idx] || p.item.service != Service::Youtube || p.watched.is_none() {
            continue;
        }
        let Some(id) = &p.item.id else { continue };
        let entry = by_video.entry(id.clone()).or_default();
        match p.precision {
            PlayPrecision::Exact => entry.0.push(idx),
            PlayPrecision::Second => entry.1.push(idx),
            PlayPrecision::Minute => {}
        }
    }

    for (_, (exact_idxs, second_idxs)) in by_video {
        if exact_idxs.is_empty() || second_idxs.is_empty() {
            continue;
        }
        let mut pairs: Vec<(i64, usize, usize)> = Vec::new();
        for &j_idx in &exact_idxs {
            let j_ts = plays[j_idx].start_ms;
            for &h_idx in &second_idxs {
                let delta = (j_ts - plays[h_idx].start_ms).abs();
                if delta < YT_HTML_JSON_DUP_MS {
                    pairs.push((delta, j_idx, h_idx));
                }
            }
        }
        pairs.sort_unstable();
        let mut exact_used: HashSet<usize> = HashSet::new();
        for (_, j_idx, h_idx) in pairs {
            if drop_mask[h_idx] || !exact_used.insert(j_idx) {
                continue;
            }
            if plays[j_idx].item.title.is_empty() && !plays[h_idx].item.title.is_empty() {
                let t = plays[h_idx].item.title.clone();
                plays[j_idx].item.title = t;
            }
            if plays[j_idx].item.artist.is_empty() && !plays[h_idx].item.artist.is_empty() {
                let a = plays[h_idx].item.artist.clone();
                plays[j_idx].item.artist = a;
            }
            drop_mask[h_idx] = true;
        }
    }

    if drop_mask.iter().any(|&d| d) {
        let mut drop_iter = drop_mask.into_iter();
        plays.retain(|_| !drop_iter.next().unwrap_or(false));
    }
}

/// An entry of a watch history that does not say how it ended is skipped
/// there when the next entry came within this (early under the 30 s of
/// [`SKIP_BELOW_MS`])…
pub(crate) const GAP_LATE_MS: i64 = 90_000;
/// …and played to its end within this (a longer gap: the app was left,
/// nothing is known).
pub(crate) const GAP_HEARD_MS: i64 = 30 * 60_000;

/// The ends of the plays of a watch history, which does not say them,
/// by the gap to the next entry of the history
/// (music or not): under [`GAP_LATE_MS`] a skip there (an early one under
/// 30 s), under [`GAP_HEARD_MS`] a complete, later none. When `length` knows the track's length, a gap of 90 % of it is a
/// complete and a shorter one a skip there.
pub(crate) fn infer_outcomes(plays: &mut [Play], length: impl Fn(&Item) -> Option<u64>) {
    let mut order: Vec<usize> = (0..plays.len()).filter(|&i| plays[i].watched.is_some()).collect();
    order.sort_by_key(|&i| (plays[i].start_ms, i));
    for k in 0..order.len() {
        let i = order[k];
        if plays[i].outcome != Outcome::Unknown || plays[i].ms_played.is_some() {
            continue;
        }
        let Some(&next) = order.get(k + 1) else { break };
        let gap = plays[next].start_ms - plays[i].start_ms;
        if gap <= 0 || gap >= GAP_HEARD_MS {
            continue;
        }
        let len = length(&plays[i].item).map(|l| l as i64).filter(|l| *l > 0);
        let heard = match len {
            Some(l) => gap * 10 >= l * 9,
            None => gap >= GAP_LATE_MS,
        };
        let p = &mut plays[i];
        p.outcome = if heard { Outcome::Complete } else { Outcome::Skip };
        p.ms_played = Some(len.map_or(gap, |l| l.min(gap)) as u64);
    }
}

/// Whether `title` carries clear non-music markers (podcast, trailer, vlog,
/// reaction, stream, unboxing).
pub(crate) fn non_music_title(title: &str) -> bool {
    nikgob_import::non_music_title(title)
}

/// A video's title says it is music (clip, OST, cover, remix, music upload).
pub(crate) fn music_video_title(title: &str) -> bool {
    nikgob_import::music_video_title(title)
}

/// An artist's name as [`is_music_play`] compares channels with it.
pub(crate) fn artist_key(name: &str) -> String {
    nikgob_import::youtube_takeout::artist_key(name)
}

/// Whether a play of an export is music (delegated to the strict provenance
/// filter in [`nikgob_import::is_music_watch_entry`]).
pub(crate) fn is_music_play(p: &Play, known: &HashSet<String>, artists: &HashSet<String>) -> bool {
    let Some(w) = p.watched else { return true };
    nikgob_import::is_music_watch_entry(
        w,
        p.item.id.as_deref(),
        &p.item.title,
        &p.item.artist,
        known,
        artists,
    )
}

/// Splits CSV text into rows (quotes, doubled quotes and newlines in quotes).
pub(crate) fn csv_rows(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            (true, '"') => quoted = false,
            (true, c) => field.push(c),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (false, c) => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// A Takeout playlist CSV: the older layout has a metadata block (`Playlist
/// Id,Channel Id,…,Title,…` and its row) above the `Video Id,Time Added`
/// list; the newer one is the list alone (`Video ID,Playlist Video
/// Creation Timestamp`) and the name comes from the file
/// (`<name>-videos.csv`). Header names are localised, so a row is a video
/// when its first field is a video id; the metadata row is found by its
/// first field being a playlist id.
fn youtube_playlist(path: &str, text: &str) -> Option<ExportPlaylist> {
    let rows = csv_rows(text);
    let mut name = None;
    let mut remote = None;
    let mut items = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let first = row.first().map_or("", |f| f.trim());
        if is_playlist_id(first) {
            if remote.is_some() || i == 0 {
                continue;
            }
            remote = Some(normalize_yt_playlist_id(first).to_owned());
            // The title column of the header above.
            let header = &rows[i - 1];
            let col = header.iter().position(|h| {
                let h = fold(h);
                ["title", "название", "titel", "título", "titre", "назва"].iter().any(|w| h.contains(w))
            });
            name = col.and_then(|c| row.get(c)).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        } else if is_video_id(first) {
            items.push(Item::new(Service::Youtube, Some(first.to_owned()), "", "", None));
        }
    }
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = strip_suffix_ci(file, ".csv").unwrap_or(file);
    let stem = without_copy_number(stem);
    let stem = [" - videos", " - видео", "-videos", "-видео", "-vidéos", "-vídeos"]
        .iter()
        .find_map(|s| strip_suffix_ci(stem, s))
        .unwrap_or(stem);
    dedup_items(&mut items);
    Some(ExportPlaylist {
        service: Service::Youtube,
        name: name.unwrap_or_else(|| stem.trim().to_owned()),
        remote,
        items,
        explicit_music: false,
    })
}

/// Parses a standard `.m3u` / `.m3u8` playlist: `#EXTINF:<secs>,<Artist> - <Title>`
/// headers paired with Spotify URLs, YouTube URLs, or local file paths.
fn m3u_playlist(path: &str, text: &str) -> Option<ExportPlaylist> {
    let mut items = Vec::new();
    let mut pending: Option<(String, String)> = None;
    let mut playlist_title: Option<String> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#PLAYLIST:") {
            let t = rest.trim();
            if !t.is_empty() {
                playlist_title = Some(t.to_owned());
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            if let Some((_, label)) = rest.split_once(',') {
                pending = Some(split_artist_title(label.trim()));
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        let (ext_artist, ext_title) = pending.take().unwrap_or_default();
        let (service, id, fallback_name) = if let Some(sp) = spotify_track_url_id(line) {
            (Service::Spotify, Some(sp), None)
        } else if let Some(yt) = youtube_url_video_id(line) {
            (Service::Youtube, Some(yt), None)
        } else {
            let file_name = line
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(line)
                .trim();
            let stem = match file_name.rsplit_once('.') {
                Some((s, ext)) if !s.is_empty() && ext.len() <= 5 && ext.bytes().all(|b| b.is_ascii_alphanumeric()) => s,
                _ => file_name,
            };
            (Service::Spotify, None, Some(split_artist_title(stem)))
        };

        let (artist, title) = if !ext_title.is_empty() {
            (ext_artist, ext_title)
        } else if let Some((a, t)) = fallback_name {
            (a, t)
        } else {
            (String::new(), String::new())
        };

        if id.is_none() && title.is_empty() {
            continue;
        }
        items.push(Item::new(service, id, &title, &artist, None));
    }

    dedup_items(&mut items);
    if items.is_empty() {
        return None;
    }

    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = strip_suffix_ci(file, ".m3u8")
        .or_else(|| strip_suffix_ci(file, ".m3u"))
        .unwrap_or(file);
    let stem = without_copy_number(stem).trim();
    let name = playlist_title.unwrap_or_else(|| if stem.is_empty() { "Playlist".to_owned() } else { stem.to_owned() });

    let yt_count = items.iter().filter(|i| i.service == Service::Youtube && i.id.is_some()).count();
    let sp_count = items.iter().filter(|i| i.service == Service::Spotify && i.id.is_some()).count();
    let service = if yt_count > 0 && sp_count == 0 { Service::Youtube } else { Service::Spotify };

    Some(ExportPlaylist {
        service,
        name,
        remote: None,
        items,
        explicit_music: true,
    })
}

fn split_artist_title(s: &str) -> (String, String) {
    for sep in [" - ", " – ", " — "] {
        if let Some((a, t)) = s.split_once(sep) {
            let (a, t) = (a.trim(), t.trim());
            if !a.is_empty() && !t.is_empty() {
                return (a.to_owned(), t.to_owned());
            }
        }
    }
    (String::new(), s.trim().to_owned())
}

fn spotify_track_url_id(line: &str) -> Option<String> {
    nikgob_import::parse_spotify_uri(line, "track")
        .filter(|id| id.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn youtube_url_video_id(line: &str) -> Option<String> {
    if let Some(id) = video_id(line) {
        return Some(id);
    }
    let idx = line.find("youtu.be/")?;
    let rest = &line[idx + "youtu.be/".len()..];
    let id = rest.split(['?', '#', '/']).next()?.trim();
    is_video_id(id).then(|| id.to_owned())
}

/// Case-insensitive UTF-8-safe suffix strip (expects a lowercase `suffix`).
fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let mut s_chars = s.char_indices().rev();
    let mut cut = s.len();
    for want in suffix.chars().rev() {
        let (idx, c) = s_chars.next()?;
        let mut lower = c.to_lowercase();
        if lower.next() != Some(want) || lower.next().is_some() {
            return None;
        }
        cut = idx;
    }
    Some(&s[..cut])
}

/// `name (1)` → `name`: the number a browser adds to a file downloaded
/// again.
fn without_copy_number(stem: &str) -> &str {
    nikgob_import::strip_copy_number(stem)
}

/// Video ids of playlists (and of the liked-music one) have no title in
/// the CSVs: take the one the music library or the watch history knows.
fn fill_youtube_titles(out: &mut ExportData) {
    let mut known: HashMap<String, Item> = HashMap::new();
    let titled = |i: &&Item| i.service == Service::Youtube && !i.title.is_empty();
    for i in out.plays.iter().map(|p| &p.item).filter(titled) {
        if let Some(id) = &i.id {
            known.insert(id.clone(), i.clone());
        }
    }
    // The library has albums and every artist: it wins.
    for i in out.saved.iter().chain(&out.likes).filter(titled) {
        if let Some(id) = &i.id {
            known.insert(id.clone(), i.clone());
        }
    }
    let fill = |i: &mut Item| {
        if i.title.is_empty()
            && let Some(k) = i.id.as_ref().and_then(|id| known.get(id))
        {
            i.title.clone_from(&k.title);
            i.artist.clone_from(&k.artist);
            i.featured.clone_from(&k.featured);
            i.album.clone_from(&k.album);
        }
    };
    out.likes.iter_mut().for_each(fill);
    out.saved.iter_mut().for_each(fill);
    out.liked_video_candidates.iter_mut().for_each(fill);
    for p in &mut out.playlists {
        p.items.iter_mut().for_each(fill);
    }
}

// ------------------------------------------------------------ My Activity

/// Takeout's `watch-history.html` (My Activity as a page, its default
/// format): an `outer-cell` per entry, headed by the product («YouTube
/// Music» or «YouTube»), then `Watched <a href="…watch?v=ID">Title</a><br>
/// <a href="…/channel/…">Channel</a><br>Oct 15, 2026, 4:55:46 PM IDT<br>`
/// (no channel link for a removed video, whose title is its url). Read in
/// one pass over the text, a cell at a time; `false` when no entry was a
/// watched video.
fn html_history(text: &str, out: &mut ExportData) -> bool {
    let mut found = false;
    for cell in text.split("class=\"outer-cell").skip(1) {
        let Some(header) = between(cell, "mdl-typography--title\">", "<") else { continue };
        let music = match unescape(header).trim() {
            "YouTube Music" => true,
            "YouTube" => false,
            _ => continue,
        };
        let Some((_, body_rest)) = cell.split_once("content-cell") else { continue };
        let Some((_, body_rest)) = body_rest.split_once('>') else { continue };
        let (body, after_body) = match body_rest.split_once("</div>") {
            Some((b, rest)) => (b, rest),
            None => (body_rest, ""),
        };
        if !after_body.is_empty() && nikgob_import::is_google_ads_label(&unescape(after_body)) {
            out.takeout_stats.raw_entries += 1;
            out.takeout_stats.filtered_ads += 1;
            found = true;
            continue;
        }
        let mut links = Anchors(body);
        let Some((href, title)) = links.next() else {
            let first_line = body.split("<br>").next().unwrap_or("");
            let unescaped_line = unescape(first_line);
            if !unescaped_line.trim().is_empty()
                && nikgob_import::strip_watched_title(&unescaped_line).is_empty()
            {
                out.takeout_stats.raw_entries += 1;
                out.takeout_stats.filtered_removed_no_url += 1;
                found = true;
            }
            continue;
        };
        let href_unescaped = unescape(href);
        if nikgob_import::is_youtube_shorts_url(&href_unescaped) {
            out.takeout_stats.raw_entries += 1;
            out.takeout_stats.filtered_shorts += 1;
            found = true;
            continue;
        }
        let Some(parsed_url) = nikgob_import::parse_youtube_watch_url(&href_unescaped) else {
            continue;
        };
        out.takeout_stats.raw_entries += 1;
        // The date is the last line that is not a link.
        let Some(start) = body
            .rsplit("<br>")
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.contains('<'))
            .and_then(|l| parse_activity_time(&unescape(l)))
        else {
            out.takeout_stats.filtered_other += 1;
            continue;
        };
        found = true;
        let channel = links.next().map(|(_, a)| unescape(a).into_owned());
        let topic = channel.as_deref().is_some_and(nikgob_import::is_topic_channel);
        let vevo = channel.as_deref().is_some_and(nikgob_import::is_vevo_channel);
        let title_unescaped = unescape(title);
        let clean_title = if nikgob_import::is_removed_video_title(&title_unescaped) {
            ""
        } else {
            title_unescaped.trim()
        };
        let removed = clean_title.is_empty();
        if removed {
            out.takeout_stats.marked_removed += 1;
        }
        if !music && !parsed_url.is_music_host && !topic && !vevo && !removed {
            out.plain_watched.insert(parsed_url.video_id.clone());
        }
        let artist = channel.as_deref().map(channel_artist).unwrap_or_default();
        out.plays.push(Play {
            item: Item::new(Service::Youtube, Some(parsed_url.video_id), clean_title, &artist, None),
            start_ms: start,
            ms_played: None,
            outcome: Outcome::Unknown,
            watched: Some(Watched {
                music_app: music,
                music_url: parsed_url.is_music_host,
                topic,
                vevo,
                removed,
            }),
            precision: PlayPrecision::Second,
        });
    }
    found
}

/// The text between `start` and the next `end`.
fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let rest = &s[s.find(start)? + start.len()..];
    Some(&rest[..rest.find(end)?])
}

/// The links of a piece of HTML: (href, text) in order.
struct Anchors<'a>(&'a str);

impl<'a> Iterator for Anchors<'a> {
    type Item = (&'a str, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        let tag = &self.0[self.0.find("<a ")?..];
        let href = between(tag, "href=\"", "\"").unwrap_or("");
        let open = tag.find('>')? + 1;
        let close = tag[open..].find("</a>")? + open;
        self.0 = &tag[close + 4..];
        Some((href, &tag[open..close]))
    }
}

/// HTML character references → text (the named ones Takeout writes, and
/// numeric ones).
fn unescape(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains('&') {
        return s.into();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let entity = rest.find(';').filter(|&e| e <= 10).map(|e| &rest[1..e]);
        let c = entity.and_then(|e| match e {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            "emsp" => Some('\u{2003}'),
            _ => {
                let n = e.strip_prefix('#')?;
                let code = match n.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => n.parse().ok()?,
                };
                char::from_u32(code)
            }
        });
        match (c, entity) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e.len() + 2..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.into()
}

/// UTC offsets (minutes) of the time zone names My Activity writes. It
/// writes every date in the zone of the moment of the export; a name not
/// here is taken as UTC. `IST` is Israel's, the pair of `IDT` (Takeout
/// writes India's as `GMT+05:30` in English).
const ZONES: &[(&str, i32)] = &[
    ("UTC", 0),
    ("GMT", 0),
    ("Z", 0),
    ("WET", 0),
    ("WEST", 60),
    ("BST", 60),
    ("CET", 60),
    ("CEST", 120),
    ("MEZ", 60),
    ("MESZ", 120),
    ("EET", 120),
    ("EEST", 180),
    ("IST", 120),
    ("IDT", 180),
    ("MSK", 180),
    ("МСК", 180),
    ("TRT", 180),
    ("SAMT", 240),
    ("GST", 240),
    ("GET", 240),
    ("AMT", 240),
    ("AZT", 240),
    ("YEKT", 300),
    ("PKT", 300),
    ("UZT", 300),
    ("AQTT", 300),
    ("ALMT", 300),
    ("KZT", 300),
    ("OMST", 360),
    ("KGT", 360),
    ("NOVT", 420),
    ("KRAT", 420),
    ("ICT", 420),
    ("IRKT", 480),
    ("HKT", 480),
    ("SGT", 480),
    ("AWST", 480),
    ("YAKT", 540),
    ("JST", 540),
    ("KST", 540),
    ("ACST", 570),
    ("VLAT", 600),
    ("AEST", 600),
    ("AEDT", 660),
    ("MAGT", 660),
    ("PETT", 720),
    ("NZST", 720),
    ("NZDT", 780),
    ("NST", -210),
    ("NDT", -150),
    ("BRT", -180),
    ("ART", -180),
    ("ADT", -180),
    ("AST", -240),
    ("EDT", -240),
    ("EST", -300),
    ("CDT", -300),
    ("CST", -360),
    ("MDT", -360),
    ("MST", -420),
    ("PDT", -420),
    ("PST", -480),
    ("AKDT", -480),
    ("AKST", -540),
    ("HST", -600),
];

/// `GMT+03:00`, `UTC-4`, `GMT+0530`, or a name from [`ZONES`]: the offset
/// in minutes.
fn zone_offset(token: &str) -> Option<i32> {
    let upper = token.to_uppercase();
    if let Some(rest) = upper.strip_prefix("GMT").or_else(|| upper.strip_prefix("UTC")) {
        if rest.is_empty() {
            return Some(0);
        }
        let (sign, rest) = if let Some(r) = rest.strip_prefix('+') {
            (1, r)
        } else {
            (-1, rest.strip_prefix(['-', '\u{2212}'])?)
        };
        let (h, m) = match rest.split_once(':') {
            Some((h_s, m_s))
                if (1..=2).contains(&h_s.len())
                    && m_s.len() == 2
                    && h_s.bytes().all(|b| b.is_ascii_digit())
                    && m_s.bytes().all(|b| b.is_ascii_digit()) =>
            {
                (h_s.parse::<i32>().ok()?, m_s.parse::<i32>().ok()?)
            }
            Some(_) => return None,
            None if (3..=4).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_digit()) => (
                rest[..rest.len() - 2].parse::<i32>().ok()?,
                rest[rest.len() - 2..].parse::<i32>().ok()?,
            ),
            None if (1..=2).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_digit()) => {
                (rest.parse::<i32>().ok()?, 0)
            }
            None => return None,
        };
        if !(0..=14).contains(&h) || !(0..=59).contains(&m) || h * 60 + m > 14 * 60 {
            return None;
        }
        return Some(sign * (h * 60 + m));
    }
    ZONES.iter().find(|(name, _)| *name == upper).map(|(_, off)| *off)
}

/// A month by its English or Russian name, abbreviated or not, in any case
/// (`Oct`, `окт.`, `мая`).
fn month(token: &str) -> Option<i8> {
    const NAMES: &[(&str, i8)] = &[
        ("jan", 1),
        ("feb", 2),
        ("mar", 3),
        ("apr", 4),
        ("may", 5),
        ("jun", 6),
        ("jul", 7),
        ("aug", 8),
        ("sep", 9),
        ("oct", 10),
        ("nov", 11),
        ("dec", 12),
        ("янв", 1),
        ("фев", 2),
        ("мар", 3),
        ("апр", 4),
        ("ма", 5),
        ("июн", 6),
        ("июл", 7),
        ("авг", 8),
        ("сен", 9),
        ("окт", 10),
        ("ноя", 11),
        ("дек", 12),
        ("січ", 1),
        ("лют", 2),
        ("бер", 3),
        ("кві", 4),
        ("тра", 5),
        ("чер", 6),
        ("лип", 7),
        ("сер", 8),
        ("вер", 9),
        ("жов", 10),
        ("лис", 11),
        ("гру", 12),
    ];
    let t = token.to_lowercase();
    NAMES.iter().find(|(p, _)| t.starts_with(p)).map(|(_, m)| *m)
}

fn is_date_filler_token(lower: &str) -> bool {
    matches!(
        lower,
        "г." | "г" | "р." | "р" | "в" | "at" | "de" | "à" | "um" | "alle" | "às"
    )
}

/// A My Activity date as unix ms: `Oct 15, 2026, 4:55:46 PM IDT` (with a
/// narrow no-break space before `PM` at times), `15 окт. 2026 г., 16:55:46
/// MSK`, `15.10.2026, 16:55:46 GMT+03:00`, or ISO-8601.
///
/// Rejects timestamps carrying an unrecognized explicit timezone token rather
/// than silently assuming UTC and corrupting dates/deduplication.
pub(crate) fn parse_activity_time(s: &str) -> Option<UnixMs> {
    if let Some(t) = parse_time(s) {
        return Some(t);
    }
    let s = s.replace(['\u{202f}', '\u{a0}', ','], " ");
    let (mut year, mut mon, mut day) = (None, None, None);
    let mut hms = None;
    let mut pm = None;
    let mut offset: Option<i32> = None;
    for token in s.split_whitespace() {
        let lower = token.to_lowercase();
        if token.contains(':') && token.starts_with(|c: char| c.is_ascii_digit()) {
            let mut parts = token.split(':').map(|p| p.parse::<i8>().ok());
            let h = parts.next()??;
            let m = parts.next()??;
            let sec = match parts.next() {
                Some(Some(s)) => s,
                Some(None) => return None,
                None => 0,
            };
            if parts.next().is_some() {
                return None;
            }
            hms = Some((h, m, sec));
        } else if matches!(lower.as_str(), "am" | "a.m." | "pm" | "p.m.") {
            pm = Some(lower.starts_with('p'));
        } else if token.bytes().all(|b| b.is_ascii_digit()) {
            match token.len() {
                4 if year.is_none() => year = token.parse::<i16>().ok(),
                1 | 2 if day.is_none() => day = token.parse::<i8>().ok(),
                _ => return None,
            }
        } else if let [d, m, y] = token.split('.').collect::<Vec<_>>()[..]
            && let (Ok(d), Ok(m), Ok(y)) = (d.parse(), m.parse(), y.parse())
        {
            (day, mon, year) = (Some(d), Some(m), Some(y));
        } else if let Some(o) = zone_offset(token) {
            if offset.replace(o).is_some() {
                return None;
            }
        } else if mon.is_none()
            && let Some(m) = month(token)
        {
            mon = Some(m);
        } else if is_date_filler_token(&lower) {
            // Localized date filler token such as Russian `г.` or Ukrainian `р.`.
        } else {
            return None;
        }
    }
    let (mut h, mi, sec) = hms?;
    match pm {
        Some(true) if h < 12 => h += 12,
        Some(false) if h == 12 => h = 0,
        _ => {}
    }
    let dt = jiff::civil::DateTime::new(year?, mon?, day?, h, mi, sec, 0).ok()?;
    let utc = dt.to_zoned(jiff::tz::TimeZone::UTC).ok()?.timestamp().as_millisecond();
    Some(utc - i64::from(offset.unwrap_or(0)) * 60_000)
}

#[cfg(test)]
#[path = "export_tests.rs"]
mod tests;
