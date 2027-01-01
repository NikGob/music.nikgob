//! Lightweight karaoke («Караоке») runtime for devices without local ONNX
//! separation (Android / mobile / `nikgobd` without `align`).
//!
//! Plays synchronized dual-stem Opus files (`inst.opus` + `vocals.opus`) natively
//! via `nikgob-audio`, using two layers:
//! 1. **Offline-first local `RemoteStemCache`** under `<cache_dir>/stems/<track_id>/`
//!    with bounded LRU eviction (`prefs.karaoke_cache_mb`) and permanent
//!    `saved` («Сохранить караоке») pinning so saved tracks play instantly
//!    without a PC or internet connection.
//! 2. **Mesh Stem Offload**: on a local cache miss, dispatches a
//!    [`v::StemOffloadJob`] over the encrypted Mesh tunnel to the best online
//!    paired Owner peer advertising `stems == true` (preferring PC > Server),
//!    streams progress live, caches the resulting Opus stems locally, and
//!    hot-attaches them without interrupting playback.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::Sender;
use nikgob_core::i18n::{KaraokeStrings, karaoke_in};
use nikgob_core::model::{Source, TrackId};
use nikgob_view as v;
use serde::{Deserialize, Serialize};

use crate::import::Internal;
use crate::queue::Entry;
use crate::{PlayStems, StemLink, StemOffloadAction, Worker};

const INST_FILE: &str = "inst.opus";
const VOCALS_FILE: &str = "vocals.opus";
const META_FILE: &str = "meta.json";
const META_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StemMeta {
    version: u32,
    track_id: String,
    model_used: v::StemModelUsed,
    #[serde(default)]
    fallback: Option<v::StemFallbackReason>,
    #[serde(default)]
    peer_name: Option<String>,
    size_bytes: u64,
    #[serde(default)]
    saved: bool,
    last_used_ms: u64,
}

#[derive(Clone, Debug)]
struct CachedEntry {
    track_id: String,
    dir: PathBuf,
    inst_path: PathBuf,
    vocals_path: PathBuf,
    meta: StemMeta,
}

#[derive(Clone, Copy, Debug, Default)]
struct CacheStats {
    entries: u32,
    total_bytes: u64,
    saved_entries: u32,
    saved_bytes: u64,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn cache_budget_bytes(mb: u32) -> u64 {
    match v::clamp_karaoke_cache_mb(mb) {
        v::KARAOKE_CACHE_MB_OFF => 0,
        v::KARAOKE_CACHE_MB_UNLIMITED => u64::MAX,
        finite => u64::from(finite) * 1024 * 1024,
    }
}

const fn model_satisfies_pref(used: v::StemModelUsed, pref: v::StemModelPref) -> bool {
    match pref {
        v::StemModelPref::Auto => true,
        v::StemModelPref::RoFormerOnly => matches!(used, v::StemModelUsed::RoFormer),
        v::StemModelPref::KimOnly => matches!(used, v::StemModelUsed::KimVocal2),
    }
}

fn localize_offload_error(loc: nikgob_core::i18n::Locale, message: String) -> String {
    let k = karaoke_in(loc);
    match message.as_str() {
        "peer_timeout" => k.err_peer_timeout.to_owned(),
        "peer_stalled" => k.err_peer_stalled.to_owned(),
        m if m.contains("HTTP 504")
            || m.contains("HTTP 503")
            || m.contains("HTTP 502")
            || m.contains("timed out") =>
        {
            k.err_peer_timeout.to_owned()
        }
        _ => message,
    }
}

fn write_meta_atomic(dir: &Path, meta: &StemMeta) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = dir.join("meta.json.tmp");
    let dst = dir.join(META_FILE);
    let json = serde_json::to_vec_pretty(meta)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, json)?;
    #[cfg(windows)]
    if dst.exists() {
        let _ = fs::remove_file(&dst);
    }
    fs::rename(&tmp, &dst)?;
    Ok(())
}

/// Lightweight local Opus stem cache (`<cache_dir>/stems/<track_id>/`).
struct RemoteStemCache {
    root: PathBuf,
    entries: HashMap<String, CachedEntry>,
}

impl RemoteStemCache {
    fn new(root: PathBuf) -> Self {
        let mut c = Self {
            root,
            entries: HashMap::new(),
        };
        c.scan_with(true);
        c
    }

    fn entry_dir(&self, track_id: &str) -> PathBuf {
        self.root.join(track_id)
    }

    fn scan_with(&mut self, sweep_incomplete: bool) {
        self.entries.clear();
        let Ok(rd) = fs::read_dir(&self.root) else {
            return;
        };
        for item in rd.flatten() {
            let dir = item.path();
            if !dir.is_dir() {
                continue;
            }
            // Sweep leftover `.part` / `.tmp` staging files only on cold startup
            // (never while a live Mesh offload may be writing into the dir).
            if sweep_incomplete
                && let Ok(inner) = fs::read_dir(&dir)
            {
                for f in inner.flatten() {
                    let p = f.path();
                    if p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e == "part" || e == "tmp")
                    {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
            let Some(track_id) = dir.file_name().and_then(|s| s.to_str()).map(str::to_owned) else {
                continue;
            };
            let inst_path = dir.join(INST_FILE);
            let vocals_path = dir.join(VOCALS_FILE);
            let meta_path = dir.join(META_FILE);
            if !inst_path.is_file() || !vocals_path.is_file() || !meta_path.is_file() {
                if sweep_incomplete {
                    let _ = fs::remove_dir_all(&dir);
                }
                continue;
            }
            let Ok(bytes) = fs::read(&meta_path) else {
                if sweep_incomplete {
                    let _ = fs::remove_dir_all(&dir);
                }
                continue;
            };
            let Ok(mut meta) = serde_json::from_slice::<StemMeta>(&bytes) else {
                if sweep_incomplete {
                    let _ = fs::remove_dir_all(&dir);
                }
                continue;
            };
            let inst_len = fs::metadata(&inst_path).map_or(0, |m| m.len());
            let voc_len = fs::metadata(&vocals_path).map_or(0, |m| m.len());
            if inst_len == 0 || voc_len == 0 {
                if sweep_incomplete {
                    let _ = fs::remove_dir_all(&dir);
                }
                continue;
            }
            meta.size_bytes = inst_len.saturating_add(voc_len);
            self.entries.insert(
                track_id.clone(),
                CachedEntry {
                    track_id,
                    dir,
                    inst_path,
                    vocals_path,
                    meta,
                },
            );
        }
    }

    fn stats(&self) -> CacheStats {
        let mut s = CacheStats::default();
        for e in self.entries.values() {
            s.entries = s.entries.saturating_add(1);
            s.total_bytes = s.total_bytes.saturating_add(e.meta.size_bytes);
            if e.meta.saved {
                s.saved_entries = s.saved_entries.saturating_add(1);
                s.saved_bytes = s.saved_bytes.saturating_add(e.meta.size_bytes);
            }
        }
        s
    }

    fn get(&mut self, track_id: &str, pref: v::StemModelPref) -> Option<CachedEntry> {
        let files_ok = self
            .entries
            .get(track_id)
            .is_some_and(|e| e.inst_path.is_file() && e.vocals_path.is_file());
        if !files_ok {
            self.entries.remove(track_id);
            return None;
        }
        if !self
            .entries
            .get(track_id)
            .is_some_and(|e| model_satisfies_pref(e.meta.model_used, pref))
        {
            return None;
        }
        let now = now_unix_ms();
        let entry = self.entries.get_mut(track_id)?;
        if now.saturating_sub(entry.meta.last_used_ms) >= 60 * 60 * 1000 {
            entry.meta.last_used_ms = now;
            let _ = write_meta_atomic(&entry.dir, &entry.meta);
        }
        Some(entry.clone())
    }

    fn is_saved(&self, track_id: &str) -> bool {
        self.entries.get(track_id).is_some_and(|e| e.meta.saved)
    }

    fn register(
        &mut self,
        track_id: String,
        inst_path: PathBuf,
        vocals_path: PathBuf,
        model_used: v::StemModelUsed,
        fallback: Option<v::StemFallbackReason>,
        peer_name: Option<String>,
        size_bytes: u64,
        saved: bool,
    ) -> CachedEntry {
        let dir = inst_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.entry_dir(&track_id));
        let prev_saved = self.entries.get(&track_id).is_some_and(|e| e.meta.saved);
        let actual_size = fs::metadata(&inst_path)
            .map_or(0, |m| m.len())
            .saturating_add(fs::metadata(&vocals_path).map_or(0, |m| m.len()))
            .max(size_bytes);
        let meta = StemMeta {
            version: META_VERSION,
            track_id: track_id.clone(),
            model_used,
            fallback,
            peer_name,
            size_bytes: actual_size,
            saved: saved || prev_saved,
            last_used_ms: now_unix_ms(),
        };
        let _ = write_meta_atomic(&dir, &meta);
        let entry = CachedEntry {
            track_id: track_id.clone(),
            dir,
            inst_path,
            vocals_path,
            meta,
        };
        self.entries.insert(track_id, entry.clone());
        entry
    }

    fn set_saved(&mut self, track_id: &str, saved: bool) -> bool {
        let Some(entry) = self.entries.get_mut(track_id) else {
            return false;
        };
        entry.meta.saved = saved;
        entry.meta.last_used_ms = now_unix_ms();
        let _ = write_meta_atomic(&entry.dir, &entry.meta);
        true
    }

    /// Evicts oldest non-saved, non-protected entries until total non-saved bytes
    /// fit within `budget_bytes`.
    fn enforce_budget(&mut self, budget_bytes: u64, keep_track_ids: &[&str]) {
        let mut evictable: Vec<(String, u64, u64)> = self
            .entries
            .values()
            .filter(|e| !e.meta.saved && !keep_track_ids.contains(&e.track_id.as_str()))
            .map(|e| (e.track_id.clone(), e.meta.last_used_ms, e.meta.size_bytes))
            .collect();
        let mut total: u64 = self
            .entries
            .values()
            .filter(|e| !e.meta.saved)
            .map(|e| e.meta.size_bytes)
            .sum();
        if total <= budget_bytes {
            return;
        }
        evictable.sort_by_key(|(_, ts, _)| *ts);
        for (id, _, sz) in evictable {
            if total <= budget_bytes {
                break;
            }
            if let Some(removed) = self.entries.remove(&id) {
                let _ = fs::remove_dir_all(&removed.dir);
                total = total.saturating_sub(sz);
            }
        }
    }

    /// Clears only unsaved entries not protected by `keep_track_ids`,
    /// preserving `meta.saved == true` offline karaoke tracks and active playback.
    /// Removes entries from memory only after disk deletion succeeds so failed
    /// deletions stay accounted for and report `partial = true`.
    fn clear_unsaved(&mut self, keep_track_ids: &[&str]) -> (u64, bool) {
        let mut skipped_protected = false;
        let to_remove: Vec<(String, PathBuf, u64)> = self
            .entries
            .values()
            .filter_map(|e| {
                if e.meta.saved {
                    return None;
                }
                if keep_track_ids.contains(&e.track_id.as_str()) {
                    skipped_protected = true;
                    return None;
                }
                Some((e.track_id.clone(), e.dir.clone(), e.meta.size_bytes))
            })
            .collect();
        let mut freed = 0u64;
        let mut partial = skipped_protected;
        for (id, dir, bytes) in to_remove {
            match fs::remove_dir_all(&dir) {
                Ok(()) => {
                    self.entries.remove(&id);
                    freed = freed.saturating_add(bytes);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    self.entries.remove(&id);
                }
                Err(e) => {
                    log::warn!("stems_remote: failed to remove cache entry {id}: {e}");
                    partial = true;
                }
            }
        }
        (freed, partial)
    }

    /// Removes one entry (e.g. corrupt stem files that failed to open) from
    /// disk and the in-memory index.
    fn remove_entry(&mut self, track_id: &str) {
        let dir = self
            .entries
            .remove(track_id)
            .map_or_else(|| self.entry_dir(track_id), |e| e.dir);
        let _ = fs::remove_dir_all(dir);
    }

    /// Clears all entries not protected by `keep_track_ids` (matching desktop
    /// `KaraokeClearCache` semantics: active playing track stays pinned).
    fn clear(&mut self, keep_track_ids: &[&str]) -> u64 {
        let to_remove: Vec<String> = self
            .entries
            .keys()
            .filter(|id| !keep_track_ids.contains(&id.as_str()))
            .cloned()
            .collect();
        let mut freed = 0u64;
        for id in to_remove {
            if let Some(removed) = self.entries.remove(&id) {
                freed = freed.saturating_add(removed.meta.size_bytes);
                let _ = fs::remove_dir_all(&removed.dir);
            }
        }
        freed
    }
}

pub(crate) enum Msg {}

/// Session-only karaoke state on devices using Mesh stem offload + local cache.
pub(crate) struct KaraokeState {
    cache: RemoteStemCache,
    link: Option<StemLink>,
    active: bool,
    vocal_level: f32,
    target_vocal: f32,
    solo_vocal: bool,
    scope: v::KaraokeScope,
    phase: v::KaraokePhase,
    next: v::KaraokeNext,
    saved: bool,
    source: Option<v::KaraokeSource>,
    active_bytes: u64,
    peer_name: Option<String>,
    active_entry: Option<u64>,
    active_track: Option<TrackId>,
    attached_entry: Option<u64>,
    attached_track: Option<TrackId>,
    fg_save_pending: bool,
    prefetch_in_flight: Option<(u64, TrackId)>,
    prepare_in_flight: Option<(u64, TrackId)>,
    stats: CacheStats,
    fg_gen: Arc<AtomicU64>,
    bg_gen: Arc<AtomicU64>,
}

impl KaraokeState {
    pub(crate) fn new(stems_dir: PathBuf, _models_dir: PathBuf, _tx: Sender<Internal>) -> Self {
        let cache = RemoteStemCache::new(stems_dir);
        let stats = cache.stats();
        Self {
            cache,
            link: None,
            active: false,
            vocal_level: 1.0,
            target_vocal: 0.0,
            solo_vocal: false,
            scope: v::KaraokeScope::Session,
            phase: v::KaraokePhase::Idle,
            next: v::KaraokeNext::None,
            saved: false,
            source: None,
            active_bytes: 0,
            peer_name: None,
            active_entry: None,
            active_track: None,
            attached_entry: None,
            attached_track: None,
            fg_save_pending: false,
            prefetch_in_flight: None,
            prepare_in_flight: None,
            stats,
            fg_gen: Arc::new(AtomicU64::new(0)),
            bg_gen: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn set_stem_link(&mut self, link: StemLink) {
        self.link = Some(link);
    }

    pub(crate) fn view(&self) -> v::KaraokeView {
        v::KaraokeView {
            active: self.active,
            vocal_level: self.vocal_level,
            solo_vocal: self.solo_vocal,
            scope: self.scope,
            phase: self.phase.clone(),
            next: self.next,
            streaming_progress: None,
            saved: self.saved,
            loaded_model: None,
            cache_entries: self.stats.entries,
            cache_bytes: self.stats.total_bytes,
            saved_entries: self.stats.saved_entries,
            saved_bytes: self.stats.saved_bytes,
            available: true,
            local_runtime: false,
            source: self.source.clone(),
            active_bytes: self.active_bytes,
            peer_name: self.peer_name.clone(),
        }
    }

    pub(crate) fn set_live_pos(&self, _pos: Duration) {}

    pub(crate) fn vocal_level(&self) -> f32 {
        self.vocal_level
    }

    pub(crate) fn solo_vocal(&self) -> bool {
        self.solo_vocal
    }

    pub(crate) fn poll_deadline(&self) -> Option<Instant> {
        None
    }

    pub(crate) fn shutdown(&mut self) {
        self.bump_fg();
        self.bump_bg();
        self.cancel_offload(false);
        self.cancel_offload(true);
        self.link = None;
    }

    fn cancel_offload(&self, background: bool) {
        if let Some(link) = &self.link {
            let _ = link(StemOffloadAction::Cancel { background });
        }
    }

    fn bump_fg(&self) -> u64 {
        self.fg_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn bump_bg(&self) -> u64 {
        self.bg_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn fg_current(&self) -> u64 {
        self.fg_gen.load(Ordering::Acquire)
    }

    fn bg_current(&self) -> u64 {
        self.bg_gen.load(Ordering::Acquire)
    }

    fn refresh_stats(&mut self) {
        self.stats = self.cache.stats();
    }
}

/// Picks the best online paired Owner peer advertising `stems == true`
/// (preferring Desktop PC > Server > other kinds).
fn pick_stem_peer(nodes: &[v::MeshNodeView]) -> Option<(String, String)> {
    let rank = |k: v::MeshKind| match k {
        v::MeshKind::Pc => 0u8,
        v::MeshKind::Server => 1,
        v::MeshKind::Pi => 2,
        v::MeshKind::Phone => 3,
        v::MeshKind::Tv => 4,
    };
    nodes
        .iter()
        .filter(|n| n.online && n.scope == v::MeshScope::Owner && n.stems)
        .min_by_key(|n| (rank(n.kind), n.name.to_lowercase()))
        .map(|n| (n.id.clone(), n.name.clone()))
}

impl Worker {
    pub(crate) fn karaoke_startup(&mut self) {
        let budget = cache_budget_bytes(self.state.read().prefs.karaoke_cache_mb);
        self.karaoke.cache.enforce_budget(budget, &[]);
        self.karaoke.refresh_stats();
        self.karaoke_refresh_peer_name();
        self.publish_karaoke();
    }

    pub(crate) fn publish_karaoke(&mut self) {
        let view = self.karaoke.view();
        self.publish(|s| s.karaoke = view);
    }

    fn karaoke_refresh_peer_name(&mut self) -> bool {
        let next = {
            let st = self.state.read();
            pick_stem_peer(&st.mesh.nodes).map(|(_, name)| name)
        };
        if self.karaoke.peer_name != next {
            self.karaoke.peer_name = next;
            true
        } else {
            false
        }
    }

    /// Called whenever Mesh peer connectivity changes.
    pub(crate) fn karaoke_mesh_changed(&mut self) {
        let changed = self.karaoke_refresh_peer_name();
        // If the user tried to start karaoke while offline / PC unavailable
        // and a stem-capable PC just came online, start separating automatically.
        if self.karaoke.active
            && matches!(self.karaoke.phase, v::KaraokePhase::NeedsPeer)
            && self.karaoke.peer_name.is_some()
        {
            self.karaoke_activate_current();
            self.publish_karaoke();
            return;
        }
        if changed {
            self.publish_karaoke();
        }
    }

    fn karaoke_local_audio_path(&self, track: TrackId, src: Option<&Source>) -> Option<PathBuf> {
        let owned;
        let src = match src {
            Some(s) => s,
            None => {
                owned = self.lib.sources_of_track(track).ok()?;
                owned.first()?
            }
        };
        match src.kind.service() {
            None => {
                let p = self.res.path(&src.locator);
                p.is_file().then_some(p)
            }
            Some(svc) => self
                .service(svc)
                .and_then(|s| s.cached_file(&src.locator))
                .filter(|p| p.is_file()),
        }
    }

    pub(crate) fn karaoke_stems_for_request(&mut self, e: Entry, _src: &Source) -> Option<PlayStems> {
        if !self.karaoke.active {
            return None;
        }
        if self.karaoke.scope == v::KaraokeScope::SingleTrack
            && self.karaoke.active_entry.is_some_and(|prev| prev != e.id)
        {
            return None;
        }
        let pref = self.state.read().prefs.karaoke_model;
        let hit = self.karaoke.cache.get(&e.track.to_string(), pref)?;
        Some(PlayStems::new(hit.inst_path, hit.vocals_path))
    }

    pub(crate) fn karaoke_toggle(&mut self) {
        if self.karaoke.active {
            self.karaoke_off();
            return;
        }
        self.karaoke.active = true;
        self.karaoke.vocal_level = self.karaoke.target_vocal.clamp(0.0, 1.0);
        self.karaoke.solo_vocal = false;
        self.playback.set_vocal_solo(false);
        self.playback.set_vocal_level(self.karaoke.vocal_level);
        self.karaoke_activate_current();
        self.publish_karaoke();
    }

    pub(crate) fn karaoke_set_vocal(&mut self, level: f32) {
        if !level.is_finite() {
            return;
        }
        let level = level.clamp(0.0, 1.0);
        let exited_solo = self.karaoke.solo_vocal;
        self.karaoke.solo_vocal = false;
        self.karaoke.vocal_level = level;
        if self.karaoke.active {
            self.karaoke.target_vocal = level;
        }
        if exited_solo {
            self.playback.set_vocal_solo(false);
        }
        self.playback.set_vocal_level(level);
        self.publish_karaoke();
    }

    pub(crate) fn karaoke_set_solo(&mut self, solo: bool) {
        if !solo && !self.karaoke.active {
            if self.karaoke.solo_vocal {
                self.karaoke.solo_vocal = false;
                self.playback.set_vocal_solo(false);
                self.publish_karaoke();
            }
            return;
        }
        if solo && !self.karaoke.active {
            self.karaoke.active = true;
            self.karaoke.vocal_level = self.karaoke.target_vocal.clamp(0.0, 1.0);
            self.karaoke.solo_vocal = true;
            self.playback.set_vocal_level(self.karaoke.vocal_level);
            self.playback.set_vocal_solo(true);
            self.karaoke_activate_current();
            self.publish_karaoke();
            return;
        }
        if self.karaoke.solo_vocal == solo {
            return;
        }
        self.karaoke.solo_vocal = solo;
        self.playback.set_vocal_solo(solo);
        self.publish_karaoke();
    }

    pub(crate) fn karaoke_set_scope(&mut self, scope: v::KaraokeScope) {
        if self.karaoke.scope == scope {
            return;
        }
        self.karaoke.scope = scope;
        match scope {
            v::KaraokeScope::SingleTrack => {
                if self.karaoke.prefetch_in_flight.take().is_some()
                    && self.karaoke.prepare_in_flight.is_none()
                {
                    self.karaoke.bump_bg();
                    self.karaoke.cancel_offload(true);
                }
                self.karaoke.next = v::KaraokeNext::None;
                self.playback.clear_next_stems();
            }
            v::KaraokeScope::Session => {
                if self.karaoke.active && matches!(self.karaoke.phase, v::KaraokePhase::Ready { .. })
                {
                    self.karaoke_sync_next();
                }
            }
        }
        self.publish_karaoke();
    }

    pub(crate) fn karaoke_off(&mut self) {
        self.karaoke.bump_fg();
        self.karaoke.cancel_offload(false);
        if self.karaoke.prepare_in_flight.is_none() {
            self.karaoke.bump_bg();
            self.karaoke.cancel_offload(true);
        }
        self.karaoke.active = false;
        self.karaoke.vocal_level = 1.0;
        self.karaoke.solo_vocal = false;
        self.karaoke.phase = v::KaraokePhase::Idle;
        self.karaoke.next = v::KaraokeNext::None;
        self.karaoke.source = None;
        self.karaoke.active_bytes = 0;
        self.karaoke.active_entry = None;
        self.karaoke.active_track = None;
        self.karaoke.fg_save_pending = false;
        self.karaoke.prefetch_in_flight = None;
        self.playback.set_vocal_solo(false);
        self.playback.set_vocal_level(1.0);
        if let Some(attached) = self.karaoke.attached_entry.take() {
            self.playback.detach_stems(attached);
        } else if let Some(e) = self.playing {
            self.playback.detach_stems(e.id);
        }
        self.karaoke.attached_track = None;
        self.playback.clear_next_stems();
        self.karaoke_prune_if_cache_off();
        self.publish_karaoke();
    }

    /// `Command::KaraokeRetryCurrent`: retries Mesh offload or local stem
    /// attachment for the currently playing track without turning karaoke off.
    pub(crate) fn karaoke_retry_current(&mut self) {
        self.karaoke.bump_fg();
        if !self.karaoke.active {
            self.karaoke.active = true;
            self.karaoke.solo_vocal = false;
            self.karaoke.vocal_level = self.karaoke.target_vocal.clamp(0.0, 1.0);
            self.playback.set_vocal_solo(false);
            self.playback.set_vocal_level(self.karaoke.vocal_level);
        }
        self.karaoke_activate_current();
        self.publish_karaoke();
    }

    /// Track IDs whose cached stems are actively attached or preloaded for
    /// gapless playback and must not be deleted out from under `Playback`.
    fn karaoke_protected_keys(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(t) = self.karaoke.attached_track {
            out.push(t.to_string());
        }
        if self.karaoke.next == v::KaraokeNext::Ready
            && let Some(next) = self.queue.peek_auto_next()
        {
            let k = next.track.to_string();
            if !out.contains(&k) {
                out.push(k);
            }
        }
        out
    }

    pub(crate) fn karaoke_refresh_cache_stats(&mut self) {
        self.karaoke.cache.scan_with(false);
        self.karaoke.refresh_stats();
        self.karaoke.saved = self
            .playing
            .is_some_and(|e| self.karaoke.cache.is_saved(&e.track.to_string()));
        self.publish_karaoke();
    }

    /// Handles a non-fatal stem open/attach failure reported by the audio
    /// engine while original audio continues playing: evicts the broken stem
    /// entry and clears `Ready` UI state so sliders don't appear active.
    pub(crate) fn karaoke_on_stem_error(&mut self, entry_id: u64, message: String) {
        let mut changed = false;
        if self.playing.map(|e| e.id) == Some(entry_id) || self.karaoke.attached_entry == Some(entry_id) {
            if let Some(track) = self.karaoke.attached_track.or_else(|| self.playing.map(|e| e.track)) {
                self.karaoke.cache.remove_entry(&track.to_string());
                self.karaoke.refresh_stats();
            }
            self.karaoke.attached_entry = None;
            self.karaoke.attached_track = None;
            self.karaoke.saved = false;
            if self.karaoke.active {
                self.karaoke.phase = v::KaraokePhase::Error(message);
            }
            changed = true;
        } else if self.queue.peek_auto_next().map(|e| e.id) == Some(entry_id) {
            if let Some(next) = self.queue.peek_auto_next() {
                self.karaoke.cache.remove_entry(&next.track.to_string());
                self.karaoke.refresh_stats();
            }
            self.karaoke.next = v::KaraokeNext::None;
            changed = true;
        }
        if changed {
            self.publish_karaoke();
        }
    }

    pub(crate) fn karaoke_clear_cache(&mut self) {
        let keep_owned = self.karaoke_protected_keys();
        let keep: Vec<&str> = keep_owned.iter().map(String::as_str).collect();
        let freed = self.karaoke.cache.clear(&keep);
        self.karaoke.refresh_stats();
        self.karaoke.saved = self
            .playing
            .is_some_and(|e| self.karaoke.cache.is_saved(&e.track.to_string()));
        let kept_pinned = self.karaoke.stats.entries > 0;
        self.publish_karaoke();
        let msg = KaraokeStrings::cache_cleared_in(self.locale(), freed, kept_pinned);
        self.toast_ok(msg, None);
    }

    /// Safely clears ONLY unsaved, non-active karaoke stems on Android,
    /// preserving `saved == true` offline karaoke and active/preloaded playback.
    /// Returns `(freed_bytes, partial_failure)`.
    pub(crate) fn karaoke_clear_unsaved_cache(&mut self, emit_toast: bool) -> (u64, bool) {
        let keep_owned = self.karaoke_protected_keys();
        let keep: Vec<&str> = keep_owned.iter().map(String::as_str).collect();
        let (freed, partial) = self.karaoke.cache.clear_unsaved(&keep);
        self.karaoke.refresh_stats();
        self.karaoke.saved = self
            .playing
            .is_some_and(|e| self.karaoke.cache.is_saved(&e.track.to_string()));
        self.publish_karaoke();
        if emit_toast {
            let loc = self.locale();
            let st = nikgob_core::i18n::storage_in(loc);
            if freed > 0 {
                let sz = v::size_in(loc, freed);
                let msg = nikgob_core::i18n::fmt_freed_toast_in(loc, Some(&sz), partial);
                self.toast_ok(msg, None);
            } else if partial {
                self.toast_err(st.toast_failed, None);
            } else {
                self.toast_info(st.toast_nothing, None);
            }
        }
        (freed, partial)
    }

    pub(crate) fn karaoke_set_saved(&mut self, saved: bool) {
        let Some(e) = self.playing else {
            return;
        };
        let key = e.track.to_string();
        let loc = self.locale();
        if self.karaoke.cache.set_saved(&key, saved) {
            if !saved && self.karaoke.active_entry == Some(e.id) {
                self.karaoke.fg_save_pending = false;
            }
            self.karaoke.saved = saved;
            self.karaoke.refresh_stats();
            self.publish_karaoke();
            if saved {
                self.toast_ok(karaoke_in(loc).saved_karaoke, None);
            }
            return;
        }
        if !saved && self.karaoke.fg_save_pending && self.karaoke.active_entry == Some(e.id) {
            self.karaoke.fg_save_pending = false;
            self.karaoke.saved = false;
            self.publish_karaoke();
            return;
        }
        if saved
            && self.karaoke.active
            && self.karaoke.active_entry == Some(e.id)
            && matches!(self.karaoke.phase, v::KaraokePhase::Separating { .. })
        {
            self.karaoke.fg_save_pending = true;
            self.karaoke.saved = true;
            self.publish_karaoke();
            self.toast_info(karaoke_in(loc).saved_karaoke, None);
        }
    }

    pub(crate) fn karaoke_prepare_track(&mut self, track: TrackId) {
        let key = track.to_string();
        let loc = self.locale();
        let pref = self.state.read().prefs.karaoke_model;
        if self.karaoke.cache.get(&key, pref).is_some() && self.karaoke.cache.set_saved(&key, true) {
            self.karaoke.refresh_stats();
            if self.playing.is_some_and(|e| e.track == track) {
                self.karaoke.saved = true;
            }
            self.publish_karaoke();
            self.toast_ok(karaoke_in(loc).saved_karaoke, None);
            return;
        }
        // If foreground is already separating this exact track, mark it to be
        // saved on completion instead of launching a colliding `bg` job.
        if self.karaoke.active
            && self.playing.is_some_and(|e| e.track == track)
            && matches!(self.karaoke.phase, v::KaraokePhase::Separating { .. })
        {
            self.karaoke.fg_save_pending = true;
            self.karaoke.saved = true;
            self.publish_karaoke();
            self.toast_info(karaoke_in(loc).saved_karaoke, None);
            return;
        }
        let peer = {
            let st = self.state.read();
            pick_stem_peer(&st.mesh.nodes)
        };
        let Some((peer_id, peer_name)) = peer else {
            self.toast_err(karaoke_in(loc).status_needs_peer, None);
            return;
        };
        let Some(link) = self.karaoke.link.clone() else {
            self.toast_err(karaoke_in(loc).status_needs_peer, None);
            return;
        };
        let audio_path = self.karaoke_local_audio_path(track, None);
        // Explicit prepare preempts any session prefetch on the single `bg` lane;
        // clear prefetch UI state so `KaraokeNext::Preparing` never strands.
        let cleared_prefetch = self.karaoke.prefetch_in_flight.take().is_some();
        if cleared_prefetch && self.karaoke.next == v::KaraokeNext::Preparing {
            self.karaoke.next = v::KaraokeNext::None;
        }
        let gen_id = self.karaoke.bump_bg();
        let job = v::StemOffloadJob {
            gen_id,
            entry_id: None,
            track,
            peer_id,
            peer_name,
            pref,
            audio_path,
            dest_dir: self.karaoke.cache.entry_dir(&key),
            save_after: true,
            background: true,
        };
        if link(StemOffloadAction::Run(Box::new(job))) {
            self.karaoke.prepare_in_flight = Some((gen_id, track));
            if cleared_prefetch {
                self.publish_karaoke();
            }
            let title = self
                .lib
                .get_track_row(track)
                .ok()
                .flatten()
                .map_or_else(|| karaoke_in(loc).title.to_owned(), |t| t.title);
            self.toast_work(KaraokeStrings::preparing_track_in(loc, &title), None);
        } else if cleared_prefetch {
            self.publish_karaoke();
        }
    }

    pub(crate) fn karaoke_reattach_after_device_switch(&mut self, entry_id: u64) {
        if !self.karaoke.active || self.karaoke.attached_entry != Some(entry_id) {
            return;
        }
        if let Some(track) = self.karaoke.attached_track
            && let Some(hit) = self
                .karaoke
                .cache
                .get(&track.to_string(), v::StemModelPref::Auto)
        {
            self.playback
                .attach_stems(entry_id, hit.inst_path, hit.vocals_path);
        }
    }

    pub(crate) fn karaoke_unload_model(&mut self) {}

    pub(crate) fn karaoke_on_seek(&mut self, _pos: Duration) {}

    pub(crate) fn karaoke_budget_changed(&mut self, mb: u32) {
        let keep_owned = self.karaoke_protected_keys();
        let keep: Vec<&str> = keep_owned.iter().map(String::as_str).collect();
        self.karaoke
            .cache
            .enforce_budget(cache_budget_bytes(mb), &keep);
        self.karaoke.refresh_stats();
        self.publish_karaoke();
    }

    fn karaoke_prune_if_cache_off(&mut self) -> bool {
        if self.state.read().prefs.karaoke_cache_mb != v::KARAOKE_CACHE_MB_OFF {
            return false;
        }
        let prev = (self.karaoke.stats.entries, self.karaoke.stats.total_bytes);
        let keep_owned = self.karaoke_protected_keys();
        let keep: Vec<&str> = keep_owned.iter().map(String::as_str).collect();
        self.karaoke.cache.enforce_budget(0, &keep);
        self.karaoke.refresh_stats();
        (self.karaoke.stats.entries, self.karaoke.stats.total_bytes) != prev
    }

    pub(crate) fn karaoke_prefs_changed(&mut self, model_changed: bool, _gpu_changed: bool) {
        if !model_changed || !self.karaoke.active {
            return;
        }
        let pref = self.state.read().prefs.karaoke_model;
        let restart_needed = match self.karaoke.phase {
            v::KaraokePhase::Ready { model, .. } => !model_satisfies_pref(model, pref),
            v::KaraokePhase::Separating { .. } | v::KaraokePhase::Error(_) => true,
            _ => false,
        };
        if self.karaoke.prepare_in_flight.is_none() {
            if self.karaoke.prefetch_in_flight.take().is_some() {
                self.karaoke.bump_bg();
                self.karaoke.cancel_offload(true);
            }
            self.karaoke.next = v::KaraokeNext::None;
            self.playback.clear_next_stems();
        }
        if restart_needed {
            self.karaoke_activate_current();
        } else if self.karaoke.scope == v::KaraokeScope::Session {
            self.karaoke_sync_next();
        }
        self.publish_karaoke();
    }

    pub(crate) fn karaoke_on_track_changed(&mut self, e: Entry, had_stems: bool) {
        let same_track = self.karaoke.active_track == Some(e.track);
        if !same_track {
            self.karaoke.fg_save_pending = false;
        }
        let key = e.track.to_string();
        if !self.karaoke.active {
            self.karaoke.attached_entry = None;
            self.karaoke.attached_track = None;
            let pruned = self.karaoke_prune_if_cache_off();
            let saved = self.karaoke.cache.is_saved(&key);
            if self.karaoke.saved != saved || pruned {
                self.karaoke.saved = saved;
                self.publish_karaoke();
            }
            return;
        }
        if self.karaoke.scope == v::KaraokeScope::SingleTrack
            && self.karaoke.active_entry.is_some_and(|prev| prev != e.id)
        {
            self.karaoke.attached_entry = had_stems.then_some(e.id);
            self.karaoke_off();
            self.karaoke.saved = self.karaoke.cache.is_saved(&key);
            self.publish_karaoke();
            return;
        }

        self.karaoke.active_entry = Some(e.id);
        self.karaoke.active_track = Some(e.track);
        self.karaoke.bump_fg();

        if had_stems {
            self.karaoke.attached_entry = Some(e.id);
            self.karaoke.attached_track = Some(e.track);
            self.karaoke_prune_if_cache_off();
            self.playback.set_vocal_level(self.karaoke.vocal_level);
            self.playback.set_vocal_solo(self.karaoke.solo_vocal);
            if let Some(hit) = self.karaoke.cache.get(&key, v::StemModelPref::Auto) {
                self.karaoke.phase = v::KaraokePhase::Ready {
                    model: hit.meta.model_used,
                    fallback: hit.meta.fallback,
                };
                self.karaoke.saved = hit.meta.saved;
                self.karaoke.active_bytes = hit.meta.size_bytes;
                self.karaoke.source = Some(match hit.meta.peer_name {
                    Some(name) if self.karaoke.peer_name.as_deref() == Some(name.as_str()) => {
                        v::KaraokeSource::MeshPeer { name }
                    }
                    _ => v::KaraokeSource::OfflineCache,
                });
            } else {
                self.karaoke.phase = v::KaraokePhase::Ready {
                    model: v::StemModelUsed::RoFormer,
                    fallback: None,
                };
                self.karaoke.source = Some(v::KaraokeSource::OfflineCache);
            }
            if self.karaoke.scope == v::KaraokeScope::Session {
                self.karaoke_sync_next();
            }
            self.publish_karaoke();
            return;
        }

        self.karaoke.attached_entry = None;
        self.karaoke.attached_track = None;
        self.karaoke_prune_if_cache_off();
        self.karaoke_activate_current();
        self.publish_karaoke();
    }

    pub(crate) fn karaoke_on_stop(&mut self) {
        self.karaoke.bump_fg();
        self.karaoke.bump_bg();
        self.karaoke.cancel_offload(false);
        self.karaoke.cancel_offload(true);
        self.karaoke.fg_save_pending = false;
        self.karaoke.prefetch_in_flight = None;
        self.karaoke.prepare_in_flight = None;
        self.karaoke.attached_entry = None;
        self.karaoke.attached_track = None;
        self.karaoke.active_entry = None;
        self.karaoke.active_track = None;
        self.karaoke.source = None;
        self.karaoke.active_bytes = 0;
        self.karaoke.saved = false;
        self.karaoke_prune_if_cache_off();
        if !self.karaoke.active {
            self.publish_karaoke();
            return;
        }
        if self.karaoke.scope == v::KaraokeScope::SingleTrack {
            self.karaoke_off();
            return;
        }
        self.karaoke.phase = v::KaraokePhase::Idle;
        self.karaoke.next = v::KaraokeNext::None;
        self.publish_karaoke();
    }

    fn karaoke_activate_current(&mut self) {
        self.karaoke.bump_fg();
        let Some(e) = self.playing else {
            self.karaoke.active_entry = None;
            self.karaoke.active_track = None;
            self.karaoke.phase = v::KaraokePhase::Idle;
            self.karaoke.source = None;
            self.karaoke.active_bytes = 0;
            self.karaoke.saved = false;
            return;
        };
        self.karaoke.active_entry = Some(e.id);
        self.karaoke.active_track = Some(e.track);
        let key = e.track.to_string();
        let pref = self.state.read().prefs.karaoke_model;

        // 1. Offline-first instant cache hit on phone (respecting model pref).
        if let Some(hit) = self.karaoke.cache.get(&key, pref) {
            self.karaoke.cancel_offload(false);
            self.karaoke_attach_cached(e.id, e.track, hit, true);
            return;
        }

        // If a background prefetch or prepare is already running for this exact
        // track, take ownership on `fg` so `fg` and `bg` never collide on disk.
        let mut had_conflicting_bg = false;
        if self.karaoke.prefetch_in_flight.is_some_and(|(_, t)| t == e.track) {
            self.karaoke.prefetch_in_flight = None;
            if self.karaoke.next == v::KaraokeNext::Preparing {
                self.karaoke.next = v::KaraokeNext::None;
            }
            self.karaoke.bump_bg();
            had_conflicting_bg = true;
        }
        if self.karaoke.prepare_in_flight.is_some_and(|(_, t)| t == e.track) {
            self.karaoke.prepare_in_flight = None;
            self.karaoke.fg_save_pending = true;
            self.karaoke.bump_bg();
            had_conflicting_bg = true;
        }

        // 2. Cache miss: offload separation to an online paired Mesh peer.
        self.karaoke_refresh_peer_name();
        let peer = {
            let st = self.state.read();
            pick_stem_peer(&st.mesh.nodes)
        };
        let Some((peer_id, peer_name)) = peer else {
            self.karaoke.cancel_offload(false);
            if had_conflicting_bg {
                self.karaoke.cancel_offload(true);
            }
            self.karaoke.fg_save_pending = false;
            self.karaoke.phase = v::KaraokePhase::NeedsPeer;
            self.karaoke.source = None;
            self.karaoke.active_bytes = 0;
            self.karaoke.saved = self.karaoke.cache.is_saved(&key);
            self.karaoke.next = v::KaraokeNext::None;
            return;
        };
        let Some(link) = self.karaoke.link.clone() else {
            if had_conflicting_bg {
                self.karaoke.cancel_offload(true);
            }
            self.karaoke.fg_save_pending = false;
            self.karaoke.phase = v::KaraokePhase::NeedsPeer;
            self.karaoke.source = None;
            self.karaoke.active_bytes = 0;
            self.karaoke.saved = self.karaoke.cache.is_saved(&key);
            return;
        };

        let gen_id = self.karaoke.bump_fg();
        let model = match pref {
            v::StemModelPref::KimOnly => v::StemModelUsed::KimVocal2,
            _ => v::StemModelUsed::RoFormer,
        };
        let src = self.pick_source(e, &[]);
        let audio_path = self.karaoke_local_audio_path(e.track, src.as_ref());
        self.karaoke.phase = v::KaraokePhase::Separating {
            progress: 0.0,
            model,
        };
        self.karaoke.source = Some(v::KaraokeSource::MeshPeer {
            name: peer_name.clone(),
        });
        self.karaoke.active_bytes = 0;
        self.karaoke.saved = self.karaoke.fg_save_pending || self.karaoke.cache.is_saved(&key);

        let job = v::StemOffloadJob {
            gen_id,
            entry_id: Some(e.id),
            track: e.track,
            peer_id,
            peer_name,
            pref,
            audio_path,
            dest_dir: self.karaoke.cache.entry_dir(&key),
            save_after: self.karaoke.fg_save_pending,
            background: false,
        };
        if !link(StemOffloadAction::Run(Box::new(job))) {
            if had_conflicting_bg {
                self.karaoke.cancel_offload(true);
            }
            self.karaoke.fg_save_pending = false;
            self.karaoke.saved = self.karaoke.cache.is_saved(&key);
            self.karaoke.phase = v::KaraokePhase::NeedsPeer;
            self.karaoke.source = None;
        }
    }

    fn karaoke_attach_cached(
        &mut self,
        entry_id: u64,
        track: TrackId,
        hit: CachedEntry,
        from_local_cache: bool,
    ) {
        self.playback.set_vocal_level(self.karaoke.vocal_level);
        self.playback.set_vocal_solo(self.karaoke.solo_vocal);
        self.playback
            .attach_stems(entry_id, hit.inst_path, hit.vocals_path);
        self.karaoke.attached_entry = Some(entry_id);
        self.karaoke.attached_track = Some(track);
        self.karaoke.saved = hit.meta.saved;
        self.karaoke.active_bytes = hit.meta.size_bytes;
        self.karaoke.phase = v::KaraokePhase::Ready {
            model: hit.meta.model_used,
            fallback: hit.meta.fallback,
        };
        self.karaoke.source = Some(if from_local_cache {
            v::KaraokeSource::OfflineCache
        } else if let Some(name) = hit.meta.peer_name {
            v::KaraokeSource::MeshPeer { name }
        } else {
            v::KaraokeSource::OfflineCache
        });
        if self.karaoke.scope == v::KaraokeScope::Session {
            self.karaoke_sync_next();
        }
    }

    pub(crate) fn karaoke_poll_buffer(&mut self) {}

    pub(crate) fn karaoke_sync_next(&mut self) {
        if !self.karaoke.active
            || self.karaoke.scope != v::KaraokeScope::Session
            || !matches!(self.karaoke.phase, v::KaraokePhase::Ready { .. })
        {
            if self.karaoke.next != v::KaraokeNext::None {
                self.karaoke.next = v::KaraokeNext::None;
                self.publish_karaoke();
            }
            return;
        }
        let playing_id = self.playing.map(|e| e.id);
        let Some(next_entry) = self
            .queue
            .peek_auto_next()
            .filter(|n| Some(n.id) != playing_id)
        else {
            if self.karaoke.prefetch_in_flight.take().is_some()
                && self.karaoke.prepare_in_flight.is_none()
            {
                self.karaoke.bump_bg();
                self.karaoke.cancel_offload(true);
            }
            if self.karaoke.next != v::KaraokeNext::None {
                self.karaoke.next = v::KaraokeNext::None;
                self.publish_karaoke();
            }
            return;
        };
        let key = next_entry.track.to_string();
        let pref = self.state.read().prefs.karaoke_model;
        if let Some(hit) = self.karaoke.cache.get(&key, pref) {
            self.playback.set_next_stems(
                next_entry.id,
                Some(PlayStems::new(hit.inst_path, hit.vocals_path)),
            );
            self.karaoke.prefetch_in_flight = None;
            if self.karaoke.next != v::KaraokeNext::Ready {
                self.karaoke.next = v::KaraokeNext::Ready;
                self.publish_karaoke();
            }
            return;
        }
        // Do not clobber an explicit user "Prepare/Save track" offload on `bg`;
        // `stem_offload_report` will re-call `karaoke_sync_next` once it ends.
        if self.karaoke.prepare_in_flight.is_some() {
            return;
        }
        if self.karaoke.prefetch_in_flight == Some((next_entry.id, next_entry.track)) {
            return;
        }
        if self.effective_low_bandwidth() {
            return;
        }
        let peer = {
            let st = self.state.read();
            pick_stem_peer(&st.mesh.nodes)
        };
        let Some((peer_id, peer_name)) = peer else {
            return;
        };
        let Some(link) = self.karaoke.link.clone() else {
            return;
        };
        let gen_id = self.karaoke.bump_bg();
        let src = self.pick_source(next_entry, &[]);
        let audio_path = self.karaoke_local_audio_path(next_entry.track, src.as_ref());
        self.karaoke.prefetch_in_flight = Some((next_entry.id, next_entry.track));
        self.karaoke.next = v::KaraokeNext::Preparing;
        let job = v::StemOffloadJob {
            gen_id,
            entry_id: Some(next_entry.id),
            track: next_entry.track,
            peer_id,
            peer_name,
            pref,
            audio_path,
            dest_dir: self.karaoke.cache.entry_dir(&key),
            save_after: false,
            background: true,
        };
        if !link(StemOffloadAction::Run(Box::new(job))) {
            self.karaoke.prefetch_in_flight = None;
            self.karaoke.next = v::KaraokeNext::None;
        }
        self.publish_karaoke();
    }

    pub(crate) fn karaoke_msg(&mut self, msg: Msg) {
        match msg {}
    }

    pub(crate) fn stem_offload_report(&mut self, report: v::StemOffloadReport) {
        match report {
            v::StemOffloadReport::Progress {
                gen_id,
                entry_id,
                peer_name,
                progress,
                model,
                ..
            } => {
                if !self.karaoke.active
                    || self.karaoke.fg_current() != gen_id
                    || self.playing.map(|e| e.id) != entry_id
                {
                    return;
                }
                self.karaoke.phase = v::KaraokePhase::Separating {
                    progress: progress.clamp(0.0, 1.0),
                    model,
                };
                self.karaoke.source = Some(v::KaraokeSource::MeshPeer { name: peer_name });
                self.publish_karaoke();
            }
            v::StemOffloadReport::Ready {
                gen_id,
                entry_id,
                track,
                peer_name,
                model,
                fallback,
                inst_path,
                vocals_path,
                size_bytes,
                save_after,
                background,
            } => {
                let key = track.to_string();
                let budget = cache_budget_bytes(self.state.read().prefs.karaoke_cache_mb);
                let fg_matches = !background
                    && self.karaoke.active
                    && self.karaoke.fg_current() == gen_id
                    && self.playing.map(|e| e.id) == entry_id;
                let want_save = if fg_matches {
                    self.karaoke.fg_save_pending
                } else {
                    save_after
                };

                // If the user cancelled/switched away while `karaoke_cache_mb == Off`,
                // drop the downloaded stems immediately instead of leaking them into cache.
                if !background && !fg_matches && !want_save && budget == 0 {
                    let _ = fs::remove_file(&inst_path);
                    let _ = fs::remove_file(&vocals_path);
                    self.publish_karaoke();
                    return;
                }

                let hit = self.karaoke.cache.register(
                    key.clone(),
                    inst_path,
                    vocals_path,
                    model,
                    fallback,
                    Some(peer_name),
                    size_bytes,
                    want_save,
                );
                let will_use_now = fg_matches
                    || (background
                        && self.karaoke.active
                        && entry_id.is_some()
                        && (self.playing.map(|e| e.id) == entry_id
                            || (self.karaoke.scope == v::KaraokeScope::Session
                                && self.queue.peek_auto_next().map(|e| e.id) == entry_id)));
                let mut keep_owned = self.karaoke_protected_keys();
                if (will_use_now || want_save) && !keep_owned.contains(&key) {
                    keep_owned.push(key.clone());
                }
                let keep: Vec<&str> = keep_owned.iter().map(String::as_str).collect();
                self.karaoke.cache.enforce_budget(budget, &keep);
                self.karaoke.refresh_stats();

                if background {
                    let was_prepare = self
                        .karaoke
                        .prepare_in_flight
                        .is_some_and(|(g, _)| g == gen_id);
                    if was_prepare {
                        self.karaoke.prepare_in_flight = None;
                    }
                    if self.karaoke.bg_current() == gen_id {
                        self.karaoke.prefetch_in_flight = None;
                    }
                    if save_after && entry_id.is_none() {
                        let title = self
                            .lib
                            .get_track_row(track)
                            .ok()
                            .flatten()
                            .map_or_else(|| karaoke_in(self.locale()).title.to_owned(), |t| t.title);
                        self.toast_ok(KaraokeStrings::saved_track_in(self.locale(), &title), None);
                        if let Some(cur) = self.playing
                            && cur.track == track
                        {
                            self.karaoke.saved = true;
                            if self.karaoke.active && self.karaoke.attached_track != Some(track) {
                                self.karaoke_attach_cached(cur.id, track, hit.clone(), false);
                            }
                        }
                    }
                    if self.karaoke.active
                        && let Some(eid) = entry_id
                        && self.playing.map(|e| e.id) == Some(eid)
                    {
                        self.karaoke_attach_cached(eid, track, hit, false);
                    } else if self.karaoke.active
                        && self.karaoke.scope == v::KaraokeScope::Session
                        && self.queue.peek_auto_next().map(|e| e.id) == entry_id
                        && let Some(eid) = entry_id
                    {
                        self.playback.set_next_stems(
                            eid,
                            Some(PlayStems::new(hit.inst_path, hit.vocals_path)),
                        );
                        self.karaoke.next = v::KaraokeNext::Ready;
                    } else if was_prepare
                        && self.karaoke.active
                        && self.karaoke.scope == v::KaraokeScope::Session
                    {
                        self.karaoke_sync_next();
                    }
                    self.publish_karaoke();
                    return;
                }

                if !fg_matches {
                    self.publish_karaoke();
                    return;
                }
                self.karaoke.fg_save_pending = false;
                if let Some(eid) = entry_id {
                    self.karaoke_attach_cached(eid, track, hit, false);
                }
                self.publish_karaoke();
            }
            v::StemOffloadReport::Unavailable {
                gen_id,
                entry_id,
                track,
                background,
            } => {
                if background {
                    let was_prepare = self
                        .karaoke
                        .prepare_in_flight
                        .is_some_and(|(g, _)| g == gen_id);
                    if was_prepare {
                        self.karaoke.prepare_in_flight = None;
                        self.toast_err(karaoke_in(self.locale()).status_unavailable, None);
                        if self.karaoke.active && self.karaoke.scope == v::KaraokeScope::Session {
                            self.karaoke_sync_next();
                        }
                        self.publish_karaoke();
                        return;
                    }
                    if self.karaoke.bg_current() == gen_id {
                        self.karaoke.prefetch_in_flight = None;
                        self.karaoke.next = v::KaraokeNext::None;
                        self.publish_karaoke();
                    }
                    return;
                }
                if !self.karaoke.active
                    || self.karaoke.fg_current() != gen_id
                    || self.playing.map(|e| e.id) != entry_id
                {
                    return;
                }
                self.karaoke.fg_save_pending = false;
                self.karaoke.saved = self.karaoke.cache.is_saved(&track.to_string());
                self.karaoke.phase = v::KaraokePhase::Unavailable;
                self.publish_karaoke();
            }
            v::StemOffloadReport::Failed {
                gen_id,
                entry_id,
                track,
                message,
                background,
            } => {
                let localized = localize_offload_error(self.locale(), message);
                if background {
                    let was_prepare = self
                        .karaoke
                        .prepare_in_flight
                        .is_some_and(|(g, _)| g == gen_id);
                    if was_prepare {
                        self.karaoke.prepare_in_flight = None;
                        self.toast_err(localized, None);
                        if self.karaoke.active && self.karaoke.scope == v::KaraokeScope::Session {
                            self.karaoke_sync_next();
                        }
                        self.publish_karaoke();
                        return;
                    }
                    if self.karaoke.bg_current() == gen_id {
                        self.karaoke.prefetch_in_flight = None;
                        self.karaoke.next = v::KaraokeNext::None;
                        self.publish_karaoke();
                    }
                    return;
                }
                if !self.karaoke.active
                    || self.karaoke.fg_current() != gen_id
                    || self.playing.map(|e| e.id) != entry_id
                {
                    return;
                }
                self.karaoke.fg_save_pending = false;
                self.karaoke.saved = self.karaoke.cache.is_saved(&track.to_string());
                self.karaoke.phase = v::KaraokePhase::Error(localized);
                self.publish_karaoke();
            }
        }
    }

    pub(crate) fn api_karaoke_cancel(&mut self, _track: TrackId) {}

    pub(crate) fn api_karaoke_prepare(
        &mut self,
        _track: TrackId,
        _pref: v::StemModelPref,
        audio_override: Option<PathBuf>,
        reply: v::ApiReply,
    ) {
        if let Some(p) = audio_override {
            let _ = fs::remove_file(p);
        }
        reply.send(Ok(serde_json::json!({ "status": "unavailable" })));
    }

    pub(crate) fn api_karaoke_status(
        &mut self,
        _track: TrackId,
        _pref: v::StemModelPref,
        reply: v::ApiReply,
    ) {
        reply.send(Ok(serde_json::json!({ "status": "unavailable" })));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_dummy_stems(root: &Path, id: &str, bytes: usize) -> (PathBuf, PathBuf) {
        let dir = root.join(id);
        fs::create_dir_all(&dir).unwrap();
        let inst = dir.join(INST_FILE);
        let voc = dir.join(VOCALS_FILE);
        fs::write(&inst, vec![1u8; bytes / 2]).unwrap();
        fs::write(&voc, vec![2u8; bytes - bytes / 2]).unwrap();
        (inst, voc)
    }

    #[test]
    fn remote_stem_cache_respects_saved_pins_and_lru_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cache = RemoteStemCache::new(tmp.path().to_path_buf());

        let (i1, v1) = write_dummy_stems(tmp.path(), "t1", 1000);
        let (i2, v2) = write_dummy_stems(tmp.path(), "t2", 1000);
        let (i3, v3) = write_dummy_stems(tmp.path(), "t3", 1000);

        cache.register("t1".into(), i1, v1, v::StemModelUsed::RoFormer, None, Some("PC".into()), 1000, true);
        cache.register("t2".into(), i2, v2, v::StemModelUsed::RoFormer, None, Some("PC".into()), 1000, false);
        cache.register("t3".into(), i3, v3, v::StemModelUsed::KimVocal2, None, Some("PC".into()), 1000, false);

        // Give t2 an older timestamp so LRU evicts t2 first while keeping saved t1.
        cache.entries.get_mut("t2").unwrap().meta.last_used_ms = 10;
        cache.entries.get_mut("t3").unwrap().meta.last_used_ms = 20;

        // Saved t1 (1000 B) is excluded from the LRU quota: unsaved bytes are
        // 2000 B (t2 + t3), so a 2000 B budget must keep all three.
        cache.enforce_budget(2000, &[]);
        assert!(cache.get("t1", v::StemModelPref::Auto).is_some(), "saved entry must stay");
        assert!(cache.get("t2", v::StemModelPref::Auto).is_some(), "saved bytes must not count against LRU budget");
        assert!(cache.get("t3", v::StemModelPref::Auto).is_some(), "unsaved entries fit within 2000 B budget");

        // Tightening budget to 1500 B evicts oldest unsaved (t2) while keeping saved t1 and newer t3.
        cache.enforce_budget(1500, &[]);
        assert!(cache.get("t1", v::StemModelPref::Auto).is_some(), "saved entry must never be evicted");
        assert!(cache.get("t2", v::StemModelPref::Auto).is_none(), "oldest unsaved entry must be evicted");
        assert!(cache.get("t3", v::StemModelPref::Auto).is_some(), "newer unsaved entry fits budget");

        let stats = cache.stats();
        assert_eq!(stats.entries, 2);
        assert_eq!(stats.saved_entries, 1);

        // Reloading from disk preserves saved flag and metadata.
        let reloaded = RemoteStemCache::new(tmp.path().to_path_buf());
        assert!(reloaded.is_saved("t1"));
        assert!(!reloaded.is_saved("t3"));
        assert_eq!(reloaded.stats().entries, 2);
    }

    #[test]
    fn remote_stem_cache_scan_sweeps_incomplete_dirs_and_get_checks_model_pref() {
        let tmp = tempfile::tempdir().unwrap();
        // Create an orphan dir with only `inst.opus` and no `meta.json`.
        let orphan = tmp.path().join("orphan");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join(INST_FILE), vec![7u8; 512]).unwrap();

        let mut cache = RemoteStemCache::new(tmp.path().to_path_buf());
        assert!(!orphan.exists(), "startup scan must remove incomplete dirs missing meta.json");

        let (i1, v1) = write_dummy_stems(tmp.path(), "kim_track", 1000);
        cache.register(
            "kim_track".into(),
            i1,
            v1,
            v::StemModelUsed::KimVocal2,
            None,
            Some("PC".into()),
            1000,
            false,
        );
        assert!(cache.get("kim_track", v::StemModelPref::Auto).is_some());
        assert!(cache.get("kim_track", v::StemModelPref::KimOnly).is_some());
        assert!(
            cache.get("kim_track", v::StemModelPref::RoFormerOnly).is_none(),
            "KimVocal2 entry must not satisfy RoFormerOnly"
        );
        // Entry remains intact on disk/RAM for Auto/KimOnly even after RoFormerOnly miss.
        assert!(cache.get("kim_track", v::StemModelPref::Auto).is_some());
    }

    #[test]
    fn pick_stem_peer_prefers_online_owner_pc_over_server_and_ignores_guests() {
        let nodes = vec![
            v::MeshNodeView {
                id: "guest-pc".into(),
                name: "Guest PC".into(),
                kind: v::MeshKind::Pc,
                scope: v::MeshScope::Guest,
                online: true,
                stems: true,
                ..Default::default()
            },
            v::MeshNodeView {
                id: "offline-pc".into(),
                name: "Offline PC".into(),
                kind: v::MeshKind::Pc,
                scope: v::MeshScope::Owner,
                online: false,
                stems: true,
                ..Default::default()
            },
            v::MeshNodeView {
                id: "srv".into(),
                name: "Home Server".into(),
                kind: v::MeshKind::Server,
                scope: v::MeshScope::Owner,
                online: true,
                stems: true,
                ..Default::default()
            },
            v::MeshNodeView {
                id: "pc".into(),
                name: "Desktop".into(),
                kind: v::MeshKind::Pc,
                scope: v::MeshScope::Owner,
                online: true,
                stems: true,
                ..Default::default()
            },
        ];
        assert_eq!(
            pick_stem_peer(&nodes),
            Some(("pc".to_owned(), "Desktop".to_owned()))
        );
    }

    #[test]
    fn remote_cache_budget_bytes_handles_off_and_unlimited() {
        assert_eq!(cache_budget_bytes(v::KARAOKE_CACHE_MB_OFF), 0);
        assert_eq!(cache_budget_bytes(1024), 1024 * 1024 * 1024);
        assert_eq!(cache_budget_bytes(v::KARAOKE_CACHE_MB_UNLIMITED), u64::MAX);
    }
}
