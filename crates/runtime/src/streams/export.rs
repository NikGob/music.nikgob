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

/// Prefixes Takeout puts before a watched title ("Watched …"), by language.
const WATCHED_PREFIXES: &[&str] = &[
    "Watched ",
    "Посмотрели ",
    "Просмотрено: ",
    "Просмотрено ",
    "Вы посмотрели ",
    "Вы смотрели ",
    "Переглянуто: ",
    "Ви переглянули ",
    "Angesehen: ",
    "Vous avez regardé ",
    "Has visto ",
    "Visto ",
    "Assistiu a ",
    "Hai guardato ",
    "Obejrzano: ",
];
/// …and the languages that put it after the title.
const WATCHED_SUFFIXES: &[&str] = &[" angesehen", " を視聴しました", " 시청함"];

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
}

/// What a watch history's entry says beyond the video.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Watched {
    /// Headed «YouTube Music» (else plain «YouTube»).
    pub(crate) music_app: bool,
    /// The channel is an artist's auto-generated «- Topic» one.
    pub(crate) topic: bool,
    /// The channel is an official VEVO music channel.
    pub(crate) vevo: bool,
}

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
    pub(crate) playlists: Vec<ExportPlaylist>,
    /// YouTube videos watched on plain YouTube (not YouTube Music).
    pub(crate) plain_watched: HashSet<String>,
    /// The files that were recognised and read (paths inside the export).
    pub(crate) files: Vec<String>,
    /// Recognised files that could not be read, with the reason.
    pub(crate) problems: Vec<String>,
}

impl ExportData {
    pub(crate) fn is_empty(&self) -> bool {
        self.plays.is_empty()
            && self.likes.is_empty()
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
        if in_youtube || base == "watch-history" || base == "история просмотра" {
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
        if base == "search-history" || base == "search_history" || base == "история поиска" {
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

/// Reads every export file in `path` (a folder, a `.zip`, or a folder with
/// `.zip`s in it). Files it does not recognise are ignored, and so is the
/// music library's songs file unless `saved`.
pub(crate) fn read_export(path: &Path, saved: bool, loc: Locale) -> Result<ExportData, String> {
    let mut files: Vec<(String, Kind, Vec<u8>)> = Vec::new();
    let mut walk_problems: Vec<String> = Vec::new();
    if path.is_dir() {
        walk(path, path, 0, &mut files, &mut walk_problems, loc)?;
    } else if is_zip(path) {
        read_zip(path, &mut files)?;
    } else {
        // A single export file.
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let not_export = || nikgob_core::i18n::misc_toasts::fmt_not_export_file_in(loc, &name);
        let kind = kind_of(&name).ok_or_else(not_export)?;
        let bytes = read_file(path, loc)?;
        let kind = sniff(kind, &bytes[..bytes.len().min(HEAD as usize)]).ok_or_else(not_export)?;
        files.push((name, kind, bytes));
    }
    let mut out = ExportData { problems: walk_problems, ..ExportData::default() };
    let has_extended = files.iter().any(|(_, k, _)| *k == Kind::Extended);
    // The extended history repeats the account-data one in finer detail.
    files.retain(|(_, k, _)| !(has_extended && *k == Kind::OldHistory));
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut yt_playlists = Vec::new();
    let mut index = Vec::new();
    for (name, kind, bytes) in files {
        let parsed = match kind {
            Kind::YoutubePlaylist => {
                let text = String::from_utf8_lossy(&bytes);
                yt_playlists.push(youtube_playlist(&name, &text));
                Ok(true)
            }
            Kind::PlaylistIndex => {
                index.extend(playlist_index(&String::from_utf8_lossy(&bytes)));
                Ok(true)
            }
            Kind::MusicLibrary if !saved => Ok(false),
            Kind::MusicLibrary => {
                let songs = library_songs(&String::from_utf8_lossy(&bytes));
                let found = !songs.is_empty();
                out.saved.extend(songs);
                Ok(found)
            }
            Kind::YoutubeHtml => Ok(html_history(&String::from_utf8_lossy(&bytes), &mut out)),
            Kind::M3uPlaylist => match m3u_playlist(&name, &String::from_utf8_lossy(strip_bom(&bytes))) {
                Some(p) => {
                    merge_playlist(&mut out.playlists, p);
                    Ok(true)
                }
                None => Ok(false),
            },
            Kind::Csv => Ok(false),
            _ => match serde_json::from_slice::<Value>(strip_bom(&bytes)) {
                Ok(json) => Ok(apply_json(kind, &json, &mut out)),
                Err(e) => Err(e.to_string()),
            },
        };
        match parsed {
            Ok(true) => out.files.push(name),
            Ok(false) => {}
            Err(e) => {
                log::warn!("export file {name}: {e}");
                out.problems.push(format!("{name}: {e}"));
            }
        }
    }
    // The liked-music playlist is the likes; «Watch later» and podcast
    // «Episodes for later» are not music; empty lists (a list of playlist ids)
    // are nothing.
    for mut p in yt_playlists.into_iter().flatten() {
        name_from_index(&mut p, &index);
        let folded = fold(&p.name);
        if LIKED_NAMES.contains(&folded.as_str()) || matches!(p.remote.as_deref(), Some("LM" | "LL")) {
            out.likes.extend(p.items);
        } else if WATCH_LATER_NAMES.contains(&folded.as_str())
            || matches!(p.remote.as_deref(), Some("WL" | "SE"))
            || matches!(folded.as_str(), "episodes for later" | "выпуски для отложенного прослушивания")
        {
            log::debug!("export: «{}» left out", p.name);
        } else if !p.items.is_empty() {
            merge_playlist(&mut out.playlists, p);
        }
    }
    // Deduplicate Spotify playlists read from duplicate zips (e.g.
    // `my_spotify_data.zip` + `my_spotify_data (1).zip`) while preserving
    // order.
    let raw_playlists = std::mem::take(&mut out.playlists);
    for p in raw_playlists {
        merge_playlist(&mut out.playlists, p);
    }
    fill_youtube_titles(&mut out);
    // Deduplicate plays from duplicate archives in the same folder.
    let mut seen_plays = HashSet::new();
    out.plays.retain(|p| {
        seen_plays.insert((
            p.item.service,
            p.item.id.clone(),
            fold(&p.item.artist),
            fold(&p.item.title),
            p.start_ms,
        ))
    });
    // A song is liked or saved once; a liked one is not saved besides.
    let mut seen_ids = HashSet::new();
    let mut seen_named = HashSet::new();
    let mut unique_item = |i: &Item| match &i.id {
        Some(id) => seen_ids.insert((i.service, id.clone())),
        None => seen_named.insert((i.service, fold(&i.artist), fold(&i.title))),
    };
    out.likes.retain(&mut unique_item);
    out.saved.retain(&mut unique_item);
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
    Ok(out)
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

fn read_file(path: &Path, loc: Locale) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > MAX_FILE {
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
    out: &mut Vec<(String, Kind, Vec<u8>)>,
    problems: &mut Vec<String>,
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
            problems.push(format!("{}: {e}", dir.display()));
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
            walk(root, &p, depth + 1, out, problems, loc)?;
        } else if !meta.is_file() {
            continue;
        } else if is_zip(&p) {
            if let Err(e) = read_zip(&p, out) {
                log::warn!("export: {e}");
                problems.push(e);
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
            match read_file(&p, loc) {
                Ok(bytes) => out.push((named, kind, bytes)),
                Err(e) => {
                    log::warn!("export: skipping {named}: {e}");
                    problems.push(format!("{named}: {e}"));
                }
            }
        }
    }
    Ok(())
}

fn read_zip(path: &Path, out: &mut Vec<(String, Kind, Vec<u8>)>) -> Result<(), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    for i in 0..zip.len() {
        // Filter strictly by central-directory name BEFORE opening the entry,
        // so multi-gigabyte video files in ZIP64 Takeout archives are never
        // seeked or decompressed.
        let Some(raw_name) = zip.name_for_index(i) else { continue };
        let name = raw_name.replace('\\', "/");
        if name.ends_with('/') {
            continue;
        }
        let Some(kind) = kind_of(&name) else { continue };
        let mut entry = match zip.by_index(i) {
            Ok(e) => e,
            Err(e) => {
                log::warn!("{}: {name}: {e}", path.display());
                continue;
            }
        };
        if entry.is_dir() || entry.size() > MAX_FILE {
            continue;
        }
        let cap = usize::try_from(entry.size()).unwrap_or(0).min(16 << 20);
        let mut bytes = Vec::with_capacity(cap);
        // Sniff the head before decompressing the rest of large CSV/HTML files.
        if let Err(e) = (&mut entry).take(HEAD).read_to_end(&mut bytes) {
            log::warn!("{}: {name}: {e}", path.display());
            continue;
        }
        let Some(kind) = sniff(kind, &bytes) else { continue };
        let left = MAX_FILE.saturating_sub(bytes.len() as u64);
        if let Err(e) = (&mut entry).take(left.saturating_add(1)).read_to_end(&mut bytes) {
            log::warn!("{}: {name}: {e}", path.display());
            continue;
        }
        if bytes.len() as u64 > MAX_FILE {
            log::warn!("{}: {name}: exceeds {MAX_FILE} bytes limit", path.display());
            continue;
        }
        out.push((name, kind, bytes));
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
        Kind::OldHistory => {
            out.plays.extend(json.as_array().into_iter().flatten().filter_map(old_play));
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
        Kind::YoutubeJson => {
            let mut found = false;
            for v in json.as_array().into_iter().flatten() {
                if let Some(play) = watched(v) {
                    if play.watched.is_some_and(|w| !w.music_app && !w.topic && !w.vevo)
                        && let Some(id) = &play.item.id
                    {
                        // Plain YouTube: a sign of a video, music only if it says so.
                        out.plain_watched.insert(id.clone());
                    }
                    out.plays.push(play);
                    found = true;
                }
            }
            found
        }
        Kind::YoutubePlaylist | Kind::YoutubeHtml | Kind::Csv | Kind::PlaylistIndex | Kind::MusicLibrary | Kind::M3uPlaylist => false,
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

/// The `v=` of a YouTube watch url.
fn video_id(url: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix("v="))
        .map(|v| v.split('#').next().unwrap_or(v).to_owned())
        .filter(|v| is_video_id(v))
}

/// Looks like a video id: the YouTube id alphabet, with a letter (a date is
/// not one), shorter than a channel or playlist id. Real ones have 11
/// characters; the bounds are loose for other ids (the fake service's).
fn is_video_id(s: &str) -> bool {
    (6..=20).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && s.bytes().any(|b| b.is_ascii_alphabetic())
}

/// A playlist id in a Takeout CSV (`PL…`, the liked list `LM`, `VL…`).
fn is_playlist_id(s: &str) -> bool {
    s.len() >= 13
        && ["PL", "VL", "LM", "OL"].iter().any(|p| s.starts_with(p))
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The endings of an artist's auto-generated channel's name.
const TOPIC_SUFFIXES: [&str; 9] = [
    " - Topic", " – Topic", " — Topic",
    " - тема", " – тема", " — тема",
    " - Тема", " – Тема", " — Тема",
];

/// "Artist - Topic": YouTube's own channel of an artist's songs.
pub(crate) fn is_topic(name: &str) -> bool {
    let n = name.trim();
    TOPIC_SUFFIXES.iter().any(|s| n.ends_with(s))
}

/// "ArtistVEVO": an official VEVO music channel.
fn is_vevo(name: &str) -> bool {
    name.trim().strip_suffix("VEVO").is_some_and(|a| !a.trim().is_empty())
}

/// "Artist - Topic" (the auto-generated channel) → "Artist"; "ArtistVEVO" → "Artist".
pub(crate) fn channel_artist(name: &str) -> String {
    let n = name.trim();
    for suffix in TOPIC_SUFFIXES {
        if let Some(a) = n.strip_suffix(suffix) {
            return a.trim().to_owned();
        }
    }
    match n.strip_suffix("VEVO") {
        Some(a) if !a.trim().is_empty() => a.trim().to_owned(),
        _ => n.to_owned(),
    }
}

/// "Watched Song" in any of the known languages → "Song". A title that is
/// the url itself (a removed video) gives "".
fn watched_title(title: &str) -> String {
    let t = title.trim();
    if t.starts_with("http://") || t.starts_with("https://") {
        return String::new();
    }
    for p in WATCHED_PREFIXES {
        if let Some(rest) = t.strip_prefix(p) {
            return rest.trim().to_owned();
        }
    }
    for s in WATCHED_SUFFIXES {
        if let Some(rest) = t.strip_suffix(s) {
            return rest.trim().to_owned();
        }
    }
    t.to_owned()
}

fn watched(v: &Value) -> Option<Play> {
    let music_app = match str_of(v, "header")? {
        "YouTube Music" => true,
        "YouTube" => false,
        _ => return None,
    };
    let id = video_id(str_of(v, "titleUrl")?)?;
    let start = parse_time(str_of(v, "time")?)?;
    let channel = v.get("subtitles").and_then(Value::as_array).and_then(|s| s.first()).and_then(|s| str_of(s, "name"));
    let artist = channel.map(channel_artist).unwrap_or_default();
    let title = watched_title(str_of(v, "title").unwrap_or_default());
    Some(Play {
        item: Item::new(Service::Youtube, Some(id), &title, &artist, None),
        start_ms: start,
        ms_played: None,
        outcome: Outcome::Unknown,
        watched: Some(Watched {
            music_app,
            topic: channel.is_some_and(is_topic),
            vevo: channel.is_some_and(is_vevo),
        }),
    })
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

/// Words of a title that make a video YouTube Music played a song (a
/// clip, an opening, a cover, a remix): any of them as words of the title.
const MUSIC_TITLE_WORDS: &[&str] = &[
    "ost", "soundtrack", "music video", "official video", "official music video", "official audio", "official lyric",
    "lyric video", "lyrics", "lyric", "audio", "mv", "m v", "opening", "ending", "op", "ed", "op theme", "ed theme",
    "feat", "ft", "prod", "cover", "remix", "nightcore", "speed up", "sped up", "slowed", "reverb", "amv", "mad",
    "instrumental", "acoustic", "lullaby", "the first take", "клип", "клипа", "опенинг", "эндинг", "кавер", "ремикс",
    "акустика", "песня", "саундтрек", "аудио",
];

/// Words of a video's title that say it is music besides
/// [`MUSIC_TITLE_WORDS`]: a fan's upload of a song, a clip edited to one.
const MUSIC_VIDEO_WORDS: &[&str] = &[
    "music", "song", "songs", "piano", "theme", "музыка",
];

/// The same in scripts without spaces between words, found anywhere.
const MUSIC_VIDEO_MARKS: &[&str] = &[
    "歌詞", "主題歌", "挿入歌", "歌ってみた", "弾いてみた", "演奏", "サウンドトラック", "オープニング", "エンディング", "劇伴",
    "ノンクレジット", "ミュージックビデオ",
];

/// Words of a title that clearly mark a non-music video (podcasts, vlogs,
/// trailers, streams, reviews, unboxings, reactions). Never overrides an
/// explicit «- Topic» channel or a saved/liked song id.
const NON_MUSIC_TITLE_WORDS: &[&str] = &[
    "podcast", "подкаст", "trailer", "трейлер", "unboxing", "распаковка", "vlog", "влог", "reaction", "реакция",
    "стрим", "стримы", "стримах", "стримеров", "interview", "интервью", "обзор", "прохождение", "гайд", "tutorial",
];

fn padded_words(title: &str) -> String {
    let words: String = fold(title).chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    format!(" {} ", words.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Whether `title` carries clear non-music markers (podcast, trailer, vlog,
/// reaction, stream, unboxing).
pub(crate) fn non_music_title(title: &str) -> bool {
    let t = padded_words(title);
    NON_MUSIC_TITLE_WORDS.iter().any(|w| t.contains(&format!(" {w} ")))
}

/// A video's title says it is music: [`music_title`], or a word of
/// [`MUSIC_VIDEO_WORDS`] or [`MUSIC_VIDEO_MARKS`].
pub(crate) fn music_video_title(title: &str) -> bool {
    let folded = fold(title);
    let t = padded_words(title);
    music_title(title)
        || MUSIC_VIDEO_WORDS.iter().any(|w| t.contains(&format!(" {w} ")))
        || MUSIC_VIDEO_MARKS.iter().any(|m| folded.contains(m))
}

/// The title says it is music ([`MUSIC_TITLE_WORDS`] or [`MUSIC_VIDEO_MARKS`]).
fn music_title(title: &str) -> bool {
    let folded = fold(title);
    let t = padded_words(title);
    MUSIC_TITLE_WORDS.iter().any(|w| t.contains(&format!(" {w} ")))
        || MUSIC_VIDEO_MARKS.iter().any(|m| folded.contains(m))
}

/// An artist's name as [`is_music_play`] compares channels with it.
pub(crate) fn artist_key(name: &str) -> String {
    fold(&channel_artist(name))
}

/// Whether a play of an export is music (the same for
/// any export, no names of folders or playlists): a service's own history
/// always; an entry of a watch history when its channel is an artist's
/// «- Topic» one (under either header), when its video is one the music
/// side knows (`known`: liked songs, the library's songs, music playlists,
/// the library's own YouTube ids), when its channel is an official VEVO
/// channel or an artist the user has (`artists`, by [`artist_key`]), or when
/// YouTube Music played it and its title says it is a song
/// ([`MUSIC_TITLE_WORDS`] / [`MUSIC_VIDEO_MARKS`]). Anything else of YouTube
/// Music (a podcast, a vlog, a trailer) is no play, nor is plain YouTube.
pub(crate) fn is_music_play(p: &Play, known: &HashSet<String>, artists: &HashSet<String>) -> bool {
    let Some(w) = p.watched else { return true };
    if w.topic || p.item.id.as_ref().is_some_and(|id| known.contains(id)) {
        return true;
    }
    if non_music_title(&p.item.title) {
        return false;
    }
    if w.vevo {
        return true;
    }
    let artist = artist_key(&p.item.artist);
    if artist.chars().count() >= 3 && artists.contains(&artist) {
        return true;
    }
    w.music_app && music_title(&p.item.title)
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
    let Some(rest) = stem.strip_suffix(')') else { return stem };
    match rest.rsplit_once(" (") {
        Some((name, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && !name.trim().is_empty() => name,
        _ => stem,
    }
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
        let Some((_, body)) = cell.split_once("content-cell") else { continue };
        let Some((_, body)) = body.split_once('>') else { continue };
        let body = body.split("</div>").next().unwrap_or(body);
        let mut links = Anchors(body);
        let Some((href, title)) = links.next() else { continue };
        let Some(id) = video_id(&unescape(href)) else { continue };
        found = true;
        let channel = links.next().map(|(_, a)| unescape(a).into_owned());
        let topic = channel.as_deref().is_some_and(is_topic);
        let vevo = channel.as_deref().is_some_and(is_vevo);
        if !music && !topic && !vevo {
            out.plain_watched.insert(id.clone());
        }
        // The date is the last line that is not a link.
        let Some(start) = body
            .rsplit("<br>")
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.contains('<'))
            .and_then(|l| parse_activity_time(&unescape(l)))
        else {
            continue;
        };
        let title = unescape(title);
        let title = if title.starts_with("http://") || title.starts_with("https://") { "" } else { title.trim() };
        let artist = channel.as_deref().map(channel_artist).unwrap_or_default();
        out.plays.push(Play {
            item: Item::new(Service::Youtube, Some(id), title, &artist, None),
            start_ms: start,
            ms_played: None,
            outcome: Outcome::Unknown,
            watched: Some(Watched { music_app: music, topic, vevo }),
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
            Some((h, m)) => (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?),
            None if rest.len() > 2 && rest.bytes().all(|b| b.is_ascii_digit()) => (
                rest[..rest.len() - 2].parse().ok()?,
                rest[rest.len() - 2..].parse().ok()?,
            ),
            None => (rest.parse().ok()?, 0),
        };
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

/// A My Activity date as unix ms: `Oct 15, 2026, 4:55:46 PM IDT` (with a
/// narrow no-break space before `PM` at times), `15 окт. 2026 г., 16:55:46
/// MSK`, `15.10.2026, 16:55:46 GMT+03:00`, or ISO-8601.
pub(crate) fn parse_activity_time(s: &str) -> Option<UnixMs> {
    if let Some(t) = parse_time(s) {
        return Some(t);
    }
    let s = s.replace(['\u{202f}', '\u{a0}', ','], " ");
    let (mut year, mut mon, mut day) = (None, None, None);
    let mut hms = None;
    let mut pm = None;
    let mut offset = 0;
    for token in s.split_whitespace() {
        let lower = token.to_lowercase();
        if token.contains(':') && token.starts_with(|c: char| c.is_ascii_digit()) {
            let mut parts = token.split(':').map(|p| p.parse::<i8>().ok());
            hms = Some((parts.next()??, parts.next()??, parts.next().flatten().unwrap_or(0)));
        } else if matches!(lower.as_str(), "am" | "a.m." | "pm" | "p.m.") {
            pm = Some(lower.starts_with('p'));
        } else if token.bytes().all(|b| b.is_ascii_digit()) {
            match token.len() {
                4 => year = token.parse::<i16>().ok(),
                1 | 2 if day.is_none() => day = token.parse::<i8>().ok(),
                _ => {}
            }
        } else if let [d, m, y] = token.split('.').collect::<Vec<_>>()[..]
            && let (Ok(d), Ok(m), Ok(y)) = (d.parse(), m.parse(), y.parse())
        {
            (day, mon, year) = (Some(d), Some(m), Some(y));
        } else if let Some(m) = month(token) {
            mon = Some(m);
        } else if let Some(o) = zone_offset(token) {
            offset = o;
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
    Some(utc - i64::from(offset) * 60_000)
}

#[cfg(test)]
#[path = "export_tests.rs"]
mod tests;
