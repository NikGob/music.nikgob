//! Library rows → view rows: resolves cover paths, palette seeds and the
//! quality label. Caches per-release cover lookups.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nikgob_core::model::{ArtistId, Codec, PlaylistId, Release, ReleaseId, Source, SourceKind};
use nikgob_library::{
    ArtistRow, Library, ListingEntry, PlaylistKind, PlaylistSummary, ReleaseListing, ReleaseProgress, ReleaseRow, TrackRow,
};
use nikgob_view as v;

use crate::home::Home;
use crate::playlist_cover;

/// A stream artist's image url (from a service) as a cover.
fn web_image(images: &[String]) -> Option<v::Cover> {
    images.iter().find(|i| nikgob_library::is_web_ref(i)).map(|i| v::Cover::web(i.clone()))
}

type CoverCache = HashMap<String, (i64, String)>;

/// Shared lookup caches across a [`Resolver`] and all of its [`Resolver::fork`]
/// handles so background threads (`nikgob-home`, `nikgob-library`,
/// `nikgob-search`) reuse one warm copy instead of duplicating 11 maps each.
#[derive(Default)]
struct ResolverCache {
    covers: HashMap<ReleaseId, Option<v::Cover>>,
    /// Palette seeds of every release, read in one query on the first cover
    /// miss and dropped with `covers`. Some is exhaustive, including missing rows.
    seeds: Option<HashMap<ReleaseId, u32>>,
    releases_can_get_better: Option<HashSet<ReleaseId>>,
    better: Option<CoverCache>,
    hd: Option<CoverCache>,
    web_covers: Option<CoverCache>,
    yt_release_covers: Option<HashMap<ReleaseId, String>>,
    copies: Option<HashMap<String, PathBuf>>,
    /// Artist photos on disk, and whether the user chose each; loaded on
    /// first use.
    photos: Option<HashMap<ArtistId, (v::Cover, bool)>>,
    /// Readable names of artists and their roles (`artist_latin`), loaded
    /// on first use and dropped with `photos`.
    names: Option<HashMap<ArtistId, (Option<String>, bool)>>,
    /// Fallback local release cover for artists without a portrait photo.
    artist_covers: Option<HashMap<ArtistId, (ReleaseId, String)>>,
    /// Invalidation generations last applied to this shared cache.
    seen_hd: u64,
    seen_covers: u64,
    seen_photos: u64,
}

pub struct Resolver {
    collages: playlist_cover::Collages,
    lib: Library,
    root: PathBuf,
    cache: Arc<parking_lot::RwLock<ResolverCache>>,
    /// How many times the covers and the photos were invalidated, shared
    /// with every resolver forked from this one ([`Self::fork`]): one
    /// invalidated anywhere drops the shared caches before next read.
    stale: Arc<Stale>,
    /// What the files played lately say of their sound (shared with the
    /// forks and with the threads that read them ahead).
    facts: FactsCache,
}

/// See [`Resolver::stale`].
#[derive(Default)]
struct Stale {
    hd: AtomicU64,
    covers: AtomicU64,
    photos: AtomicU64,
}

/// What playing a file needs of its tags, read once with them: its track
/// and album gains (R128 or ReplayGain, dB; 0 without one), its channels and
/// the tags themselves without the cover picture (the info panel and the
/// embedded lyrics read them when it starts).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FileFacts {
    pub gain_db: f32,
    pub album_gain_db: Option<f32>,
    pub channels: Option<u8>,
    pub tags: Option<Arc<nikgob_import::tags::TagSet>>,
}

impl FileFacts {
    /// Effective normalization gain in dB: album gain when `prefer_album` is set
    /// and the file carries an album gain tag, otherwise the track gain.
    pub(crate) fn effective_gain(&self, prefer_album: bool) -> f32 {
        if prefer_album {
            self.album_gain_db.unwrap_or(self.gain_db)
        } else {
            self.gain_db
        }
    }
}

/// [`FileFacts`] kept this many files at most (then forgotten at once).
const FACTS_KEPT: usize = 256;

/// The [`FileFacts`] of the files played lately, each with the file's
/// modification time then (a file written since is read again). A start
/// reads its file's tags here at most once: the gain for the engine, the
/// channels for «Источник и качество», the tags for the info panel and the
/// lyrics; the next track's are read ahead off the loop.
#[derive(Clone, Default)]
pub(crate) struct FactsCache(Arc<parking_lot::Mutex<HashMap<PathBuf, (Option<std::time::SystemTime>, FileFacts)>>>);

impl FactsCache {
    /// The facts of `path` if they are kept and the file is as it was.
    pub(crate) fn get(&self, path: &Path) -> Option<FileFacts> {
        let (at, facts) = self.0.lock().get(path).cloned()?;
        (at == modified(path)).then_some(facts)
    }

    /// The facts of `path`: kept, or read now and kept.
    pub(crate) fn of(&self, path: &Path) -> FileFacts {
        if let Some(f) = self.get(path) {
            return f;
        }
        let at = modified(path);
        // A file that breaks the tag reader is kept as one without tags,
        // not read again and again (nor left half read by its thread).
        let facts = std::panic::catch_unwind(|| read_facts(path)).unwrap_or_else(|_| {
            log::warn!("{}: its tags could not be read", path.display());
            FileFacts::default()
        });
        let mut kept = self.0.lock();
        if kept.len() >= FACTS_KEPT {
            // Evict half the cache instead of dropping every entry at once.
            let drop_n = kept.len() / 2;
            let victims: Vec<PathBuf> = kept.keys().take(drop_n).cloned().collect();
            for k in victims {
                kept.remove(&k);
            }
        }
        kept.insert(path.to_owned(), (at, facts.clone()));
        facts
    }

    /// The tags of `path` (without the cover picture): kept, or read now.
    pub(crate) fn tags(&self, path: &Path) -> Option<nikgob_import::tags::TagSet> {
        self.of(path).tags.map(|t| (*t).clone())
    }

    /// A guess at the gain of `path` before its tags are read: the middle
    /// one of the gains of the files beside it read lately (an album's
    /// tracks are mastered alike), else of every file read lately, else
    /// none (0 dB). Files whose tags did not read do not count.
    pub(crate) fn guess_gain(&self, path: &Path) -> f32 {
        let kept = self.0.lock();
        let read = kept.iter().filter(|(_, (_, f))| f.tags.is_some());
        let dir = path.parent();
        let beside: Vec<f32> = read
            .clone()
            .filter(|(p, _)| p.parent() == dir)
            .map(|(_, (_, f))| f.gain_db)
            .collect();
        let gains = if beside.is_empty() { read.map(|(_, (_, f))| f.gain_db).collect() } else { beside };
        median(gains).unwrap_or(0.0)
    }
}

/// The middle value of `values` (the mean of the two middle ones for an
/// even count); none of none.
fn median(mut values: Vec<f32>) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f32::total_cmp);
    let m = values.len() / 2;
    Some(if values.len() % 2 == 0 { (values[m - 1] + values[m]) / 2.0 } else { values[m] })
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Reads the [`FileFacts`] of `path` from its tags (none when it does not
/// read). The gain is normalized to −18 LUFS (the ReplayGain 2.0
/// reference; R128 gains are relative to −23 LUFS).
fn read_facts(path: &Path) -> FileFacts {
    let Ok((mut tags, info)) = nikgob_import::tags::read_tags(path) else {
        return FileFacts::default();
    };
    // The picture is large and nobody here wants it.
    tags.cover = None;
    FileFacts {
        gain_db: tags
            .r128_track_gain
            .map(|q| f32::from(q) / 256.0 + 5.0)
            .or(tags.replaygain_track_gain_db.filter(|v| v.is_finite()))
            .unwrap_or(0.0),
        album_gain_db: tags
            .r128_album_gain
            .map(|q| f32::from(q) / 256.0 + 5.0)
            .or(tags.replaygain_album_gain_db.filter(|v| v.is_finite())),
        channels: info.channels,
        tags: Some(Arc::new(tags)),
    }
}

impl Resolver {
    pub fn new(lib: Library, root: PathBuf) -> Self {
        Self {
            collages: playlist_cover::Collages::default(),
            lib,
            root,
            cache: Arc::new(parking_lot::RwLock::new(ResolverCache::default())),
            stale: Arc::new(Stale::default()),
            facts: FactsCache::default(),
        }
    }

    /// A resolver handle for another thread (`nikgob-home`, `nikgob-library`,
    /// `nikgob-search`) sharing the same synchronized cache and invalidation
    /// counters as this resolver.
    pub(crate) fn fork(&self) -> Self {
        Self {
            collages: self.collages.clone(),
            lib: self.lib.clone(),
            root: self.root.clone(),
            cache: Arc::clone(&self.cache),
            stale: Arc::clone(&self.stale),
            facts: self.facts.clone(),
        }
    }

    pub(crate) fn notify_collages(&mut self, later: crossbeam_channel::Sender<crate::Later>) {
        self.collages.notify(later);
    }

    /// The library this resolver reads.
    pub(crate) fn library(&self) -> &Library {
        &self.lib
    }

    /// What the files played lately say of their sound ([`FactsCache`]).
    pub(crate) fn facts(&self) -> &FactsCache {
        &self.facts
    }

    fn stale_now(&self) -> (u64, u64, u64) {
        (
            self.stale.hd.load(Ordering::Acquire),
            self.stale.covers.load(Ordering::Acquire),
            self.stale.photos.load(Ordering::Acquire),
        )
    }

    /// Drops what an invalidation (here or in a fork) made stale.
    fn sync(&self) {
        let (hd, covers, photos) = self.stale_now();
        {
            let r = self.cache.read();
            if r.seen_hd == hd && r.seen_covers == covers && r.seen_photos == photos {
                return;
            }
        }
        let mut c = self.cache.write();
        if c.seen_covers != covers {
            c.covers.clear();
            c.seeds = None;
            c.releases_can_get_better = None;
            c.better = None;
            c.hd = None;
            c.web_covers = None;
            c.yt_release_covers = None;
            c.copies = None;
            c.artist_covers = None;
            c.seen_covers = covers;
            c.seen_hd = hd;
        } else if c.seen_hd != hd {
            c.hd = None;
            c.seen_hd = hd;
        }
        if c.seen_photos != photos {
            c.photos = None;
            c.names = None;
            c.artist_covers = None;
            c.seen_photos = photos;
        }
    }

    /// The library root relative locators are under.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A locator or cover ref as an absolute path.
    pub fn path(&self, locator: &str) -> PathBuf {
        let p = Path::new(locator);
        if p.is_absolute() {
            p.to_owned()
        } else {
            self.root.join(p)
        }
    }

    pub(crate) fn invalidate_hd(&self) {
        self.stale.hd.fetch_add(1, Ordering::AcqRel);
    }

    fn hd_url(&mut self, id: ReleaseId) -> Option<String> {
        self.sync();
        let key = crate::hd_covers::key(id);
        {
            let r = self.cache.read();
            if let Some(cache) = &r.hd {
                return cache.get(&key).and_then(|(_, url)| (!url.is_empty()).then(|| url.clone()));
            }
        }
        let stamp = self.stale_now();
        let loaded = self.lib.cache_prefix(crate::hd_covers::PREFIX).unwrap_or_default();
        let found = loaded.get(&key).and_then(|(_, url)| (!url.is_empty()).then(|| url.clone()));
        let mut c = self.cache.write();
        let cur = self.stale_now();
        if cur.0 == stamp.0 && cur.1 == stamp.1 && c.seen_hd == stamp.0 && c.seen_covers == stamp.1 {
            c.hd.get_or_insert(loaded);
        }
        found
    }

    fn web_cover_url(&mut self, id: ReleaseId) -> Option<String> {
        self.sync();
        let prefix = nikgob_library::RELEASE_WEB_COVER_PREFIX;
        let key = format!("{prefix}{id}");
        {
            let r = self.cache.read();
            if let Some(cache) = &r.web_covers {
                return cache.get(&key).and_then(|(_, url)| nikgob_library::is_web_ref(url).then(|| url.clone()));
            }
        }
        let covers_gen = self.stale_now().1;
        let loaded = self.lib.cache_prefix(prefix).unwrap_or_default();
        let found = loaded.get(&key).and_then(|(_, url)| nikgob_library::is_web_ref(url).then(|| url.clone()));
        let mut c = self.cache.write();
        if self.stale_now().1 == covers_gen && c.seen_covers == covers_gen {
            c.web_covers.get_or_insert(loaded);
        }
        found
    }

    fn yt_release_cover_url(&mut self, id: ReleaseId) -> Option<String> {
        self.sync();
        {
            let r = self.cache.read();
            if let Some(cache) = &r.yt_release_covers {
                return cache.get(&id).map(|video| format!("https://i.ytimg.com/vi/{video}/hqdefault.jpg"));
            }
        }
        let covers_gen = self.stale_now().1;
        let loaded = self.lib.release_youtube_covers().unwrap_or_default();
        let found = loaded.get(&id).map(|video| format!("https://i.ytimg.com/vi/{video}/hqdefault.jpg"));
        let mut c = self.cache.write();
        if self.stale_now().1 == covers_gen && c.seen_covers == covers_gen {
            c.yt_release_covers.get_or_insert(loaded);
        }
        found
    }

    fn better_cover_url(&mut self, id: ReleaseId, cover_ref: Option<&str>) -> Option<String> {
        self.sync();
        let key = crate::better_covers::Target::Release(id).key();
        {
            let r = self.cache.read();
            if let Some(cache) = &r.better {
                return cache
                    .get(&key)
                    .and_then(|(_, value)| crate::better_covers::cached_url(value, cover_ref));
            }
        }
        let covers_gen = self.stale_now().1;
        let loaded = self.lib.cache_prefix(crate::better_covers::RELEASE_PREFIX).unwrap_or_default();
        let found = loaded
            .get(&key)
            .and_then(|(_, value)| crate::better_covers::cached_url(value, cover_ref));
        let mut c = self.cache.write();
        if self.stale_now().1 == covers_gen && c.seen_covers == covers_gen {
            c.better.get_or_insert(loaded);
        }
        found
    }

    fn palette_seed(&mut self, id: ReleaseId) -> Option<u32> {
        self.sync();
        {
            let r = self.cache.read();
            if let Some(seeds) = &r.seeds {
                return seeds.get(&id).copied();
            }
        }
        let covers_gen = self.stale_now().1;
        let loaded = self.lib.palette_seeds().unwrap_or_default();
        let found = loaded.get(&id).copied();
        let mut c = self.cache.write();
        if self.stale_now().1 == covers_gen && c.seen_covers == covers_gen {
            c.seeds.get_or_insert(loaded);
        }
        found
    }

    fn can_release_get_better(&mut self, id: ReleaseId) -> bool {
        self.sync();
        {
            let r = self.cache.read();
            if let Some(set) = &r.releases_can_get_better {
                return set.contains(&id);
            }
        }
        let covers_gen = self.stale_now().1;
        let loaded = self.lib.releases_can_get_better().unwrap_or_default();
        let found = loaded.contains(&id);
        let mut c = self.cache.write();
        if self.stale_now().1 == covers_gen && c.seen_covers == covers_gen {
            c.releases_can_get_better.get_or_insert(loaded);
        }
        found
    }

    fn fallback_cover(&mut self, id: ReleaseId, better: Option<String>) -> Option<v::Cover> {
        better.or_else(|| self.hd_url(id))
            .or_else(|| self.web_cover_url(id))
            .or_else(|| self.yt_release_cover_url(id))
            .map(v::Cover::web)
    }

    fn local_cover(&mut self, id: ReleaseId, reference: &str) -> Option<PathBuf> {
        let path = self.path(reference);
        if path.is_file() {
            return Some(path);
        }
        self.sync();
        let key = id.to_string();
        {
            let r = self.cache.read();
            if let Some(copies) = &r.copies {
                return copies.get(&key).filter(|p| p.exists()).cloned();
            }
        }
        let covers_gen = self.stale_now().1;
        let loaded = self.lib.local_pictures("release").unwrap_or_default();
        let found = loaded.get(&key).filter(|p| p.exists()).cloned();
        let mut c = self.cache.write();
        if self.stale_now().1 == covers_gen && c.seen_covers == covers_gen {
            c.copies.get_or_insert(loaded);
        }
        found
    }

    fn cover_for(&mut self, release: Option<ReleaseId>, cover_ref: Option<&str>) -> Option<v::Cover> {
        let id = release?;
        self.sync();
        {
            let r = self.cache.read();
            if let Some(c) = r.covers.get(&id) {
                return c.clone();
            }
        }
        let covers_gen = self.stale_now().1;
        let better = self.better_cover_url(id, cover_ref);
        let cover = match cover_ref {
            None => self.fallback_cover(id, better),
            // A stream album's cover (or real art found for a poor thumbnail) until a file brings one.
            Some(r) if nikgob_library::is_web_ref(r) => Some(v::Cover::web(better.unwrap_or_else(|| r.to_owned()))),
            Some(r) => {
                if let Some(path) = self.local_cover(id, r) {
                    if let Some(url) = better
                        && crate::better_covers::poor(Some(r), image::image_dimensions(&path).ok())
                    {
                        Some(v::Cover::web(url))
                    } else {
                        let ambient = [path.with_extension("ambient.png"), path.with_file_name("ambient.png")]
                            .into_iter()
                            .find(|a| a.exists());
                        let seed = self.palette_seed(id);
                        Some(v::Cover { ambient, path, seed })
                    }
                } else {
                    self.fallback_cover(id, better)
                }
            }
        };
        let mut c = self.cache.write();
        if self.stale_now().1 == covers_gen && c.seen_covers == covers_gen {
            c.covers.insert(id, cover.clone());
        }
        cover
    }

    /// The photo of an artist, if one was downloaded and is still on disk.
    /// A role (an anime character) shows only a photo the user chose.
    pub fn photo(&mut self, id: ArtistId) -> Option<v::Cover> {
        self.sync();
        let entry = {
            let r = self.cache.read();
            r.photos.as_ref().map(|m| m.get(&id).cloned())
        };
        let entry = match entry {
            Some(found) => found,
            None => {
                let photos_gen = self.stale_now().2;
                let stored = self.lib.artist_photos().unwrap_or_default();
                let locked = self.lib.locked_artist_photos().unwrap_or_default();
                // Photos whose file is not on this device: the copies taken from
                // another one by their hash.
                let copies = self.lib.local_pictures("artist").unwrap_or_default();
                let map: HashMap<ArtistId, (v::Cover, bool)> = stored
                    .into_iter()
                    .filter_map(|(id, p)| {
                        let path = self.path(&p);
                        if path.exists() {
                            return Some((id, path));
                        }
                        let copy = copies.get(&id.to_string()).filter(|p| p.exists())?;
                        Some((id, copy.clone()))
                    })
                    .map(|(id, path)| (id, (v::Cover { path, seed: None, ambient: None }, locked.contains(&id))))
                    .collect();
                let found = map.get(&id).cloned();
                let mut c = self.cache.write();
                if self.stale_now().2 == photos_gen && c.seen_photos == photos_gen {
                    c.photos.get_or_insert(map);
                }
                found
            }
        };
        let (cover, chosen) = entry?;
        (chosen || !self.is_role(id)).then_some(cover)
    }

    fn artist_latin_entry(&mut self, id: ArtistId) -> Option<(Option<String>, bool)> {
        self.sync();
        {
            let r = self.cache.read();
            if let Some(names) = &r.names {
                return names.get(&id).cloned();
            }
        }
        let photos_gen = self.stale_now().2;
        let loaded = self.lib.artist_latin_names().unwrap_or_default();
        let found = loaded.get(&id).cloned();
        let mut c = self.cache.write();
        if self.stale_now().2 == photos_gen && c.seen_photos == photos_gen {
            c.names.get_or_insert(loaded);
        }
        found
    }

    /// The artist is a role ([`nikgob_library::Library::mark_voice_roles`]).
    fn is_role(&mut self, id: ArtistId) -> bool {
        self.artist_latin_entry(id).is_some_and(|(_, role)| role)
    }

    /// What an artist's card shows: its downloaded portrait photo, else a
    /// service's image, else a local cover from one of their releases in the
    /// library — never an automatic one for a role.
    fn artist_image(&mut self, id: ArtistId, images: &[String]) -> Option<v::Cover> {
        let photo = self.photo(id);
        if photo.is_some() || self.is_role(id) {
            return photo;
        }
        web_image(images).or_else(|| self.artist_fallback_cover(id))
    }

    fn artist_fallback_cover(&mut self, id: ArtistId) -> Option<v::Cover> {
        self.sync();
        let hit = {
            let r = self.cache.read();
            r.artist_covers.as_ref().map(|m| m.get(&id).cloned())
        };
        let (rid, cover_ref) = match hit {
            Some(found) => found?,
            None => {
                let stamp = self.stale_now();
                let loaded = self.lib.artist_fallback_covers().unwrap_or_default();
                let found = loaded.get(&id).cloned();
                let mut c = self.cache.write();
                let cur = self.stale_now();
                if cur.1 == stamp.1 && cur.2 == stamp.2 && c.seen_covers == stamp.1 && c.seen_photos == stamp.2 {
                    c.artist_covers.get_or_insert(loaded);
                }
                found?
            }
        };
        self.cover_for(Some(rid), Some(&cover_ref))
    }

    /// The Latin name to show beside `name` (only a name in a foreign
    /// script has one) and whether the artist is a role.
    pub fn latin_name(&mut self, id: ArtistId, name: &str) -> (Option<String>, bool) {
        let Some((latin, role)) = self.artist_latin_entry(id) else {
            return (None, false);
        };
        let shown = latin
            .filter(|l| nikgob_core::names::foreign_script(name) && nikgob_core::names::name_key(l) != nikgob_core::names::name_key(name));
        (shown, role)
    }

    /// Reload artist photos (and readable names) from the library on next
    /// use (in the forks too).
    pub fn invalidate_photos(&mut self) {
        self.stale.photos.fetch_add(1, Ordering::AcqRel);
        self.sync();
    }

    /// Forget cached covers (after an import changed them), in the forks too.
    pub fn invalidate(&mut self) {
        self.stale.covers.fetch_add(1, Ordering::AcqRel);
        self.sync();
    }

    /// The cover of a release (its file, or a service's https url).
    pub fn release_cover(&mut self, id: ReleaseId) -> Option<v::Cover> {
        self.sync();
        {
            let r = self.cache.read();
            if let Some(c) = r.covers.get(&id) {
                return c.clone();
            }
        }
        // Only callers with an id alone need a lookup. A row with a NULL
        // cover reference already tells us the album has no cover.
        let reference = self.lib.get_release(id).ok().flatten().and_then(|r| r.cover_ref);
        self.cover_for(Some(id), reference.as_deref())
    }

    /// A world with its stage cover (and the larger one, if one was found).
    pub fn world(&mut self, w: &v::World) -> v::World {
        v::World {
            cover: w.release.and_then(|r| self.release_cover(r)),
            cover_hd: w.release.and_then(|r| self.hd_url(r)).map(v::Cover::web),
            ..w.clone()
        }
    }

    /// A world's page: its albums with how much of each was heard, its new
    /// album of the services and its liked tracks.
    pub fn world_view(&mut self, w: &crate::home_v2::WorldParts, new_album: Option<v::StreamAlbumCard>) -> v::WorldView {
        self.world_view_in(w, new_album, nikgob_core::i18n::locale())
    }

    /// Locale-explicit [`Self::world_view`].
    pub fn world_view_in(
        &mut self,
        w: &crate::home_v2::WorldParts,
        new_album: Option<v::StreamAlbumCard>,
        loc: nikgob_core::i18n::Locale,
    ) -> v::WorldView {
        let albums = w
            .albums
            .iter()
            .map(|(r, heard, total)| v::WorldAlbum { card: self.release(r), heard: *heard, total: *total })
            .collect();
        let rows: Vec<TrackRow> = w.liked.iter().filter_map(|t| self.lib.get_track_row(*t).ok().flatten()).collect();
        let liked = rows.iter().map(|t| self.track_in(t, loc)).collect();
        v::WorldView { world: self.world(&w.world), albums, new_album, liked, mixes: Vec::new() }
    }

    #[cfg(test)]
    pub fn track(&mut self, r: &TrackRow) -> v::TrackRow {
        self.track_in(r, nikgob_core::i18n::locale())
    }

    pub fn track_in(&mut self, r: &TrackRow, loc: nikgob_core::i18n::Locale) -> v::TrackRow {
        let uses_twin = r.recording_local
            && (!r.has_local
                || r.quality.is_some_and(|q| q <= nikgob_core::model::score::SAVED_STREAM));
        let (quality, source, clip) = if uses_twin {
            let twin = self
                .lib
                .recording_local_source(r.id)
                .ok()
                .flatten()
                .filter(|s| s.quality_score > nikgob_core::model::score::SAVED_STREAM);
            let q = twin.as_ref().map(|s| {
                let check = self.lib.quality_check(s.id).ok().flatten().map(|c| c.summary());
                nikgob_core::quality::row_label_in(&s.codec, check.as_ref(), loc)
            });
            (q, Some(SourceKind::LocalFile), false)
        } else {
            (
                r.codec.as_ref().map(|c| nikgob_core::quality::row_label_in(c, r.check.as_ref(), loc)),
                r.active_kind,
                r.is_clip(),
            )
        };
        v::TrackRow {
            id: r.id,
            // A clip without its song by the song's title («AIYOU»).
            title: crate::streams::shown_title(r),
            artist: r.artist.clone(),
            album: r.album.clone(),
            release_id: r.release_id,
            artists: (&r.credit).into(),
            disc_no: r.disc_no,
            track_no: r.track_no,
            duration: r.duration_ms.map(|ms| Duration::from_millis(u64::from(ms))),
            // Honest about a "FLAC" plainly made from an MP3 («FLAC из MP3
            // ~192»); a doubt is said only in the quality panel.
            quality,
            source,
            has_local: r.has_local,
            liked: r.liked,
            // A clip has no album: its song's art when it was found, else
            // the video's own picture. So has a song YouTube Music named no
            // album for (its top search result) until its details come: its
            // picture is the album art between black bars, cut out on load.
            cover: self.cover_for(r.release_id, r.cover_ref.as_deref()).or_else(|| {
                let art = r
                    .is_clip()
                    .then(|| crate::better_covers::cached(&self.lib, crate::better_covers::Target::Track(r.id), None))
                    .flatten();
                if let Some(url) = art {
                    return Some(v::Cover::web(url));
                }
                let video = r.youtube_id.clone().or_else(|| {
                    r.release_id
                        .is_none()
                        .then(|| self.lib.track_youtube_locator(r.id).ok().flatten())
                        .flatten()
                })?;
                Some(v::Cover::web(format!("https://i.ytimg.com/vi/{video}/hqdefault.jpg")))
            }),
            clip,
            in_library: r.in_library,
            temporary: r.is_temporary(),
            recording_local: r.recording_local,
        }
    }

    pub fn release_card(&mut self, r: &Release, local: u32, total: Option<u32>, liked: bool) -> v::ReleaseCard {
        v::ReleaseCard {
            id: r.id,
            title: r.title.clone(),
            artist: r.artist_credit.display(),
            artists: (&r.artist_credit).into(),
            year: r.year,
            release_type: r.release_type,
            cover: self.cover_for(Some(r.id), r.cover_ref.as_deref()),
            local_tracks: local,
            total_tracks: total,
            liked,
            added_at: r.added_at,
            better: local > 0 && self.can_release_get_better(r.id),
            mine: None,
            mine_local: local,
            whole: false,
        }
    }

    /// [`Self::release_card`] with the user's songs of it counted.
    fn release_card_of(&mut self, r: &Release, p: &ReleaseProgress, liked: bool) -> v::ReleaseCard {
        let mut card = self.release_card(r, p.local, Some(p.total), liked);
        card.mine = p.partial().then_some(p.wanted);
        card.mine_local = p.wanted_local;
        card.whole = p.whole;
        card
    }

    /// A streamed album outside the library as a card of its service.
    pub fn stream_album(
        &mut self,
        remote: &nikgob_core::streaming::RemoteId,
        r: &Release,
        progress: Option<ReleaseProgress>,
    ) -> v::StreamAlbumCard {
        let have = progress.map_or_else(v::AlbumHave::default, |p| v::AlbumHave {
            local: p.local,
            in_library: p.in_library,
            total: p.total.max(r.total_tracks.unwrap_or(0)),
            mine: p.partial().then_some(p.wanted),
        });
        v::StreamAlbumCard {
            remote: remote.clone(),
            title: r.title.clone(),
            artist: r.artist_credit.display(),
            // Library ids, not the service's: no links.
            artists: v::StreamArtistLinks::default(),
            year: r.year,
            release_type: r.release_type,
            cover_url: self
                .cover_for(Some(r.id), r.cover_ref.as_deref())
                .and_then(|c| c.web_url().map(str::to_owned)),
            total_tracks: r.total_tracks,
            release: None,
            have,
        }
    }

    pub fn release(&mut self, r: &ReleaseRow) -> v::ReleaseCard {
        let p = r.progress();
        self.release_card_of(&r.release, &p, r.liked)
    }

    pub fn artist(&mut self, a: &ArtistRow) -> v::ArtistCard {
        let (latin, character) = self.latin_name(a.artist.id, &a.artist.name);
        v::ArtistCard {
            id: a.artist.id,
            name: a.artist.name.clone(),
            image: self.artist_image(a.artist.id, &a.artist.images),
            liked: a.liked,
            track_count: a.local_track_count,
            latin,
            character,
        }
    }

    pub fn playlist(&mut self, p: &PlaylistSummary) -> v::PlaylistCard {
        let cover_mode = playlist_cover::mode_of(p.cover.as_deref());
        let (cover, covers) = match (p.id, cover_mode) {
            // "Любимые" keeps its heart.
            (None, _) => (None, Vec::new()),
            (Some(id), v::PlaylistCoverMode::Custom) => {
                let c = p.cover.as_ref().and_then(|c| {
                    if nikgob_library::is_web_ref(c) {
                        return Some(v::Cover::web(c.clone()));
                    }
                    let path = self.path(c);
                    let path = if path.exists() {
                        path
                    } else {
                        self.lib.local_picture("playlist", &id.to_string()).ok().flatten().filter(|p| p.exists())?
                    };
                    Some(v::Cover { path, seed: None, ambient: None })
                });
                (c, Vec::new())
            }
            (Some(id), mode) => self.auto_cover(id, mode),
        };
        let service = p
            .id
            .and_then(|id| self.lib.playlist_remote(id).ok().flatten())
            .map(|link| link.remote.service);
        v::PlaylistCard {
            id: p.id.unwrap_or(v::LIKED_PLAYLIST),
            name: p.name.clone(),
            cover,
            covers,
            track_count: p.track_count,
            pinned: p.kind == PlaylistKind::Liked,
            cover_mode,
            service,
        }
    }

    /// A collage / smart cover from the playlist's album covers: of their
    /// local (or mesh-cached) files, else (a playlist of stream songs) a live
    /// mosaic of distinct covers or the most common album cover, a gradient
    /// only when no album has a cover.
    fn auto_cover(&mut self, id: PlaylistId, mode: v::PlaylistCoverMode) -> (Option<v::Cover>, Vec<v::Cover>) {
        self.sync();
        let all = self.lib.playlist_cover_refs(id).unwrap_or_default();
        // Resolve local covers, falling back to mesh-synced local picture cache
        // (same as `cover_for`), checked once per album.
        let mut resolved_local: HashMap<ReleaseId, Option<PathBuf>> = HashMap::new();
        let refs: Vec<(ReleaseId, PathBuf)> = all
            .iter()
            .filter(|(_, c)| !nikgob_library::is_web_ref(c))
            .filter_map(|(r, c)| {
                let p = resolved_local
                    .entry(*r)
                    .or_insert_with(|| self.local_cover(*r, c))
                    .clone()?;
                Some((*r, p))
            })
            .collect();
        let plain = |path: PathBuf| v::Cover { path, seed: None, ambient: None };
        let web: Vec<(ReleaseId, PathBuf)> = all
            .iter()
            .filter(|(_, c)| nikgob_library::is_web_ref(c))
            .map(|(r, c)| (*r, PathBuf::from(c)))
            .collect();
        let mut live_mosaic = || -> Vec<v::Cover> {
            let mut distinct: Vec<v::Cover> = Vec::new();
            for (r, c) in &all {
                if let Some(cov) = self.cover_for(Some(*r), Some(c))
                    && (cov.path.to_str().is_some_and(nikgob_library::is_web_ref) || cov.path.exists())
                    && !distinct.iter().any(|d| d.path == cov.path)
                {
                    distinct.push(cov);
                    if distinct.len() == 4 {
                        break;
                    }
                }
            }
            let min_tiles = match mode {
                v::PlaylistCoverMode::Collage => 2,
                v::PlaylistCoverMode::Smart => 4,
                v::PlaylistCoverMode::Custom => usize::MAX,
            };
            if distinct.len() >= min_tiles { distinct } else { Vec::new() }
        };
        match playlist_cover::pick(&refs, mode) {
            playlist_cover::Pick::Collage(files) => {
                if let Some(path) = self.collages.get(&self.root, id, &files) {
                    (Some(plain(path)), Vec::new())
                } else {
                    let tiles: Vec<_> = files.into_iter().map(plain).collect();
                    (tiles.first().cloned(), tiles)
                }
            }
            playlist_cover::Pick::Single(r) => {
                let tiles = live_mosaic();
                (self.release_cover(r), tiles)
            }
            // No local covers (e.g. streaming playlist): show live mosaic when
            // enough distinct web covers exist, with single cover as fallback.
            playlist_cover::Pick::Placeholder => {
                let tiles = live_mosaic();
                let single = match playlist_cover::pick(&web, v::PlaylistCoverMode::Custom) {
                    playlist_cover::Pick::Single(r) => self.release_cover(r),
                    _ => playlist_cover::placeholder(&self.root, &id.to_string()).map(plain),
                };
                (single, tiles)
            }
        }
    }

    /// The page of an album as `rules` say ([`ReleaseListing::plan`]: what
    /// is the user's, what opens, the other versions).
    pub fn release_detail(
        &mut self,
        r: &Release,
        listing: &ReleaseListing,
        liked: bool,
        rules: nikgob_library::AlbumRules,
    ) -> v::ReleaseDetail {
        self.release_detail_in(r, listing, liked, rules, nikgob_core::i18n::locale())
    }

    /// Locale-explicit [`Self::release_detail`].
    pub fn release_detail_in(
        &mut self,
        r: &Release,
        listing: &ReleaseListing,
        liked: bool,
        rules: nikgob_library::AlbumRules,
        loc: nikgob_core::i18n::Locale,
    ) -> v::ReleaseDetail {
        let p = listing.progress;
        let tracks: Vec<v::TrackRow> = listing.tracks().map(|t| self.track_in(t, loc)).collect();
        let plan = listing.plan(rules);
        let membership = &plan.membership;
        let marks: Vec<v::AlbumMark> = listing
            .tracks()
            .map(|t| match membership.get(&t.id) {
                Some(nikgob_library::Membership::Wanted) | None => v::AlbumMark::Mine,
                Some(nikgob_library::Membership::Variant) => v::AlbumMark::Version,
                Some(nikgob_library::Membership::Excluded) => v::AlbumMark::Left,
                Some(nikgob_library::Membership::Undecided) => v::AlbumMark::Catalog,
            })
            .collect();
        let mut at = 0;
        let lines = listing
            .entries
            .iter()
            .map(|e| match e {
                ListingEntry::Track(_) => {
                    at += 1;
                    v::ReleaseLine::Track(at - 1)
                }
                ListingEntry::Hole { disc, no } => v::ReleaseLine::Hole { disc: *disc, no: *no },
            })
            .collect();
        let total_duration = tracks.iter().filter_map(|t| t.duration).sum();
        let quality = summarize_quality(&tracks);
        let partial = plan.split;
        // The card counts as the page does: the user's songs as the
        // setting says ([`ReleaseListing::plan`]), not the album's row.
        let mut card = self.release_card_of(r, &p, liked);
        card.mine = partial.then_some(plan.mine.len() as u32);
        card.mine_local = listing
            .tracks()
            .filter(|t| t.is_downloaded() && !t.is_temporary() && plan.mine.contains(&t.id))
            .count() as u32;
        v::ReleaseDetail {
            card,
            tracks,
            total_duration,
            quality,
            liked,
            lines,
            // From the files' tags, filled by the page's load.
            released: None,
            label: None,
            marks,
            partial,
            open_whole: partial && plan.opens_whole,
            // The page's load asks the library.
            added_whole: false,
            versions_on: plan.versions_on,
        }
    }

    pub fn artist_detail(
        &mut self,
        a: &nikgob_core::model::Artist,
        top: &[TrackRow],
        releases: &[ReleaseRow],
        liked: bool,
    ) -> v::ArtistDetail {
        self.artist_detail_in(a, top, releases, liked, nikgob_core::i18n::locale())
    }

    /// Locale-explicit [`Self::artist_detail`].
    pub fn artist_detail_in(
        &mut self,
        a: &nikgob_core::model::Artist,
        top: &[TrackRow],
        releases: &[ReleaseRow],
        liked: bool,
        loc: nikgob_core::i18n::Locale,
    ) -> v::ArtistDetail {
        use nikgob_core::model::ReleaseType as RT;
        let mut albums = Vec::new();
        let mut singles = Vec::new();
        for r in releases {
            let card = self.release(r);
            match r.release.release_type {
                RT::Single | RT::Ep => singles.push(card),
                _ => albums.push(card),
            }
        }
        let (latin, character) = self.latin_name(a.id, &a.name);
        let top_tracks: Vec<_> = top.iter().map(|t| self.track_in(t, loc)).collect();
        v::ArtistDetail {
            card: v::ArtistCard {
                id: a.id,
                name: a.name.clone(),
                image: self.artist_image(a.id, &a.images),
                liked,
                track_count: 0,
                latin,
                character,
            },
            popular_tracks: top_tracks.iter().cloned().map(v::SearchTrack::Library).collect(),
            top_tracks,
            albums,
            singles_eps: singles,
            liked,
            discography: v::DiscographyView::default(),
        }
    }

    pub fn playlist_detail(&mut self, p: &PlaylistSummary, rows: &[TrackRow]) -> v::PlaylistDetail {
        self.playlist_detail_in(p, rows, nikgob_core::i18n::locale())
    }

    /// Locale-explicit [`Self::playlist_detail`].
    pub fn playlist_detail_in(
        &mut self,
        p: &PlaylistSummary,
        rows: &[TrackRow],
        loc: nikgob_core::i18n::Locale,
    ) -> v::PlaylistDetail {
        let tracks: Vec<v::TrackRow> = rows.iter().map(|t| self.track_in(t, loc)).collect();
        let total_duration = tracks.iter().filter_map(|t| t.duration).sum();
        let mut card = self.playlist(p);
        if card.cover.is_none() {
            card.cover = tracks.iter().find_map(|t| t.cover.clone());
        }
        v::PlaylistDetail {
            card,
            tracks,
            total_duration,
            sync: None,
        }
    }

    #[cfg(test)]
    pub fn info(&mut self, row: Option<&TrackRow>, src: Option<&Source>) -> v::TrackInfo {
        self.info_in(row, src, nikgob_core::i18n::locale())
    }

    pub fn info_in(&mut self, row: Option<&TrackRow>, src: Option<&Source>, loc: nikgob_core::i18n::Locale) -> v::TrackInfo {
        let Some(row) = row else {
            return v::TrackInfo::default();
        };
        let sf = nikgob_core::i18n::sound_facts_in(loc);
        let mut tags = vec![
            (sf.tag_title.to_owned(), row.title.clone()),
            (sf.tag_artist.to_owned(), row.artist.clone()),
        ];
        if let Some(a) = &row.album {
            tags.push((sf.tag_album.into(), a.clone()));
        }
        if row.track_no > 0 {
            tags.push((sf.tag_number.into(), format!("{}-{}", row.disc_no, row.track_no)));
        }
        // What the spectrum check found about a file (a stream has none).
        // A lossy file's own lowpass is its format's: only a check of
        // lossless sound counts (its own, or the original's it was made from).
        let check = src
            .filter(|s| s.kind == SourceKind::LocalFile)
            .and_then(|s| {
                self.lib
                    .quality_check(s.id)
                    .ok()
                    .flatten()
                    .filter(|c| nikgob_core::quality::check_counts(&s.codec, c.made_from.as_ref()))
            });
        let quality = src.map(|s| {
            // «FLAC из MP3 ~320», «MP3 320 из поддельного FLAC», «Opus 160».
            let mut q = nikgob_core::quality::label_in(&s.codec, s.bitrate, check.as_ref().map(|c| c.summary()).as_ref(), loc);
            if let (Some(sr), Some(bd)) = (s.sample_rate, s.bit_depth) {
                // 24/44.1, 24/48.
                let khz = if sr % 1000 == 0 {
                    (sr / 1000).to_string()
                } else {
                    format!("{:.1}", f64::from(sr) / 1000.0)
                };
                q.push_str(&format!(" · {bd}/{khz}"));
            }
            q
        });
        let sound = src.map(|s| {
            let path = (s.kind == SourceKind::LocalFile).then(|| self.path(&s.locator));
            // Read with its gain when it started (once per file, off the
            // loop: until then without its channels).
            let channels = path.as_deref().and_then(|p| self.facts.get(p)).and_then(|f| f.channels);
            let mut d = sound_details_in(s, path.as_deref(), channels, row.duration_ms, check.as_ref(), loc);
            // A check of another file than the one there now: no MP3 until
            // the file is checked again.
            if d.to_mp3 && !check.as_ref().zip(path.as_deref()).is_some_and(|(c, p)| crate::quality::check_fresh(p, c)) {
                d.to_mp3 = false;
            }
            d
        });
        v::TrackInfo {
            track: Some(row.id),
            quality,
            source: src.map(|s| {
                match s.kind {
                    SourceKind::LocalFile => sf.local_file,
                    SourceKind::Spotify => "Spotify",
                    SourceKind::Youtube => "YouTube Music",
                    // Never plays itself (the YouTube copy does).
                    SourceKind::Deezer => "Deezer",
                    SourceKind::Soundcloud => "SoundCloud",
                }
                .to_owned()
            }),
            path: src
                .filter(|s| s.kind == SourceKind::LocalFile)
                .map(|s| self.path(&s.locator)),
            tags,
            sound,
        }
    }

    #[cfg(test)]
    pub fn home(&mut self, h: &Home) -> v::HomeView {
        self.home_in(h, nikgob_core::i18n::locale())
    }

    pub fn home_in(&mut self, h: &Home, loc: nikgob_core::i18n::Locale) -> v::HomeView {
        v::HomeView {
            greeting_hour: h.hour,
            mix: h.mix.iter().map(|t| self.track_in(t, loc)).collect(),
            continue_listening: h
                .continue_listening
                .iter()
                .map(|c| match c {
                    crate::home::Continue::Release(r) => v::ContinueCard::Release(self.release(r)),
                    crate::home::Continue::Stream { remote, release, progress } => {
                        v::ContinueCard::Stream(self.stream_album(remote, release, *progress))
                    }
                })
                .collect(),
            artist_mixes: h.artists.iter().map(|a| self.artist(a)).collect(),
            long_unplayed: h.long_unplayed.iter().map(|r| self.release(r)).collect(),
            recently_added: h.recently_added.iter().map(|r| self.release(r)).collect(),
            history: h.v2.history,
            library_empty: h.library_empty,
            shortcuts: h
                .v2
                .shortcuts
                .iter()
                .map(|s| match s {
                    crate::home_v2::ShortcutRef::Release(r) => v::Shortcut::Release(self.release(r)),
                    crate::home_v2::ShortcutRef::Artist(a) => v::Shortcut::Artist(self.artist(a)),
                    crate::home_v2::ShortcutRef::Playlist(p) => {
                        let mut covers = Vec::new();
                        if let Some(id) = p.id {
                            for (r, _) in self.lib.playlist_cover_refs(id).unwrap_or_default() {
                                if covers.len() == 4 {
                                    break;
                                }
                                if let Some(c) = self.release_cover(r)
                                    && !covers.contains(&c)
                                {
                                    covers.push(c);
                                }
                            }
                        }
                        v::Shortcut::Playlist(self.playlist(p), covers)
                    }
                })
                .collect(),
            listen_again: h.v2.listen_again.iter().map(|t| self.track_in(t, loc)).collect(),
            listen_again_playlists: h.v2.listen_again_playlists.iter().map(|p| self.playlist(p)).collect(),
            from_library: h
                .v2
                .from_library
                .iter()
                .map(|(r, heard, total)| v::ShelfAlbum { card: self.release(r), heard: *heard, total: *total })
                .collect(),
            worlds: h
                .v2
                .worlds
                .iter()
                .map(|w| self.world(&w.world))
                .collect(),
            // The recommendations' parts come from `recs`.
            ..v::HomeView::default()
        }
    }
}

pub fn codec_label(c: &Codec) -> String {
    nikgob_core::quality::codec_name(c)
}

/// The container of a file, by its extension.
fn container_of(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    Some(
        match ext.as_str() {
            "flac" => "FLAC",
            "opus" | "ogg" | "oga" => "Ogg",
            "mp3" => "MP3",
            "m4a" | "mp4" | "aac" => "MP4",
            "wav" => "WAV",
            "aif" | "aiff" => "AIFF",
            "webm" | "mka" => "WebM",
            other => return Some(other.to_uppercase()),
        }
        .to_owned(),
    )
}

/// The «Качество» section of a track's info: the facts of `src` (a
/// file's `path` and `channels` when it is one) and its check,
/// localized explicitly for `loc`.
pub(crate) fn sound_details_in(
    src: &Source,
    path: Option<&Path>,
    channels: Option<u8>,
    duration_ms: Option<u32>,
    check: Option<&nikgob_core::quality::QualityCheck>,
    loc: nikgob_core::i18n::Locale,
) -> v::SoundDetails {
    use nikgob_core::i18n::{common_in, fmt_khz_in, fmt_mb_in, sound_facts_in};
    use nikgob_core::quality::{CheckSummary, cutoff_text_in, verdict_text_in};
    let sf = sound_facts_in(loc);
    let cm = common_in(loc);
    let mut facts = vec![(sf.codec.to_owned(), codec_label(&src.codec))];
    if let Some(c) = path.and_then(container_of) {
        facts.push((sf.container.into(), c));
    }
    if let Some(b) = src.bitrate {
        facts.push((sf.bitrate.into(), format!("{b} {}", cm.kbps)));
    }
    if let Some(sr) = src.sample_rate {
        facts.push((sf.sample_rate.into(), fmt_khz_in(loc, sr)));
    }
    if let Some(bd) = src.bit_depth {
        facts.push((sf.bit_depth.into(), format!("{bd} {}", sf.bit_unit)));
    }
    if let Some(ch) = channels {
        let c = match ch {
            1 => sf.mono.to_owned(),
            2 => sf.stereo.to_owned(),
            n => n.to_string(),
        };
        facts.push((sf.channels.into(), c));
    }
    if let Some(ms) = duration_ms {
        let s = ms / 1000;
        facts.push((sf.duration.into(), format!("{}:{:02}", s / 60, s % 60)));
    }
    if let Some(size) = src.size_bytes.filter(|_| path.is_some()) {
        facts.push((sf.size.into(), fmt_mb_in(loc, size)));
    }
    let from = match (&src.kind, &src.origin) {
        (SourceKind::LocalFile, nikgob_core::model::SourceOrigin::Torrent { .. }) => sf.src_torrent,
        (SourceKind::LocalFile, nikgob_core::model::SourceOrigin::Stream) => sf.src_stream_saved,
        (SourceKind::LocalFile, nikgob_core::model::SourceOrigin::Inbox) => sf.src_downloaded,
        (SourceKind::Spotify, _) => sf.src_spotify,
        (SourceKind::Youtube | SourceKind::Deezer, _) => sf.src_youtube,
        (SourceKind::Soundcloud, _) => sf.src_soundcloud,
    };
    facts.push((sf.source.into(), from.to_owned()));
    let local = src.kind == SourceKind::LocalFile;
    // A plain fake is a warning; a doubt is worded as one and is none.
    let warning = check.is_some_and(|c| {
        let s: CheckSummary = c.summary();
        nikgob_core::quality::plain_fake(&src.codec, &s)
    });
    v::SoundDetails {
        facts,
        verdict: check.map(|c| verdict_text_in(&src.codec, src.bitrate, c, loc)),
        warning,
        // A file made from another: the band is the original's.
        band: check.and_then(|c| {
            let t = cutoff_text_in(c, loc)?;
            Some(if c.made_from.is_some() {
                format!("{t} ({})", sf.original_suffix)
            } else {
                t
            })
        }),
        spectrum: check.filter(|c| !c.spectrum_db.is_empty() && c.sample_rate > 0).map(|c| v::SpectrumPlot {
            db: c.spectrum_db.clone(),
            nyquist_hz: c.sample_rate as f32 / 2.0,
            cutoff_hz: (c.verdict != nikgob_core::quality::Verdict::Unknown && c.cutoff_hz > 0.0).then_some(c.cutoff_hz),
        }),
        // Only lossless files are checked.
        pending: local && src.codec.is_lossless() && check.is_none(),
        // A live file that surely holds an MP3; a doubt is offered only
        // the search for a better copy.
        to_mp3: local
            && src.trashed_at.is_none()
            && check.is_some_and(|c| nikgob_core::quality::mp3_inside(&src.codec, &c.summary())),
        // The track's file, whichever plays now (the one in the Trash
        // after its MP3 took its place, until the next track).
        better: local,
    }
}

fn summarize_quality(tracks: &[v::TrackRow]) -> Option<String> {
    let mut labels: Vec<&str> = tracks.iter().filter_map(|t| t.quality.as_deref()).collect();
    labels.sort_unstable();
    labels.dedup();
    match labels.as_slice() {
        [] => None,
        [one] => Some((*one).to_owned()),
        many => Some(many.join(" · ")),
    }
}

#[cfg(test)]
mod tests {
    use nikgob_core::model::Artist;

    use super::*;

    #[test]
    fn a_gain_is_guessed_from_the_files_beside_it_then_from_all() {
        let cache = FactsCache::default();
        assert_eq!(cache.guess_gain(Path::new("m/a/01.flac")), 0.0);
        let keep = |path: &str, gain_db: f32, read: bool| {
            let facts = FileFacts {
                gain_db,
                album_gain_db: None,
                channels: None,
                tags: read.then(|| Arc::new(nikgob_import::tags::TagSet::default())),
            };
            cache.0.lock().insert(PathBuf::from(path), (None, facts));
        };
        keep("m/a/02.flac", -8.0, true);
        keep("m/a/03.flac", -6.0, true);
        keep("m/a/04.flac", -7.0, true);
        keep("m/b/01.flac", 2.0, true);
        keep("m/b/02.flac", 4.0, true);
        // A file whose tags did not read says nothing.
        keep("m/a/05.flac", 0.0, false);
        assert_eq!(cache.guess_gain(Path::new("m/a/01.flac")), -7.0);
        assert_eq!(cache.guess_gain(Path::new("m/b/03.flac")), 3.0);
        // Nothing beside it: the middle of all of them.
        assert_eq!(cache.guess_gain(Path::new("m/c/01.flac")), -6.0);
    }

    #[test]
    fn artist_cards_carry_the_stored_photo_when_the_file_exists() {
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let with = lib.upsert_artist(&Artist::new("Кино")).unwrap();
        let gone = lib.upsert_artist(&Artist::new("Земфира")).unwrap();
        let none = lib.upsert_artist(&Artist::new("Nobody")).unwrap();
        std::fs::write(dir.path().join("kino.jpg"), [0xFF, 0xD8, 0xFF]).unwrap();
        // One absolute path would also do; this one is relative to the library root.
        lib.set_artist_photo(with.id, Some("kino.jpg")).unwrap();
        lib.set_artist_photo(gone.id, Some("missing.jpg")).unwrap();
        lib.set_artist_photo(none.id, None).unwrap();

        let mut res = Resolver::new(lib.clone(), dir.path().to_owned());
        let card = |res: &mut Resolver, a: &nikgob_core::model::Artist| {
            let row = ArtistRow { artist: a.clone(), release_count: 0, local_track_count: 0, liked: false };
            res.artist(&row)
        };
        assert_eq!(
            card(&mut res, &with).image.map(|c| c.path),
            Some(dir.path().join("kino.jpg"))
        );
        assert!(card(&mut res, &gone).image.is_none());
        assert!(card(&mut res, &none).image.is_none());

        // A photo that arrives later shows up after the cache is dropped.
        std::fs::write(dir.path().join("late.jpg"), [0xFF, 0xD8, 0xFF]).unwrap();
        lib.set_artist_photo(none.id, Some("late.jpg")).unwrap();
        assert!(card(&mut res, &none).image.is_none());
        res.invalidate_photos();
        assert!(card(&mut res, &none).image.is_some());
    }

    /// A playlist of stream songs shows their album's cover, not a gradient
    /// (an imported playlist of songs the library has no file of).
    #[test]
    fn a_playlist_of_streams_takes_their_cover() {
        use nikgob_core::model::{ArtistCredit, Release, Track};
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut ids = Vec::new();
        for (album, cover) in [("A", Some("https://i.ytimg.com/a.jpg")), ("A", Some("https://i.ytimg.com/a.jpg")), ("B", Some("https://i.ytimg.com/b.jpg")), ("C", None)] {
            let mut r = Release::new(album, ArtistCredit::single("X", None));
            r.cover_ref = cover.map(str::to_owned);
            let r = lib.upsert_release(&r).unwrap();
            let mut t = Track::new(album, ArtistCredit::single("X", None));
            t.release_id = Some(r.id);
            ids.push(lib.upsert_track(&t).unwrap().id);
        }
        let p = lib.create_playlist("Streams").unwrap();
        lib.playlist_add_many(p.id, &ids).unwrap();
        let summary = lib.list_playlists().unwrap().into_iter().find(|s| s.id == Some(p.id)).unwrap();
        let mut res = Resolver::new(lib.clone(), dir.path().to_owned());
        let cover = res.playlist(&summary).cover.unwrap();
        assert_eq!(cover.web_url(), Some("https://i.ytimg.com/a.jpg"), "the most common album's");

        let empty = lib.create_playlist("Bare").unwrap();
        lib.playlist_add_many(empty.id, &ids[3..]).unwrap();
        let summary = lib.list_playlists().unwrap().into_iter().find(|s| s.id == Some(empty.id)).unwrap();
        let cover = res.playlist(&summary).cover.unwrap();
        assert!(cover.web_url().is_none(), "no cover anywhere: the gradient");
    }

    #[test]
    fn a_stream_cover_url_passes_through_until_a_file_replaces_it() {
        use nikgob_core::model::{ArtistCredit, Release};
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut r = Release::new("Группа крови", ArtistCredit::single("Кино", None));
        r.cover_ref = Some("https://i.scdn.co/image/abc".into());
        let r = lib.upsert_release(&r).unwrap();
        let mut res = Resolver::new(lib.clone(), dir.path().to_owned());
        let cover = res.release_card(&r, 0, Some(4), false).cover.unwrap();
        assert_eq!(cover.uri(), "https://i.scdn.co/image/abc");
        assert_eq!(cover.web_url(), Some("https://i.scdn.co/image/abc"));
        assert!(cover.file().is_none() && cover.ambient.is_none());

        let mut local = r.clone();
        local.cover_ref = Some("Кино/cover.jpg".into());
        let local = lib.upsert_release(&local).unwrap();
        res.invalidate();
        assert!(
            res.release_card(&local, 1, Some(4), false).cover.is_none(),
            "missing local cover path must not be returned"
        );

        let file = dir.path().join("Кино/cover.jpg");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, [0xFF, 0xD8, 0xFF]).unwrap();
        res.invalidate();
        let cover = res.release_card(&local, 1, Some(4), false).cover.unwrap();
        assert!(cover.uri().starts_with("file://"));
        assert_eq!(cover.file(), Some(file.as_path()));
    }

    #[test]
    fn missing_local_release_cover_falls_back_to_youtube_until_synced() {
        use nikgob_core::model::{ArtistCredit, Codec, Release, Source, SourceKind, Track};
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut r = Release::new("Desktop Album", ArtistCredit::single("Artist", None));
        r.cover_ref = Some("Artist/Desktop Album/cover.jpg".into());
        let r = lib.upsert_release(&r).unwrap();
        let mut t = Track::new("Song", ArtistCredit::single("Artist", None));
        t.release_id = Some(r.id);
        let t = lib.upsert_track(&t).unwrap();
        let yt = Source::new(t.id, SourceKind::Youtube, "dQw4w9WgXcQ", Codec::Opus);
        lib.add_source(&yt).unwrap();
        let row = lib.get_track_row(t.id).unwrap().unwrap();

        let mut res = Resolver::new(lib.clone(), dir.path().to_owned());
        assert_eq!(res.release_cover(r.id).unwrap().web_url(), Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"));
        let cover = res.track(&row).cover.expect("YouTube fallback cover");
        assert_eq!(cover.web_url(), Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"));

        // Once mesh picture sync saves a local copy and invalidates, the local cover wins.
        let synced = dir.path().join("synced.jpg");
        std::fs::write(&synced, [0xFF, 0xD8, 0xFF]).unwrap();
        lib.put_picture("release", &r.id.to_string(), "Artist/Desktop Album/cover.jpg", Some(("h1", synced.as_path())))
            .unwrap();
        res.invalidate();
        let cover = res.track(&row).cover.expect("synced local cover");
        assert_eq!(cover.file(), Some(synced.as_path()));
    }

    #[test]
    fn missing_desktop_art_uses_inactive_youtube_then_album_art_until_sync() {
        use nikgob_core::model::{ArtistCredit, Track};
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let credit = ArtistCredit::single("9mice, Kai Angel", None);
        let reference = "9mice, Kai Angel/2024 - Heavy Metal 2/cover.jpg";
        let mut r = Release::new("Heavy Metal 2", credit.clone());
        r.cover_ref = Some(reference.into());
        let r = lib.upsert_release(&r).unwrap();
        let mut t = Track::new("2017", credit);
        t.release_id = Some(r.id);
        let t = lib.upsert_track(&t).unwrap();
        lib.add_source(&Source::new(t.id, SourceKind::Youtube, "video-2017", Codec::Opus)).unwrap();
        lib.add_source(&Source::new(t.id, SourceKind::LocalFile, "2017.opus", Codec::Opus)).unwrap();
        let row = lib.get_track_row(t.id).unwrap().unwrap();
        assert!(row.has_local && row.youtube_id.is_none());
        assert_eq!(lib.track_youtube_locator(t.id).unwrap().as_deref(), Some("video-2017"));
        let mut res = Resolver::new(lib.clone(), dir.path().to_owned());
        let yt = "https://i.ytimg.com/vi/video-2017/hqdefault.jpg";
        assert_eq!(res.release_cover(r.id).unwrap().web_url(), Some(yt));
        assert_eq!(res.track(&row).cover.unwrap().web_url(), Some(yt));
        let mut fork = res.fork();
        assert_eq!(fork.release_cover(r.id).unwrap().web_url(), Some(yt));

        let url = "https://cdn.example/heavy-metal-2.jpg";
        assert!(!lib.remember_release_web_cover(r.id, reference).unwrap());
        assert!(lib.remember_release_web_cover(r.id, url).unwrap());
        assert!(!lib.remember_release_web_cover(r.id, url).unwrap());
        assert_eq!(lib.get_release(r.id).unwrap().unwrap().cover_ref.as_deref(), Some(reference));
        res.invalidate();
        assert_eq!(res.release_cover(r.id).unwrap().web_url(), Some(url));
        assert_eq!(fork.track(&row).cover.unwrap().web_url(), Some(url));

        let synced = dir.path().join("synced.jpg");
        std::fs::write(&synced, [0xFF, 0xD8, 0xFF]).unwrap();
        lib.put_picture("release", &r.id.to_string(), reference, Some(("h2", synced.as_path()))).unwrap();
        res.invalidate();
        assert_eq!(res.track(&row).cover.unwrap().file(), Some(synced.as_path()));
        assert_eq!(fork.release_cover(r.id).unwrap().file(), Some(synced.as_path()));
    }

    #[test]
    fn youtube_clip_sources_never_become_release_or_track_fallback_covers() {
        use nikgob_core::model::{ArtistCredit, Track, score};
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let credit = ArtistCredit::single("Artist", None);
        let r = lib.upsert_release(&Release::new("Album", credit.clone())).unwrap();
        let mut t = Track::new("Song", credit.clone());
        t.release_id = Some(r.id);
        let t = lib.upsert_track(&t).unwrap();
        let mut clip = Source::new(t.id, SourceKind::Youtube, "clip-16x9", Codec::Opus);
        clip.quality_score = score::STREAM_YOUTUBE_CLIP;
        lib.add_source(&clip).unwrap();
        lib.add_source(&Source::new(t.id, SourceKind::LocalFile, "song.opus", Codec::Opus)).unwrap();

        assert!(lib.release_youtube_covers().unwrap().is_empty());
        assert_eq!(lib.track_youtube_locator(t.id).unwrap(), None);
        let mut res = Resolver::new(lib.clone(), dir.path().to_owned());
        assert_eq!(res.release_cover(r.id), None);
        let row = lib.get_track_row(t.id).unwrap().unwrap();
        assert_eq!(res.track(&row).cover, None);

        // A standalone loose track with a YouTube clip source also ignores the clip locator,
        // while a normal YouTube song source still provides fallback cover art.
        let loose = lib.upsert_track(&Track::new("Loose", credit)).unwrap();
        let mut loose_clip = Source::new(loose.id, SourceKind::Youtube, "loose-clip", Codec::Opus);
        loose_clip.quality_score = score::STREAM_YOUTUBE_CLIP;
        lib.add_source(&loose_clip).unwrap();
        lib.add_source(&Source::new(loose.id, SourceKind::LocalFile, "loose.opus", Codec::Opus)).unwrap();
        let loose_row = lib.get_track_row(loose.id).unwrap().unwrap();
        assert_eq!(res.track(&loose_row).cover, None);

        let mut song_src = Source::new(loose.id, SourceKind::Youtube, "loose-song", Codec::Opus);
        song_src.quality_score = score::STREAM_YOUTUBE;
        lib.add_source(&song_src).unwrap();
        assert_eq!(lib.track_youtube_locator(loose.id).unwrap().as_deref(), Some("loose-song"));
        assert_eq!(
            res.track(&loose_row).cover.and_then(|c| c.web_url().map(str::to_owned)).as_deref(),
            Some("https://i.ytimg.com/vi/loose-song/hqdefault.jpg")
        );
    }

    #[test]
    fn good_synced_picture_beats_stale_better_cover_while_poor_one_can_upgrade() {
        use nikgob_core::model::{ArtistCredit, Release};

        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut r = Release::new("Synced Album", ArtistCredit::single("Artist", None));
        r.cover_ref = Some("Artist/Synced Album/cover.jpg".into());
        let r = lib.upsert_release(&r).unwrap();

        // A genuinely poor synced copy (300x300) may be upgraded by a cached better cover.
        let poor_copy = dir.path().join("poor.png");
        image::RgbImage::from_pixel(300, 300, image::Rgb([80, 40, 20])).save(&poor_copy).unwrap();
        lib.put_picture("release", &r.id.to_string(), "Artist/Synced Album/cover.jpg", Some(("h-poor", poor_copy.as_path())))
            .unwrap();
        let (k, v) = crate::better_covers::settled(r.id, Some("Artist/Synced Album/cover.jpg"), "https://cdn.example/upgraded.jpg");
        lib.cache_put(&k, nikgob_library::now_ms(), &v).unwrap();

        let mut res = Resolver::new(lib.clone(), dir.path().to_owned());
        let cover = res.release_cover(r.id).expect("upgraded web cover");
        assert_eq!(cover.web_url(), Some("https://cdn.example/upgraded.jpg"));

        // After Desktop updates cover.jpg in place and mesh syncs a good 600x600 copy,
        // the good synced picture wins over the stale cached web URL.
        let good_copy = dir.path().join("good.png");
        image::RgbImage::from_pixel(600, 600, image::Rgb([20, 40, 80])).save(&good_copy).unwrap();
        lib.put_picture("release", &r.id.to_string(), "Artist/Synced Album/cover.jpg", Some(("h-good", good_copy.as_path())))
            .unwrap();
        res.invalidate();
        let cover = res.release_cover(r.id).expect("good synced local cover");
        assert_eq!(cover.file(), Some(good_copy.as_path()));
    }

    #[test]
    fn a_stream_artist_image_shows_when_there_is_no_photo() {
        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Кино")).unwrap();
        assert!(lib.set_stream_artist_image(a.id, "https://fake.invalid/kino.jpg").unwrap());
        assert!(!lib.set_stream_artist_image(a.id, "https://fake.invalid/kino.jpg").unwrap());
        assert!(!lib.set_stream_artist_image(a.id, "C:/kino.jpg").unwrap());
        let a = lib.get_artist(a.id).unwrap().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut res = Resolver::new(lib.clone(), dir.path().to_owned());
        let row = ArtistRow { artist: a, release_count: 0, local_track_count: 0, liked: false };
        let image = res.artist(&row).image.unwrap();
        assert_eq!(image.web_url(), Some("https://fake.invalid/kino.jpg"));
    }

    /// A role (an anime character) never shows an automatic photo or a
    /// service's image, only one the user chose.
    #[test]
    fn a_role_shows_no_automatic_photo() {
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let a = lib.upsert_artist(&Artist::new("リコ")).unwrap();
        let photo = dir.path().join("riko.jpg");
        std::fs::write(&photo, [0xFF, 0xD8, 0xFF]).unwrap();
        lib.set_artist_photo_from(a.id, Some(&photo.display().to_string()), "youtube").unwrap();
        lib.set_stream_artist_image(a.id, "https://fake.invalid/riko.jpg").unwrap();
        let row = || ArtistRow { artist: lib.get_artist(a.id).unwrap().unwrap(), release_count: 0, local_track_count: 0, liked: false };
        let mut res = Resolver::new(lib.clone(), dir.path().to_owned());
        assert!(res.artist(&row()).image.is_some(), "a person shows it");
        let role = nikgob_library::LatinFound { character: true, ..nikgob_library::LatinFound::default() };
        lib.set_artist_latin(a.id, &role).unwrap();
        res.invalidate_photos();
        let card = res.artist(&row());
        assert!(card.character && card.image.is_none());
        let mine = lib.set_custom_artist_photo(a.id, dir.path(), &[0xFF, 0xD8, 0xFF, 1]).unwrap();
        res.invalidate_photos();
        assert_eq!(res.artist(&row()).image.map(|c| c.path), Some(mine), "one the user chose");
    }

    /// The home's builder has a resolver of its own: a cover changed by an
    /// import and invalidated on the worker is read again there too.
    #[test]
    fn an_invalidation_drops_the_caches_of_a_fork_too() {
        use nikgob_core::model::{ArtistCredit, Release};
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut r = Release::new("A", ArtistCredit::single("X", None));
        r.cover_ref = Some("https://fake.invalid/a.jpg".into());
        let r = lib.upsert_release(&r).unwrap();
        let mut res = Resolver::new(lib.clone(), dir.path().to_owned());
        let mut fork = res.fork();
        let url = |res: &mut Resolver| res.release_cover(r.id).and_then(|c| c.web_url().map(str::to_owned));
        assert_eq!(url(&mut fork).as_deref(), Some("https://fake.invalid/a.jpg"));
        let mut changed = r.clone();
        changed.cover_ref = Some("https://fake.invalid/b.jpg".into());
        lib.upsert_release(&changed).unwrap();
        assert_eq!(url(&mut fork).as_deref(), Some("https://fake.invalid/a.jpg"), "cached");
        res.invalidate();
        assert_eq!(url(&mut fork).as_deref(), Some("https://fake.invalid/b.jpg"));
        assert_eq!(url(&mut res).as_deref(), Some("https://fake.invalid/b.jpg"));
    }

    fn check(verdict: nikgob_core::quality::Verdict, cutoff: f32, made_from: Option<Codec>) -> nikgob_core::quality::QualityCheck {
        nikgob_core::quality::QualityCheck {
            verdict,
            cutoff_hz: cutoff,
            steepness_db: 45.0,
            origin: nikgob_core::quality::SoundOrigin::estimate(verdict, cutoff),
            sample_rate: 44_100,
            spectrum_db: vec![-40.0; nikgob_core::quality::SPECTRUM_POINTS],
            made_from,
            file_size: 1,
            file_mtime: 1,
            checked_at: 1,
        }
    }

    #[test]
    fn the_quality_section_lists_the_facts_and_the_honest_verdict() {
        use nikgob_core::i18n::Locale;
        use nikgob_core::model::TrackId;
        use nikgob_core::quality::Verdict;
        let mut flac = Source::new(TrackId::new(), SourceKind::LocalFile, "a/07 - Молли.flac", Codec::Flac);
        flac.sample_rate = Some(44_100);
        flac.bit_depth = Some(16);
        flac.bitrate = Some(1058);
        flac.size_bytes = Some(26_733_824);
        let fake = check(Verdict::Transcoded, 16_000.0, None);
        let d = sound_details_in(&flac, Some(Path::new("a/07 - Молли.flac")), Some(2), Some(152_790), Some(&fake), Locale::Ru);
        let facts: Vec<(&str, &str)> = d.facts.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            facts,
            vec![
                ("Кодек", "FLAC"),
                ("Контейнер", "FLAC"),
                ("Битрейт", "1058 кбит/с"),
                ("Частота", "44,1 кГц"),
                ("Разрядность", "16 бит"),
                ("Каналы", "стерео"),
                ("Длительность", "2:32"),
                ("Размер", "25,5 МБ"),
                ("Откуда", "Скачан или добавлен файлом"),
            ]
        );
        assert!(d.warning);
        assert!(d.verdict.as_deref().unwrap().starts_with("Не настоящий lossless"));
        assert_eq!(d.band.as_deref(), Some("до 16,0 кГц"));
        let plot = d.spectrum.unwrap();
        assert_eq!((plot.nyquist_hz, plot.cutoff_hz), (22_050.0, Some(16_000.0)));
        assert!(!d.pending);
        assert!(d.to_mp3 && d.better, "a sure fake: its MP3 and a better copy");

        // English facts, verdict and band formatting.
        let d_en = sound_details_in(&flac, Some(Path::new("a/07 - Молли.flac")), Some(2), Some(152_790), Some(&fake), Locale::En);
        let facts_en: Vec<(&str, &str)> = d_en.facts.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            facts_en,
            vec![
                ("Codec", "FLAC"),
                ("Container", "FLAC"),
                ("Bitrate", "1058 kbps"),
                ("Sample rate", "44.1 kHz"),
                ("Bit depth", "16 bit"),
                ("Channels", "stereo"),
                ("Duration", "2:32"),
                ("Size", "25.5 MB"),
                ("Source", "Downloaded or added from a file"),
            ]
        );
        assert!(d_en.verdict.as_deref().unwrap().starts_with("Not true lossless"));
        assert_eq!(d_en.band.as_deref(), Some("up to 16.0 kHz"));

        // A real one: no warning, the full band; not checked yet: pending.
        let real = sound_details_in(&flac, Some(Path::new("x.flac")), None, None, Some(&check(Verdict::Genuine, 22_050.0, None)), Locale::Ru);
        assert!(!real.warning);
        assert_eq!(real.band.as_deref(), Some("до 22,0 кГц, без среза"));
        // A cut a real master may have too: a doubt in words, no warning.
        let doubt = sound_details_in(&flac, Some(Path::new("x.flac")), None, None, Some(&check(Verdict::Transcoded, 20_155.0, None)), Locale::Ru);
        assert!(!doubt.warning);
        assert!(doubt.verdict.as_deref().unwrap().starts_with("Возможно, сделан из MP3 ~320"));
        assert!(!doubt.to_mp3 && doubt.better, "a doubt: only the search");
        assert!(!real.to_mp3 && real.better);
        let unchecked = sound_details_in(&flac, Some(Path::new("x.flac")), None, None, None, Locale::Ru);
        assert!(unchecked.pending && unchecked.verdict.is_none() && unchecked.spectrum.is_none());

        // The MP3 a fake became: honest, and the band is the original's.
        let mut mp3 = Source::new(TrackId::new(), SourceKind::LocalFile, "a/07 - Молли.mp3", Codec::Mp3);
        mp3.bitrate = Some(320);
        let conv = sound_details_in(&mp3, Some(Path::new("a/07 - Молли.mp3")), None, None, Some(&check(Verdict::Transcoded, 16_000.0, Some(Codec::Flac))), Locale::Ru);
        assert!(conv.warning);
        assert!(conv.verdict.as_deref().unwrap().starts_with("Сделан из поддельного FLAC"));
        assert_eq!(conv.band.as_deref(), Some("до 16,0 кГц (у исходника)"));
        let conv_en = sound_details_in(&mp3, Some(Path::new("a/07 - Молли.mp3")), None, None, Some(&check(Verdict::Transcoded, 16_000.0, Some(Codec::Flac))), Locale::En);
        assert!(conv_en.verdict.as_deref().unwrap().starts_with("Encoded from fake FLAC"));
        assert_eq!(conv_en.band.as_deref(), Some("up to 16.0 kHz (from the source)"));
        assert!(!conv.to_mp3, "an MP3 already");
        // The original in the Trash (it may still be playing): nothing to do.
        let mut gone = flac.clone();
        gone.trashed_at = Some(1);
        let gone = sound_details_in(&gone, Some(Path::new("x.flac")), None, None, Some(&fake), Locale::Ru);
        assert!(!gone.to_mp3 && gone.better);
        // A lossy file is never checked: nothing pending, no verdict.
        let plain = sound_details_in(&mp3, Some(Path::new("RuLe.mp3")), None, None, None, Locale::Ru);
        assert!(!plain.pending && plain.verdict.is_none());

        // A stream: what it gives, nothing to check.
        let mut yt = Source::new(TrackId::new(), SourceKind::Youtube, "abc", Codec::Opus);
        yt.bitrate = Some(160);
        let s = sound_details_in(&yt, None, None, Some(200_000), None, Locale::Ru);
        assert!(!s.pending && s.verdict.is_none());
        assert!(!s.to_mp3 && !s.better, "nothing to do with a stream's file");
        assert!(s.facts.contains(&("Откуда".into(), "Поток YouTube Music".into())));
        assert!(!s.facts.iter().any(|(k, _)| k == "Размер" || k == "Контейнер"));
    }
}
