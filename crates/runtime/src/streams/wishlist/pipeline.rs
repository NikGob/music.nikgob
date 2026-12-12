use super::*;
use super::retry::{at_words, fetch_down_text_in, plan_retry, refusal_at, same_state, unix_now};

/// A single Soulseek peer rejecting a transfer (`Banned`, `Too many megabytes`,
/// `File not shared`) is a per-peer error, not a refusal by the whole Soulseek
/// network (unlike a server login refusal).
pub(super) fn is_soulseek_peer_denial(source: SourceKey, e: &SourceError) -> bool {
    source == SourceKey::Soulseek
        && matches!(e, SourceError::Blocked(msg) if !msg.to_ascii_lowercase().contains("login"))
}

/// Result of deciding which sources to query for a wishlist item right now.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SearchPlan {
    /// Query `ask` now; `paused` sit out and are carried as down / not asked.
    Search {
        ask: Vec<SourceKey>,
        paused: Vec<(SourceKey, SourceError)>,
    },
    /// Every candidate source is paused right now: defer until `wait` without
    /// spawning an empty search or burning `attempts` / `LATER_TRIES`.
    Defer {
        paused: Vec<(SourceKey, SourceError)>,
        wait: Duration,
    },
    /// No download sources are enabled.
    None,
}

/// Decides which sources to ask for a wishlist item at `now` (`now_ms`).
pub(super) fn plan_search(
    all: &[SourceKey],
    retry_only: Option<&[SourceKey]>,
    asked: Option<&HashMap<SourceKey, i64>>,
    pauses: &backoff::Pauses,
    now: Instant,
    now_ms: i64,
) -> SearchPlan {
    if all.is_empty() {
        return SearchPlan::None;
    }
    let ask_again_ms = ASK_AGAIN_AFTER.as_millis() as i64;
    // Searched again because sources turned it away: those are asked,
    // and the others once they had their [`ASK_AGAIN_AFTER`] (what had
    // nothing then may have it now).
    let candidates: Vec<SourceKey> = match retry_only {
        Some(only) => {
            let stale = |k: SourceKey| {
                asked
                    .and_then(|a| a.get(&k))
                    .is_some_and(|t| now_ms < *t || now_ms - *t >= ask_again_ms)
            };
            let some: Vec<SourceKey> = all.iter().copied().filter(|k| only.contains(k) || stale(*k)).collect();
            if some.is_empty() { all.to_vec() } else { some }
        }
        None => all.to_vec(),
    };
    // A web source sitting out (a bot check, a day's limit) is not asked:
    // it counts as having said no again, without a request.
    let mut paused: Vec<(SourceKey, SourceError)> = Vec::new();
    let mut ask: Vec<SourceKey> = Vec::new();
    for k in candidates {
        if let Some(e) = pauses.error(k, now) {
            paused.push((k, e));
        } else {
            ask.push(k);
        }
    }
    if ask.is_empty() {
        let soonest = paused.iter().filter_map(|(k, _)| pauses.until(*k, now)).min();
        let wait = soonest
            .map_or(LATER_FIRST, |u| u.saturating_duration_since(now))
            .max(Duration::from_secs(1));
        return SearchPlan::Defer { paused, wait };
    }
    SearchPlan::Search { ask, paused }
}

/// Whether an empty search result should settle directly to not-found instead
/// of looping in `wish_later`.
pub(super) fn should_settle_not_found(
    origin: WishlistOrigin,
    any_answered: bool,
    turned: &[(SourceKey, SourceError)],
    pre_paused: &[SourceKey],
    pauses: &backoff::Pauses,
    now: Instant,
) -> bool {
    if turned.is_empty() {
        return true;
    }
    if !any_answered {
        return false;
    }
    if origin == WishlistOrigin::Upgrade {
        return true;
    }
    turned
        .iter()
        .all(|(k, _)| pre_paused.contains(k) && pauses.is_long_pause(*k, now))
}

/// Whether an empty search across `asked` sources counts as a clean miss.
/// `SourceError::NothingToFetch` (e.g. a source that currently has no working
/// download/streaming instances) is still kept in `w.down` for the Sources UI,
/// but must not permanently block `wish_nothing_found` / `youtube_fallback`.
pub(super) fn search_is_clean(down: &[(SourceKey, SourceError)], answered: usize, asked: usize) -> bool {
    asked > 0
        && answered == asked
        && down.iter().all(|(_, e)| matches!(e, SourceError::NothingToFetch))
}

/// Grace window before a `Downloading` item with no `download` row at all is
/// treated as orphaned, avoiding races with transient state handoffs.
pub(super) const ORPHAN_NO_DOWNLOAD_GRACE_MS: i64 = 30_000;

/// Snapshot of active work for a `WishlistStatus::Downloading` item.
#[derive(Default)]
pub(super) struct DownloadingActivity<'a> {
    pub(super) has_run: bool,
    pub(super) has_saving: bool,
    pub(super) has_import_job: bool,
    pub(super) has_queued_import: bool,
    pub(super) has_pending_confirm: bool,
    pub(super) has_album_copy: bool,
    pub(super) has_pending_torrent_add: bool,
    pub(super) torrent_client_starting: bool,
    /// `Some(live_hashes)` when the torrent client is running (incomplete
    /// torrents, or completed ones not yet handed to the importer); `None`
    /// when the client is not running.
    pub(super) live_torrent_hashes: Option<&'a HashSet<String>>,
    /// All `download` rows whose `wishlist_id == Some(item.id)`.
    pub(super) downloads: &'a [nikgob_core::model::Download],
    /// True when the importer has active work running that could race.
    pub(super) importer_busy: bool,
    /// Non-negative elapsed milliseconds since `item.updated_at`.
    pub(super) age_ms: i64,
}

/// Returns `true` when a `WishlistStatus::Downloading` item has no active run,
/// import, pending confirmation, or live torrent bringing it a file.
pub(super) fn is_orphaned_downloading(act: &DownloadingActivity<'_>) -> bool {
    if act.has_run
        || act.has_saving
        || act.has_import_job
        || act.has_queued_import
        || act.has_pending_confirm
        || act.has_album_copy
        || act.has_pending_torrent_add
        || act.importer_busy
    {
        return false;
    }
    if act.downloads.is_empty() {
        return act.age_ms >= ORPHAN_NO_DOWNLOAD_GRACE_MS;
    }
    let any_non_terminal = act.downloads.iter().any(|d| {
        !matches!(
            d.status,
            nikgob_core::model::DownloadStatus::Done | nikgob_core::model::DownloadStatus::Failed
        )
    });
    if !any_non_terminal {
        return true;
    }
    if act.torrent_client_starting {
        return false;
    }
    match act.live_torrent_hashes {
        Some(live) => !act.downloads.iter().any(|d| {
            !matches!(
                d.status,
                nikgob_core::model::DownloadStatus::Done | nikgob_core::model::DownloadStatus::Failed
            ) && live.contains(&d.info_hash)
        }),
        None => false,
    }
}

impl Worker {
    // ------------------------------------------------------------- scheduler

    /// Starts searches while there are free slots.
    pub(crate) fn wish_tick(&mut self) {
        let mut dirty = self.reconcile_orphaned_downloading();
        if self.import.is_none() || !self.can_download() {
            if dirty {
                self.publish_wishlist();
            }
            return;
        }
        let limit = self.state.read().prefs.auto_download_limit.max(1) as usize;
        let busy = [WishlistStatus::Searching, WishlistStatus::Downloading]
            .iter()
            .map(|s| self.lib.list_wishlist_by_status(*s).map_or(0, |l| l.len()))
            .sum::<usize>();
        let mut free = limit.saturating_sub(busy);
        if free == 0 {
            if dirty {
                self.publish_wishlist();
            }
            return;
        }
        let now = Self::now();
        // Items whose file came another way are done; track items an album
        // item covers are searched with it, never apart.
        match self.lib.settle_downloaded_wishlist() {
            Ok(0) => {}
            Ok(n) => {
                log::info!("wishlist: {n} items have their file already");
                dirty = true;
            }
            Err(e) => log::warn!("wishlist: settling the downloaded items: {e}"),
        }
        let covered = self.lib.wishlist_covered().unwrap_or_default();
        let ask = (free + covered.len()) as u32;
        let mut due: Vec<WishlistItem> = self
            .lib
            .wishlist_due(WishlistStatus::New, now, ask)
            .unwrap_or_default()
            .into_iter()
            .filter(|i| !covered.contains(&i.id))
            .collect();
        if due.len() < free {
            // The weekly search of what was not found, or has only the
            // YouTube copy.
            due.extend(
                self.lib
                    .wishlist_due(WishlistStatus::NoTorrent, now, ask)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|i| i.next_try_at.is_some() && !covered.contains(&i.id)),
            );
        }
        for item in due {
            if free == 0 {
                break;
            }
            let (started, touched) = self.wish_search_item_batch(item, false);
            dirty |= touched;
            if started {
                free -= 1;
            }
        }
        if dirty {
            self.publish_wishlist();
        }
    }

    /// Starts a search for `item` if at least one eligible non-paused source
    /// is available; returns `true` when a search task was spawned and `false`
    /// when the item was deferred, blocked, already active, or settled without
    /// occupying a search slot.
    pub(super) fn wish_search_item(&mut self, item: WishlistItem) -> bool {
        self.wish_search_item_batch(item, true).0
    }

    /// Like [`Self::wish_search_item`], optionally deferring `publish_wishlist`
    /// to a batch caller. Returns `(started, wishlist_modified)`.
    pub(super) fn wish_search_item_batch(&mut self, item: WishlistItem, publish: bool) -> (bool, bool) {
        if matches!(
            item.status,
            WishlistStatus::Searching | WishlistStatus::Downloading | WishlistStatus::Done | WishlistStatus::Dismissed
        ) {
            return (false, false);
        }
        let all_sources = self.download_sources();
        if all_sources.is_empty() {
            return (false, false);
        }
        let want = self.want_of(&item);
        if want.artists.is_empty() || (want.title.is_none() && want.album.is_none()) {
            self.no_torrent(item.id, false);
            return (false, false);
        }
        let id = item.id;
        let now = Instant::now();
        let now_ms = Self::now();
        let all_keys: Vec<SourceKey> = all_sources.iter().map(|s| s.key()).collect();
        let plan = plan_search(
            &all_keys,
            self.streaming.wish.retry_only.get(&id).map(Vec::as_slice),
            self.streaming.wish.asked.get(&id),
            &self.streaming.wish.pauses,
            now,
            now_ms,
        );
        let (ask, paused) = match plan {
            SearchPlan::None => return (false, false),
            SearchPlan::Defer { paused, wait } => {
                // Keep `retry_only` intact and reschedule for the soonest pause
                // expiry without incrementing `attempts`, burning `LATER_TRIES`,
                // or spawning an empty search.
                let ready_at = now + wait;
                let asked_next: Vec<SourceKey> = paused
                    .iter()
                    .filter(|(k, _)| self.streaming.wish.pauses.until(*k, now).is_none_or(|u| u <= ready_at))
                    .map(|(k, _)| *k)
                    .collect();
                let partly = match item.scope {
                    WishlistScope::Album => match self.album_files(&item) {
                        (have, all) if have > 0 && have < all => Some((have, all)),
                        _ => None,
                    },
                    WishlistScope::Track => None,
                };
                let what = match (item.scope, partly) {
                    (_, Some(_)) => What::Rest,
                    (WishlistScope::Album, None) => What::Album,
                    (WishlistScope::Track, None) => What::Track,
                };
                let why: Vec<Refusal> = paused.iter().map(|(k, e)| refusal_at(*k, e, what, unix_now())).collect();
                let note = StoredLine::Later {
                    have: partly,
                    why,
                    at: at_words(wait),
                    asked: asked_next,
                }
                .encode();
                let at = now_ms + wait.as_millis() as i64;
                let paused_keys: Vec<SourceKey> = paused.iter().map(|(k, _)| *k).collect();
                log::info!(
                    "wishlist: {id} deferred for {} min (all candidate sources paused: {paused_keys:?})",
                    wait.as_secs().div_ceil(60),
                );
                self.set_item(id, |i| {
                    i.next_try_at = Some(at);
                    i.note = Some(note);
                });
                if publish {
                    self.publish_wishlist();
                }
                return (false, true);
            }
            SearchPlan::Search { ask, paused } => (ask, paused),
        };
        let sources: Vec<Arc<dyn Source>> = ask
            .iter()
            .filter_map(|k| all_sources.iter().find(|s| s.key() == *k).cloned())
            .collect();
        if sources.is_empty() {
            return (false, false);
        }
        // A few searches a day at most (including quality upgrades).
        let day = self.streaming.wish.tries.take(id, now_ms);
        if let Err(at) = day {
            self.save_backoff();
            let wait = Duration::from_millis((at - now_ms).max(0) as u64);
            log::info!("wishlist: {id} searched {} times today, again in {} min", backoff::DAY_TRIES, wait.as_secs() / 60);
            self.set_item(id, |i| {
                i.status = WishlistStatus::New;
                i.next_try_at = Some(at);
                i.note = Some(StoredLine::SearchAgain { at: at_words(wait) }.encode());
            });
            if publish {
                self.publish_wishlist();
            }
            return (false, true);
        }
        self.streaming.wish.retry_only.remove(&id);
        self.save_backoff();
        let not_asked: Vec<SourceKey> = paused.iter().map(|(k, _)| *k).collect();
        self.set_item(id, |i| {
            i.status = WishlistStatus::Searching;
            i.attempts += 1;
            i.note = Some(note_code(WishNote::Searching));
        });
        let names: Vec<&str> = sources.iter().map(|s| s.name()).collect();
        log::info!(
            "wishlist: searching {} — {} in {names:?}",
            want.artist(),
            want.title.as_deref().or(want.album.as_deref()).unwrap_or("?")
        );
        self.streaming.spawn(async move {
            let asked = sources.len();
            let asks = sources.iter().map(|s| {
                let s = s.clone();
                let want = &want;
                async move {
                    let r = match tokio::time::timeout(SEARCH_TIMEOUT, s.search(want)).await {
                        Ok(r) => r,
                        Err(_) => Err(SourceError::Unreachable("no answer in time".into())),
                    };
                    (s.key(), r)
                }
            });
            let mut offers = Vec::new();
            let (mut answered, mut down) = (Vec::new(), paused);
            for (key, r) in futures_util::future::join_all(asks).await {
                match r {
                    Ok(o) => {
                        log::info!("wishlist: {} offers from {key:?}", o.len());
                        offers.extend(o);
                        answered.push(key);
                    }
                    Err(SourceError::NotConfigured) => {}
                    // It searched, but nothing it finds can be had: no
                    // offers, and «Источники» say so.
                    Err(SourceError::NothingToFetch) => {
                        answered.push(key);
                        down.push((key, SourceError::NothingToFetch));
                    }
                    // Logged once per state, when it comes back
                    // ([`Worker::wish_msg`]).
                    Err(e) => down.push((key, e)),
                }
            }
            // Nobody could answer: not "not found", just later.
            let result = if answered.is_empty() && !down.is_empty() {
                Err(down.iter().map(|(k, e)| format!("{}: {e}", k.display_name())).collect::<Vec<_>>().join("; "))
            } else {
                Ok(offers)
            };
            // A genuine miss when every asked source answered and none sat out,
            // errored, or was unconfigured (`NothingToFetch` stays in `down`
            // for the Sources UI without blocking `youtube_fallback`).
            let clean = search_is_clean(&down, answered.len(), asked);
            Msg::Wish(WishMsg::Searched {
                item: id,
                result,
                answered,
                down,
                paused: not_asked,
                clean,
            })
        });
        if publish {
            self.publish_wishlist();
        }
        (true, true)
    }

    /// Reconciles any `WishlistStatus::Downloading` items that have no active
    /// run, import, pending confirmation, or live torrent bringing them a file
    /// (such as items whose linked torrent row is already `Done` or `Failed`
    /// while the target track still has no local file). Returns `true` when at
    /// least one item changed.
    pub(crate) fn reconcile_orphaned_downloading(&mut self) -> bool {
        let items = self.lib.list_wishlist_by_status(WishlistStatus::Downloading).unwrap_or_default();
        if items.is_empty() {
            return false;
        }
        let all_downloads = self.lib.list_downloads().unwrap_or_default();
        let mut by_wish: HashMap<WishlistId, Vec<nikgob_core::model::Download>> = HashMap::new();
        let mut by_hash: HashMap<String, nikgob_core::model::Download> = HashMap::with_capacity(all_downloads.len());
        for d in all_downloads {
            if let Some(w) = d.wishlist_id {
                by_wish.entry(w).or_default().push(d.clone());
            }
            by_hash.insert(d.info_hash.clone(), d);
        }
        let client_hashes = self.torrents.live_torrent_hashes(&by_hash);
        let importing = self.importing_wishes();
        let now_ms = Self::now();
        let mut changed = false;
        for item in items {
            let item_downloads = by_wish.get(&item.id).map(Vec::as_slice).unwrap_or(&[]);
            let age_ms = now_ms.saturating_sub(item.updated_at).max(0);
            let importer_busy = self.import.as_ref().is_some_and(|s| {
                !s.quiet() && (s.pending().is_empty() || age_ms < ORPHAN_NO_DOWNLOAD_GRACE_MS)
            });
            let act = DownloadingActivity {
                has_run: self.streaming.wish.runs.runs(item.id),
                has_saving: self.streaming.wish.saving.values().any(|w| *w == item.id),
                has_import_job: importing.contains(&item.id),
                has_queued_import: self.torrents.imports_after.iter().any(|(_, _, _, t)| t.wishlist == Some(item.id)),
                has_pending_confirm: self.files_wait(item.id),
                has_album_copy: self.album_copy_waits(item.id),
                has_pending_torrent_add: self.torrents.has_pending_add(item.id),
                torrent_client_starting: self.torrents.is_starting(),
                live_torrent_hashes: client_hashes.as_ref().map(|(live, _)| live),
                downloads: item_downloads,
                importer_busy,
                age_ms,
            };
            if is_orphaned_downloading(&act) {
                self.reconcile_downloading_item(&item, item_downloads, client_hashes.as_ref());
                changed = true;
            }
        }
        changed
    }

    fn reconcile_downloading_item(
        &mut self,
        item: &WishlistItem,
        item_downloads: &[nikgob_core::model::Download],
        client_hashes: Option<&(HashSet<String>, HashSet<String>)>,
    ) {
        let id = item.id;
        let satisfied = match (item.origin, item.scope) {
            (WishlistOrigin::Upgrade, _) => self.upgrade_reached(item),
            (_, WishlistScope::Track) => item
                .track_id
                .and_then(|t| self.lib.active_source(t).ok().flatten())
                .is_some_and(|s| s.kind.is_local() && s.quality_score > score::SAVED_STREAM),
            (_, WishlistScope::Album) => self.album_files(item).0 > 0,
        };
        let live_hashes = client_hashes.map(|(live, _)| live);
        let all_client_hashes = client_hashes.map(|(_, all)| all);
        for d in item_downloads {
            if live_hashes.is_some_and(|live| live.contains(&d.info_hash)) {
                continue;
            }
            if !satisfied {
                self.note_torrent_miss_hash(item, &d.info_hash);
            }
            let mut detached = d.clone();
            detached.wishlist_id = None;
            if !matches!(
                detached.status,
                nikgob_core::model::DownloadStatus::Done | nikgob_core::model::DownloadStatus::Failed
            ) && all_client_hashes.is_some_and(|all| !all.contains(&d.info_hash))
            {
                detached.status = nikgob_core::model::DownloadStatus::Failed;
            }
            detached.updated_at = Self::now();
            if let Err(e) = self.lib.put_download(&detached) {
                log::warn!("wishlist: detaching orphaned download {}: {e}", d.info_hash);
            }
        }
        log::warn!(
            "wishlist: reconciling orphaned Downloading item {id} ({}, satisfied={satisfied})",
            item.title.as_deref().unwrap_or("?"),
        );
        {
            let w = &mut self.streaming.wish;
            w.live.lock().remove(&id);
            w.from.remove(&id);
            w.offer_keys.remove(&id);
            w.confirmed_fetch.remove(&id);
            w.torrent_transfers.remove(&id);
        }
        self.drop_direct(id);
        if satisfied {
            if item.origin == WishlistOrigin::Upgrade {
                self.upgrade_done(item);
                return;
            }
            let note = match item.scope {
                WishlistScope::Album => {
                    let (have, all) = self.album_files(item);
                    if all > 0 && have == all {
                        note_code(WishNote::Done)
                    } else {
                        StoredLine::DoneCount { have, all }.encode()
                    }
                }
                WishlistScope::Track => note_code(WishNote::Done),
            };
            {
                let w = &mut self.streaming.wish;
                w.cands.remove(&id);
                w.doubtful.remove(&id);
                w.relabel.remove(&id);
                w.turned.remove(&id);
                w.later.remove(&id);
                w.retry_only.remove(&id);
                w.asked.remove(&id);
                w.tries.forget(id);
            }
            self.save_backoff();
            self.wish_line_drop(id);
            self.set_item(id, |i| {
                i.status = WishlistStatus::Done;
                i.next_try_at = None;
                i.note = Some(note);
            });
            return;
        }
        let has_in_memory = self.streaming.wish.cands.contains_key(&id)
            || self.streaming.wish.doubtful.contains_key(&id)
            || self.streaming.wish.turned.contains_key(&id);
        if has_in_memory {
            let _ = self.wish_next_candidate(id);
        } else if item.origin == WishlistOrigin::Upgrade {
            self.upgrade_none(id, false);
        } else {
            self.set_item(id, |i| {
                i.status = WishlistStatus::New;
                i.next_try_at = None;
                i.candidates_json = None;
                i.note = None;
            });
        }
    }

    /// A wishlist torrent failed to add, stalled with zero byte progress, or
    /// finished with no importable files: remember its hash as a miss so it is
    /// not re-picked and advance to the next candidate.
    pub(crate) fn wish_torrent_failed(&mut self, id: WishlistId, info_hash: Option<&str>) {
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return };
        if matches!(item.status, WishlistStatus::Dismissed | WishlistStatus::Done) {
            return;
        }
        if let Some(hash) = info_hash {
            self.note_torrent_miss_hash(&item, hash);
            if let Some(mut d) = self.lib.get_download(hash).ok().flatten()
                && d.wishlist_id == Some(id)
            {
                d.wishlist_id = None;
                d.updated_at = Self::now();
                let _ = self.lib.put_download(&d);
            }
        }
        {
            let w = &mut self.streaming.wish;
            w.live.lock().remove(&id);
            w.from.remove(&id);
            w.offer_keys.remove(&id);
            w.confirmed_fetch.remove(&id);
            w.torrent_transfers.remove(&id);
        }
        let _ = self.wish_next_candidate(id);
        self.publish_wishlist();
    }

    /// A running direct / Soulseek download or YouTube save stalled past its
    /// progress watchdog (its `Run` has already been stopped): record the
    /// stalled offer as failed and advance the wishlist item.
    pub(crate) fn wish_run_stalled(&mut self, id: WishlistId, is_youtube: bool, phase: v::TransferPhase, done: u64) {
        log::warn!("wishlist: direct download for {id} stalled ({phase:?}, {done} bytes), cancelling");
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return };
        if matches!(item.status, WishlistStatus::Dismissed | WishlistStatus::Done) {
            return;
        }
        if is_youtube {
            self.streaming.wish.from.remove(&id);
            self.set_item(id, |i| {
                i.status = WishlistStatus::NoTorrent;
                i.next_try_at = Some(Self::now() + RETRY_AFTER.as_millis() as i64);
                i.note = Some(note_code(WishNote::SaveFailed));
            });
            self.publish_wishlist();
            self.yt_fallback_next();
            return;
        }
        let stalled_offer = self.streaming.wish.cands.get(&id).and_then(|l| l.first()).cloned();
        let stalled_key = self.streaming.wish.offer_keys.remove(&id);
        if let Some(offer) = &stalled_offer {
            self.note_failed_offer(&item, offer, None);
        } else if let Some(key) = &stalled_key {
            self.note_failed_offer_key(&item, key);
        }
        self.streaming.wish.from.remove(&id);
        if self.streaming.wish.confirmed_fetch.remove(&id) {
            if let Some(offer) = stalled_offer {
                self.confirmed_fetch_failed(id, &offer);
            } else {
                self.no_torrent(id, false);
            }
        } else {
            let _ = self.wish_next_candidate(id);
        }
    }

    pub(crate) fn wish_msg(&mut self, m: WishMsg) {
        match m {
            WishMsg::Searched {
                item,
                result,
                answered,
                down,
                paused,
                clean,
            } => {
                let now = Instant::now();
                let now_ms = Self::now();
                let any_answered = !answered.is_empty();
                let mut kept = false;
                for k in answered {
                    let w = &mut self.streaming.wish;
                    w.asked.entry(item).or_default().insert(k, now_ms);
                    kept = true;
                    if !down.iter().any(|(dk, _)| *dk == k) {
                        w.down.remove(&k);
                        let _ = w.pauses.answered(k);
                    }
                }
                for (k, e) in &down {
                    let w = &mut self.streaming.wish;
                    // Once per state, not at every search.
                    if !w.down.insert(*k, e.clone()).is_some_and(|was| same_state(&was, e)) {
                        log::warn!("wishlist: {k:?}: {e}");
                    }
                    if paused.contains(k) {
                        continue;
                    }
                    if let Some(until) = w.pauses.failed(*k, e, now) {
                        log::info!("wishlist: {k:?} is not asked for {} min", (until - now).as_secs() / 60);
                        kept = true;
                    }
                }
                if kept {
                    self.save_backoff();
                }
                let turned: Vec<(SourceKey, SourceError)> = down.into_iter().filter(|(_, e)| e.is_refusal()).collect();
                self.streaming.wish.turned.insert(item, turned);
                self.publish_sources();
                self.wish_searched(item, result, clean, any_answered, &paused);
            }
            WishMsg::Fetched { item, offer, result } if self.streaming.wish.probe.contains_key(&item) => match result {
                Ok(Fetched::Torrent(p)) => self.wish_inspect(item, *offer, p),
                Ok(Fetched::Files(_) | Fetched::Partial { .. }) => self.probe_done(item, false),
                // The probe could not fetch it: not a clean «no file», so
                // not a genuine miss.
                Err(_) => {
                    if let Some(p) = self.streaming.wish.probe.get_mut(&item) {
                        p.err = true;
                    }
                    self.probe_done(item, false);
                }
            },
            WishMsg::Fetched { item, offer, result }
                if offer.source != SourceKey::Torrents
                    && (!self.streaming.wish.runs.runs(item)
                        || self.streaming.wish.offer_keys.get(&item).is_some_and(|k| *k != offer_key(&offer))) =>
            {
                log::debug!("wishlist: dropping stale fetch result for {item} from {:?}", offer.source);
                match result {
                    Ok(Fetched::Files(files)) | Ok(Fetched::Partial { files, .. }) => {
                        for p in files {
                            let _ = std::fs::remove_file(p);
                        }
                    }
                    _ => {}
                }
            }
            WishMsg::Fetched { item, offer, result } => match result {
                Ok(Fetched::Torrent(p)) => self.wish_inspect(item, *offer, p),
                Ok(Fetched::Files(files)) => {
                    let was_aside = self.streaming.wish.refusals.worked(offer.source);
                    if was_aside {
                        self.save_backoff();
                    }
                    if self.streaming.wish.fetch_down.remove(&offer.source).is_some() {
                        self.publish_sources();
                    }
                    let key = offer.source;
                    self.wish_files(item, *offer, files);
                    if was_aside {
                        self.wish_wake(key);
                    }
                }
                Ok(Fetched::Partial { files, missing, error }) => self.wish_partial(item, *offer, files, missing.len(), error),
                Err(e) => {
                    log::warn!("wishlist: fetching {} from {:?}: {e}", offer.title, offer.source);
                    let peer_denied = is_soulseek_peer_denial(offer.source, &e);
                    let was_confirmed = self.streaming.wish.confirmed_fetch.remove(&item);
                    let refused = e.is_refusal() && offer.source != SourceKey::Torrents && !peer_denied;
                    // Remember broken offers, denied Soulseek peers, and any offer the
                    // user explicitly confirmed and saw fail, while keeping automatic
                    // source-wide transient refusals (403/429/5xx) retryable once the
                    // source recovers.
                    if (was_confirmed || !refused)
                        && let Some(wi) = self.lib.get_wishlist_item(item).ok().flatten()
                    {
                        self.note_failed_offer(&wi, &offer, Some(&e));
                    }
                    if offer.source != SourceKey::Torrents
                        && !peer_denied
                        && fetch_down_text_in(self.locale(), &e, None).is_some()
                    {
                        self.streaming.wish.fetch_down.insert(offer.source, e.clone());
                        self.publish_sources();
                    }
                    self.streaming.wish.live.lock().remove(&item);
                    self.streaming.wish.runs.end(item);
                    self.drop_direct(item);
                    if was_confirmed {
                        self.confirmed_fetch_failed(item, &offer);
                        return;
                    }
                    if refused {
                        self.wish_turned_away(item, &offer, &e);
                    }
                    let next = self.wish_next_candidate(item);
                    if refused {
                        self.refusal_line(item, &offer, &e, &next);
                    }
                }
            },
            WishMsg::Inspected {
                item,
                offer,
                payload,
                result,
            } => self.wish_inspected(item, *offer, payload, result),
            WishMsg::Saved { item, track, run, quiet, result } => self.wish_saved(item, track, run, quiet, result),
            WishMsg::RunStopped { item, token } => self.run_stopped(item, token),
            WishMsg::AlbumCame { item, origin, files, images } => self.album_staged(item, origin, files, images),
            WishMsg::AlbumRestored { release, done, failed, left } => self.album_restored(release, done, failed, left),
        }
    }

    fn wish_searched(
        &mut self,
        id: WishlistId,
        result: Result<Vec<Offer>, String>,
        clean: bool,
        any_answered: bool,
        pre_paused: &[SourceKey],
    ) {
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return };
        if item.status != WishlistStatus::Searching {
            return; // dismissed meanwhile
        }
        let offers = match result {
            Ok(c) => c,
            Err(e) => {
                // The sources are down: not "not found", just later.
                log::warn!("wishlist search: {e}");
                if self.streaming.wish.turned.get(&id).is_some_and(|t| !t.is_empty()) {
                    self.wish_later(id);
                    return;
                }
                self.set_item(id, |i| {
                    i.status = WishlistStatus::New;
                    i.next_try_at = Some(Self::now() + 3_600_000);
                    i.note = Some(note_code(WishNote::SourcesSilent));
                });
                self.publish_wishlist();
                return;
            }
        };
        let want = self.want_of(&item);
        let order: Vec<SourceKey> = self.state.read().prefs.source_order().iter().map(|s| s.key).collect();
        // A better copy of a file the library has: only what is at least as
        // good as the user wants.
        let copy = self.copy_quality(&item).or_else(|| self.upgrade_floor(&item));
        // …and really better than one of the item's files at least
        // ([`nikgob_core::quality::really_better`]): nothing is better than
        // our Opus of a genuine FLAC, or a genuine FLAC.
        let ranks = self.upgrade_ranks(&item);
        // A source set aside (its downloads kept failing) is not picked;
        // the item may wait for it.
        let now = Instant::now();
        let mut offers = offers;
        let mut aside: Vec<SourceKey> = Vec::new();
        offers.retain(|o| {
            let out = self.streaming.wish.refusals.aside(o.source, now).is_some();
            if out && !aside.contains(&o.source) {
                aside.push(o.source);
            }
            !out
        });
        // A place a file of which held another song for the track is not
        // taken for it again.
        let bad = self.wrong_places(&item);
        if !bad.is_empty() {
            offers.retain(|o| {
                let out = bad.contains(&offer_key(o));
                if out {
                    log::info!("wishlist: {} gave another song for {:?} before, left out", o.title, want.title);
                }
                !out
            });
        }
        for key in aside {
            let left = self.streaming.wish.refusals.aside(key, now).map(|u| u - now);
            log::info!("wishlist: {key:?} is set aside, its offers wait");
            // Told as what it kept doing (a 403 is not «просит подождать»).
            let why = self.streaming.wish.refusals.why(key).cloned().unwrap_or(SourceError::RateLimited { retry_after: left });
            self.streaming.wish.turned.entry(id).or_default().push((key, why));
        }
        let now_ms = Self::now();
        let ranked: Vec<_> = rank(offers, &want, &order)
            .into_iter()
            // With a copy, only what is better than it.
            .filter(|r| copy.is_none_or(|q| r.offer.quality() > q))
            .filter(|r| upgrade::offer_counts(ranks.as_deref(), r.offer.quality()))
            // A torrent whose list had no file of it before: never again.
            .filter(|r| {
                let missed = self.missed_before(&item, &r.offer);
                if missed {
                    log::info!("wishlist: {} had no file of it before", r.offer.title);
                }
                !missed
            })
            // An offer that failed to download (or was a fake/duplicate upgrade)
            // recently is skipped so broken candidates never loop back into «Подтверди».
            .filter(|r| {
                let failed = self.offer_failed_before(&item, &r.offer, now_ms);
                if failed {
                    log::info!("wishlist: {} failed for this item recently, skipped", r.offer.title);
                }
                !failed
            })
            // An offer the user explicitly rejected in «Подтверди» (or that
            // already downloaded a non-improving copy) is not re-offered.
            .filter(|r| {
                let rejected = self.offer_rejected_before(&item, &r.offer);
                if rejected {
                    log::info!("wishlist: {} was rejected or did not improve this item before, skipped", r.offer.title);
                }
                !rejected
            })
            // A better copy of an album is a folder with the album's songs
            // in it, not one that only shares a word with it.
            .filter(|r| match crate::soulseek::folder_listing(&r.offer) {
                Some(files) => {
                    let fits = self.upgrade_folder_fits(&item, &files);
                    if !fits {
                        log::info!("wishlist: {} has none of the songs of {:?}", r.offer.title, want.album);
                    }
                    fits
                }
                None => true,
            })
            .collect();
        let settle_miss = should_settle_not_found(
            item.origin,
            any_answered,
            self.streaming.wish.turned.get(&id).map(Vec::as_slice).unwrap_or(&[]),
            pre_paused,
            &self.streaming.wish.pauses,
            now,
        );
        if ranked.is_empty() {
            if settle_miss {
                let cleared = {
                    let w = &mut self.streaming.wish;
                    w.turned.remove(&id);
                    let had_later = w.later.remove(&id).is_some();
                    let had_retry = w.retry_only.remove(&id).is_some();
                    had_later || had_retry
                };
                if cleared {
                    self.save_backoff();
                }
                self.wish_nothing_found(id, clean);
            } else {
                self.wish_later(id);
            }
            return;
        }
        if settle_miss {
            self.streaming.wish.turned.remove(&id);
        }
        // It replaces a file the user has: asked first, unless they let it.
        if self.upgrade_asks(&item) {
            let offers: Vec<Offer> = ranked.into_iter().map(|r| r.offer).collect();
            self.confirm_after_look(id, offers);
            return;
        }
        match pick(&ranked, copy) {
            Some(first) => {
                // Every sure one the policy takes without asking (lossless,
                // or better than the copy), best first, the picked first:
                // when one source turns the download away, the next takes over.
                let takes = |r: &nikgob_sources::select::Ranked| {
                    r.verdict.sure && (r.offer.lossless() || copy.is_some_and(|q| r.offer.quality() > q))
                };
                let mut sure: Vec<Offer> = vec![ranked[first].offer.clone()];
                sure.extend(
                    ranked
                        .iter()
                        .enumerate()
                        .filter(|(i, r)| *i != first && takes(r))
                        .map(|(_, r)| r.offer.clone()),
                );
                // The rest (doubtful, or lossy and sure) go to «Подтверди»
                // when every one taken is turned away: another source's
                // file to choose, not a wait for the one that refuses.
                let doubtful: Vec<Offer> = ranked
                    .iter()
                    .enumerate()
                    .filter(|(i, r)| *i != first && !takes(r))
                    .map(|(_, r)| r.offer.clone())
                    .collect();
                let best = sure[0].clone();
                self.streaming.wish.cands.insert(id, sure);
                self.streaming.wish.doubtful.insert(id, doubtful);
                self.wish_fetch(id, best);
            }
            None => {
                let doubtful: Vec<Offer> = ranked.into_iter().map(|r| r.offer).collect();
                self.confirm_after_look(id, doubtful);
            }
        }
    }

    /// The doubtful `offers` (best first) into «Подтверди»; for a track,
    /// the torrents among them only once their list shows its file
    /// ([`Probe`]).
    fn confirm_after_look(&mut self, id: WishlistId, offers: Vec<Offer>) {
        // A track's torrents, and those of an album a better copy is looked
        // for (its list must have the album's songs), are looked into first,
        // the likeliest by their titles and sizes first.
        let item = self.lib.get_wishlist_item(id).ok().flatten();
        let track = item
            .as_ref()
            .is_some_and(|i| i.scope == WishlistScope::Track || i.origin == WishlistOrigin::Upgrade);
        let mut looked: Vec<usize> = offers
            .iter()
            .enumerate()
            .filter(|(_, o)| track && o.source == SourceKey::Torrents)
            .map(|(i, _)| i)
            .collect();
        if let Some(item) = &item {
            let want = self.want_of(item);
            // Stable: alike ones stay in the policy's order.
            looked.sort_by(|a, b| look_first(&offers[*b], &want).total_cmp(&look_first(&offers[*a], &want)));
        }
        looked.truncate(PROBE_MAX);
        // The torrents not looked into stay out; the rest keep their order.
        let mut all: Vec<Offer> = Vec::new();
        let mut at: HashMap<usize, usize> = HashMap::new();
        for (i, o) in offers.into_iter().enumerate() {
            if track && o.source == SourceKey::Torrents && !looked.contains(&i) {
                continue;
            }
            at.insert(i, all.len());
            all.push(o);
        }
        let todo: Vec<usize> = looked.iter().filter_map(|i| at.get(i).copied()).collect();
        self.streaming.wish.probe.insert(id, Probe { all, todo, passed: HashSet::new(), err: false });
        self.probe_next(id);
    }

    /// The next torrent of the item's [`Probe`], or «Подтверди» with what
    /// passed once none is left.
    fn probe_next(&mut self, id: WishlistId) {
        let Some(p) = self.streaming.wish.probe.get_mut(&id) else { return };
        if p.todo.is_empty() {
            let Some(p) = self.streaming.wish.probe.remove(&id) else { return };
            // A probe that failed to fetch or list is not a clean «no file».
            let clean = !p.err;
            let shown: Vec<Offer> = p
                .all
                .into_iter()
                .enumerate()
                .filter(|(i, o)| o.source != SourceKey::Torrents || p.passed.contains(i))
                .map(|(_, o)| o)
                .take(CONFIRM_OPTIONS)
                .collect();
            if shown.is_empty() {
                // None of them had the file; a source that said no may give it later.
                if self.streaming.wish.turned.get(&id).is_some_and(|t| !t.is_empty()) {
                    self.wish_later(id);
                } else {
                    self.wish_nothing_found(id, clean);
                }
            } else {
                self.ask_confirm(id, &shown);
            }
            return;
        }
        let offer = p.all[p.todo[0]].clone();
        let Some(source) = self.source_of(offer.source) else {
            // Its source is gone: it could not be asked, not a clean «no».
            if let Some(p) = self.streaming.wish.probe.get_mut(&id) {
                p.err = true;
                p.todo.remove(0);
            }
            return self.probe_next(id);
        };
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return };
        let want = self.want_of(&item);
        let dest = self.direct_dir(id);
        let note = StoredLine::CheckingTorrent { title: offer.title.clone() }.encode();
        self.set_item(id, |i| i.note = Some(note));
        self.streaming.spawn(async move {
            let quiet: nikgob_core::source::Progress = Arc::new(|_, _| {});
            let result = match tokio::time::timeout(Duration::from_secs(60), source.fetch(&offer, &want, &dest, quiet)).await {
                Ok(r) => r,
                Err(_) => Err(SourceError::Unreachable("the torrent took too long".into())),
            };
            Msg::Wish(WishMsg::Fetched { item: id, offer: Box::new(offer), result })
        });
        self.publish_wishlist();
    }

    /// The torrent the item's [`Probe`] looks into now has the track's
    /// file (`found`) or not: on to the next, or to «Подтверди» with it
    /// once one has it.
    fn probe_done(&mut self, id: WishlistId, found: bool) {
        if let Some(p) = self.streaming.wish.probe.get_mut(&id)
            && !p.todo.is_empty()
        {
            let i = p.todo.remove(0);
            if found {
                p.passed.insert(i);
                p.todo.clear();
            }
        }
        self.probe_next(id);
    }

    /// The user picks among `shown` in «Подтверди».
    fn ask_confirm(&mut self, id: WishlistId, shown: &[Offer]) {
        let json = serde_json::to_string(shown).ok();
        let upgrade = self.is_upgrade(id);
        self.set_item(id, |i| {
            i.status = WishlistStatus::Confirm;
            i.candidates_json = json;
            i.note = Some(note_code(if upgrade { WishNote::FoundBetter } else { WishNote::NotSure }));
        });
        if upgrade {
            self.upgrade_offered(id, shown);
        }
        self.publish_wishlist();
    }

    /// The source of an offer, on or not (a pick in «Подтверди» from a
    /// source switched off since still downloads).
    fn source_of(&self, key: SourceKey) -> Option<Arc<dyn Source>> {
        if key == SourceKey::Torrents {
            return self
                .indexer
                .as_ref()
                .map(|i| Arc::new(nikgob_sources::torrent::IndexerSource::new(i.clone())) as Arc<dyn Source>);
        }
        self.sources.iter().find(|s| s.key() == key).cloned()
    }

    /// The folder a direct download of `item` writes into.
    pub(super) fn direct_dir(&self, item: WishlistId) -> PathBuf {
        let root = match &self.import {
            Some(svc) => svc.config().downloads_dir.join(SOURCES_DIR),
            None => std::env::temp_dir().join("nikgob-sources"),
        };
        root.join(item.to_string())
    }

    /// The folder of `item`'s direct download goes (the import took it, or
    /// it failed).
    pub(super) fn drop_direct(&mut self, item: WishlistId) {
        if let Some(dir) = self.streaming.wish.direct.remove(&item)
            && dir.exists()
            && let Err(e) = std::fs::remove_dir_all(&dir)
        {
            log::warn!("removing {}: {e}", dir.display());
        }
    }

    pub(super) fn wish_fetch(&mut self, id: WishlistId, offer: Offer) {
        let Some(source) = self.source_of(offer.source) else {
            self.wish_next_candidate(id);
            return;
        };
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return };
        self.upgrade_fetching(&item);
        let want = self.want_of(&item);
        match nikgob_sources::matching::performer_of(&offer, &want).filter(|_| item.scope == WishlistScope::Track) {
            Some(names) => self.streaming.wish.relabel.insert(id, names),
            None => self.streaming.wish.relabel.remove(&id),
        };
        let torrent = offer.source == SourceKey::Torrents;
        let dest = self.direct_dir(id);
        let from = if offer.provider.is_empty() { offer.source.display_name().to_owned() } else { offer.provider.clone() };
        self.streaming.wish.from.insert(id, from);
        self.streaming.wish.offer_keys.insert(id, offer_key(&offer));
        if torrent {
            let note = StoredLine::Torrent { title: offer.title.clone() }.encode();
            self.set_item(id, |i| i.note = Some(note));
        } else {
            let _ = std::fs::remove_dir_all(&dest);
            if let Err(e) = std::fs::create_dir_all(&dest) {
                log::warn!("{}: {e}", dest.display());
                self.toast_err(nikgob_core::i18n::errors_in(self.locale()).could_not_create_folder, None);
                return;
            }
            self.streaming.wish.direct.insert(id, dest.clone());
            self.streaming.wish.live.lock().insert(id, (0, offer.size_bytes));
            let note = StoredLine::Offer { offer: OfferWords::of(&offer), title: offer.title.clone() }.encode();
            self.set_item(id, |i| {
                i.status = WishlistStatus::Downloading;
                i.note = Some(note);
            });
        }
        let live = self.streaming.wish.live.clone();
        let size = offer.size_bytes;
        let progress: nikgob_core::source::Progress = Arc::new(move |done, total| {
            let mut l = live.lock();
            // Only while it runs: a late call of a stopped one adds nothing.
            if let Some(at) = l.get_mut(&id) {
                *at = (done, total.or(size).filter(|t| *t > 0));
            }
        });
        let (title, source_name) = (self.item_title(id), offer.source.display_name().to_owned());
        let from = self.streaming.wish.from.get(&id).cloned().unwrap_or_default();
        let folder = dest.clone();
        let token = self.streaming.wish.runs.reserve();
        let task = self.streaming.spawn(async move {
            let limit = if torrent { Duration::from_secs(120) } else { FETCH_TIMEOUT };
            let result = match tokio::time::timeout(limit, source.fetch(&offer, &want, &dest, progress)).await {
                Ok(r) => r,
                Err(_) => Err(SourceError::Unreachable("the download took too long".into())),
            };
            Msg::Wish(WishMsg::Fetched {
                item: id,
                offer: Box::new(offer),
                result,
            })
        });
        // A torrent's fetch only brings its .torrent: the torrent's own row
        // follows once it is added.
        if !torrent {
            self.streaming.wish.runs.start(id, token, title, from, Some(source_name), Some(folder), Some(task));
        }
        self.publish_wishlist();
        self.publish_running();
    }

    /// A source other than torrents brought its files: the import takes
    /// them for the item, as a file the user handed in would be.
    fn wish_files(&mut self, id: WishlistId, offer: Offer, files: Vec<PathBuf>) {
        self.streaming.wish.live.lock().remove(&id);
        self.streaming.wish.runs.end(id);
        let was_confirmed = self.streaming.wish.confirmed_fetch.remove(&id);
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else {
            self.drop_direct(id);
            return;
        };
        if matches!(item.status, WishlistStatus::Dismissed | WishlistStatus::Done) || files.is_empty() {
            self.drop_direct(id);
            if files.is_empty() {
                self.note_failed_offer(&item, &offer, None);
                if was_confirmed {
                    self.confirmed_fetch_failed(id, &offer);
                } else {
                    self.wish_next_candidate(id);
                }
            }
            return;
        }
        // A better copy of an album asked for by hand: matched and asked
        // about first, nothing imported yet.
        if album_better::hand_album(&item) {
            self.album_came(id, files, SourceOrigin::Inbox);
            self.publish_wishlist();
            return;
        }
        let one = files.len() == 1 && item.scope == WishlistScope::Track && self.targets_of(&item).len() == 1;
        let targets = self.item_targets(&item, one);
        // Named apart from the item's own line of «История» («Artist —
        // Title», [`Self::wish_line`]): the import leaves a line of its own.
        let title = format!("{}: {}", offer.provider, item.title.clone().unwrap_or_default());
        let note = StoredLine::Offer { offer: OfferWords::of(&offer), title: offer.title.clone() }.encode();
        if self.import_for(files, title, SourceOrigin::Inbox, targets) {
            self.set_item(id, |i| {
                i.status = WishlistStatus::Downloading;
                i.note = Some(note);
            });
        } else {
            self.drop_direct(id);
            self.note_failed_offer(&item, &offer, None);
            if was_confirmed {
                self.confirmed_fetch_failed(id, &offer);
            } else {
                self.wish_next_candidate(id);
            }
        }
        self.publish_wishlist();
    }

    fn wish_inspect(&mut self, id: WishlistId, offer: Offer, payload: TorrentPayload) {
        let tx = self.streaming.internal.clone();
        self.with_client(Box::new(move |w, c| {
            let Some(svc) = &w.import else { return };
            svc.spawn(async move {
                let result = c.inspect(payload.clone()).await.map_err(|e| e.to_string());
                let _ = tx.send(crate::import::Internal::Stream(Msg::Wish(WishMsg::Inspected {
                    item: id,
                    offer: Box::new(offer),
                    payload,
                    result,
                })));
            });
        }));
    }

    fn wish_inspected(
        &mut self,
        id: WishlistId,
        offer: Offer,
        payload: TorrentPayload,
        result: Result<nikgob_torrent::TorrentMeta, String>,
    ) {
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return };
        if matches!(item.status, WishlistStatus::Dismissed | WishlistStatus::Done) {
            self.streaming.wish.probe.remove(&id);
            return;
        }
        if self.streaming.wish.probe.contains_key(&id) {
            let want = self.want_of(&item);
            let found = match &result {
                Ok(meta) => {
                    let files: Vec<(usize, String, u64)> = meta.files.iter().map(|f| (f.index, f.path.clone(), f.size)).collect();
                    let found = pick_files(&files, &want).is_some_and(|p| picked_fits(&item, &want, &files, &p))
                        && self.torrent_fits(&item, &files);
                    if !found {
                        self.note_miss(&item, &offer, Some(meta.info_hash.as_str()));
                    }
                    found
                }
                // Not listed (no peers in time): not a miss, asked again
                // later — and not a clean one for the fallback either.
                Err(_) => {
                    if let Some(p) = self.streaming.wish.probe.get_mut(&id) {
                        p.err = true;
                    }
                    false
                }
            };
            log::info!("wishlist: {} {} of {:?}", offer.title, if found { "has a file" } else { "has no file" }, want.title);
            self.probe_done(id, found);
            return;
        }
        let meta = match result {
            Ok(m) => m,
            Err(e) => {
                log::warn!("wishlist: listing {}: {e}", offer.title);
                self.note_failed_offer(&item, &offer, None);
                if self.streaming.wish.confirmed_fetch.remove(&id) {
                    self.confirmed_fetch_failed(id, &offer);
                } else {
                    self.wish_next_candidate(id);
                }
                return;
            }
        };
        let files: Vec<(usize, String, u64)> = meta.files.iter().map(|f| (f.index, f.path.clone(), f.size)).collect();
        let want = self.want_of(&item);
        let Some(picked) = pick_files(&files, &want)
            .filter(|p| picked_fits(&item, &want, &files, p))
            .filter(|_| self.torrent_fits(&item, &files))
        else {
            log::info!("wishlist: {} has no file of {:?}", offer.title, want.title.as_ref().or(want.album.as_ref()));
            self.note_miss(&item, &offer, Some(meta.info_hash.as_str()));
            if self.streaming.wish.confirmed_fetch.remove(&id) {
                self.confirmed_fetch_failed(id, &offer);
            } else {
                self.wish_next_candidate(id);
            }
            return;
        };
        self.streaming.wish.confirmed_fetch.remove(&id);
        let size: u64 = files.iter().filter(|(i, ..)| picked.contains(i)).map(|(.., s)| s).sum();
        let seeders = candidate_of(&offer).and_then(|c| c.seeders).unwrap_or(0);
        let note = StoredLine::TorrentFound {
            format: offer.format.clone(),
            size,
            seeders,
            title: offer.title.clone(),
        }
        .encode();
        self.set_item(id, |i| {
            i.status = WishlistStatus::Downloading;
            i.note = Some(note);
        });
        let magnet = match &payload {
            TorrentPayload::Magnet(m) => Some(m.clone()),
            TorrentPayload::TorrentFile(_) => None,
        };
        self.add_payload_for(payload, Some(picked), magnet, Some(id));
        self.publish_wishlist();
    }

    /// What an item's torrent misses are kept under: its track, or its
    /// album.
    fn miss_target(item: &WishlistItem) -> Option<String> {
        match item.scope {
            WishlistScope::Track => item.track_id.map(|t| format!("t{t}")),
            _ => item.release_id.map(|r| format!("r{r}")),
        }
    }

    /// The torrent's `cache` keys of a miss for the item: its info hash
    /// (the indexer's, the list's) and the indexer's id of it.
    fn miss_keys(item: &WishlistItem, offer: &Offer, listed: Option<&str>) -> Vec<String> {
        let Some(target) = Self::miss_target(item) else { return Vec::new() };
        let cand = candidate_of(offer);
        let mut keys: Vec<String> = cand
            .as_ref()
            .and_then(|c| c.info_hash.as_deref())
            .into_iter()
            .chain(listed)
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(|h| format!("{MISS_KEY}:{target}:{}", h.to_lowercase()))
            .collect();
        if !offer.id.is_empty() {
            keys.push(format!("{MISS_KEY}:{target}:id:{}:{}", offer.provider, offer.id));
        }
        keys.dedup();
        keys
    }

    /// The torrent's list came without the item's file: kept, so it is
    /// never looked into or offered for the item again.
    fn note_miss(&self, item: &WishlistItem, offer: &Offer, listed: Option<&str>) {
        for key in Self::miss_keys(item, offer, listed) {
            if let Err(e) = self.lib.cache_put(&key, Self::now(), "1") {
                log::warn!("wishlist: a torrent's miss is not kept: {e}");
            }
        }
    }

    /// Remembers a dead/stalled/unmatched torrent info hash for `item` so
    /// subsequent searches skip that exact torrent.
    fn note_torrent_miss_hash(&self, item: &WishlistItem, info_hash: &str) {
        let h = info_hash.trim();
        if h.is_empty() {
            return;
        }
        if let Some(target) = Self::miss_target(item) {
            let key = format!("{MISS_KEY}:{target}:{}", h.to_lowercase());
            if let Err(e) = self.lib.cache_put(&key, Self::now(), "1") {
                log::warn!("wishlist: a torrent's miss is not kept: {e}");
            }
        }
    }

    /// The torrent's list was seen before without the item's file.
    fn missed_before(&self, item: &WishlistItem, offer: &Offer) -> bool {
        offer.source == SourceKey::Torrents
            && Self::miss_keys(item, offer, None).iter().any(|k| self.lib.cache_get(k).ok().flatten().is_some())
    }

    fn failed_offer_cache_key(item: &WishlistItem, key: &str) -> Option<String> {
        Self::miss_target(item).map(|t| format!("{FAILED_OFFER_KEY}:{t}:{key}"))
    }

    fn soulseek_peer_fail_key(item: &WishlistItem, provider: &str) -> Option<String> {
        let p = provider.trim().to_ascii_lowercase();
        (!p.is_empty()).then(|| Self::miss_target(item).map(|t| format!("{FAILED_OFFER_KEY}:{t}:slsk-peer:{p}"))).flatten()
    }

    /// Remembers that `key` (`offer_key`) failed or did not improve `item`, so
    /// future searches skip it until [`FAILED_OFFER_TTL_MS`] passes.
    pub(super) fn note_failed_offer_key(&self, item: &WishlistItem, key: &str) {
        if let Some(cache_key) = Self::failed_offer_cache_key(item, key)
            && let Err(e) = self.lib.cache_put(&cache_key, Self::now(), "1")
        {
            log::warn!("wishlist: a failed offer is not kept: {e}");
        }
    }

    /// Remembers that `offer` failed to download for `item` (and for a
    /// Soulseek peer rejection like `Banned` / `Too many megabytes`, that peer
    /// for this item too).
    fn note_failed_offer(&self, item: &WishlistItem, offer: &Offer, err: Option<&SourceError>) {
        self.note_failed_offer_key(item, &offer_key(offer));
        if err.is_some_and(|e| is_soulseek_peer_denial(offer.source, e))
            && let Some(peer_key) = Self::soulseek_peer_fail_key(item, &offer.provider)
            && let Err(e) = self.lib.cache_put(&peer_key, Self::now(), "1")
        {
            log::warn!("wishlist: a denied Soulseek peer is not kept: {e}");
        }
    }

    /// Whether `offer` failed recently for `item` and should be skipped.
    fn offer_failed_before(&self, item: &WishlistItem, offer: &Offer, now: i64) -> bool {
        if let Some(key) = Self::failed_offer_cache_key(item, &offer_key(offer))
            && let Some((at, _)) = self.lib.cache_get(&key).ok().flatten()
            && now.saturating_sub(at) < FAILED_OFFER_TTL_MS
        {
            return true;
        }
        if offer.source == SourceKey::Soulseek
            && let Some(peer_key) = Self::soulseek_peer_fail_key(item, &offer.provider)
            && let Some((at, _)) = self.lib.cache_get(&peer_key).ok().flatten()
            && now.saturating_sub(at) < SOULSEEK_PEER_FAIL_TTL_MS
        {
            return true;
        }
        false
    }

    fn rejected_offer_cache_key(item: &WishlistItem, key: &str) -> Option<String> {
        Self::miss_target(item).map(|t| format!("{REJECTED_OFFER_KEY}:{t}:{key}"))
    }

    /// Permanently remembers that `key` (`offer_key`) was rejected by the user
    /// or downloaded a non-improving copy for `item`.
    pub(super) fn note_rejected_offer_key(&self, item: &WishlistItem, key: &str) {
        if let Some(cache_key) = Self::rejected_offer_cache_key(item, key)
            && let Err(e) = self.lib.cache_put(&cache_key, Self::now(), "1")
        {
            log::warn!("wishlist: a rejected offer is not kept: {e}");
        }
    }

    /// Permanently remembers that `offer` was rejected by the user for `item`.
    pub(super) fn note_rejected_offer(&self, item: &WishlistItem, offer: &Offer) {
        self.note_rejected_offer_key(item, &offer_key(offer));
    }

    /// Whether `offer` was previously rejected by the user (or proven
    /// non-improving) for `item`.
    fn offer_rejected_before(&self, item: &WishlistItem, offer: &Offer) -> bool {
        Self::rejected_offer_cache_key(item, &offer_key(offer))
            .is_some_and(|key| self.lib.cache_get(&key).ok().flatten().is_some())
    }

    fn upgrade_dup_count_key(item: &WishlistItem) -> Option<String> {
        Self::miss_target(item).map(|t| format!("{UPGRADE_DUP_COUNT_KEY}:{t}"))
    }

    /// Increments and returns how many non-improving downloads landed for `item`.
    pub(super) fn note_upgrade_dup_miss(&self, item: &WishlistItem) -> u32 {
        let Some(key) = Self::upgrade_dup_count_key(item) else { return 0 };
        let prev = self
            .lib
            .cache_get(&key)
            .ok()
            .flatten()
            .and_then(|(_, v)| v.parse::<u32>().ok())
            .unwrap_or(0);
        let next = prev.saturating_add(1);
        let _ = self.lib.cache_put(&key, Self::now(), &next.to_string());
        next
    }

    /// Clears the non-improving download counter when the user manually asks
    /// for a better copy again.
    pub(super) fn clear_upgrade_dup_miss(&self, item: &WishlistItem) {
        if let Some(key) = Self::upgrade_dup_count_key(item)
            && let Some((_, val)) = self.lib.cache_get(&key).ok().flatten()
        {
            let _ = self.lib.cache_forget(&key, &val);
        }
    }

    /// A download the user explicitly confirmed in «Подтверди» failed: notify
    /// clearly, clear pending retry state, and settle the item as not found /
    /// scheduled later so it never loops straight back into «Подтверди».
    fn confirmed_fetch_failed(&mut self, id: WishlistId, offer: &Offer) {
        let from = if offer.provider.is_empty() {
            offer.source.display_name().to_owned()
        } else {
            offer.provider.clone()
        };
        let title = self.item_title(id);
        let msg = nikgob_core::i18n::ErrorStrings::confirm_download_failed_in(self.locale(), &title, &from);
        let w = &mut self.streaming.wish;
        w.cands.remove(&id);
        w.doubtful.remove(&id);
        w.turned.remove(&id);
        w.from.remove(&id);
        w.offer_keys.remove(&id);
        self.toast_err(msg.clone(), None);
        self.no_torrent(id, false);
        self.wish_line(id, title, String::new(), Some(msg));
    }

    /// A torrent's list (path, size) for an item that looks for a better
    /// copy of an album: it has the album's songs. Anything else passes.
    fn torrent_fits(&self, item: &WishlistItem, files: &[(usize, String, u64)]) -> bool {
        let names: Vec<(String, Option<u32>)> = files.iter().map(|(_, p, _)| (p.clone(), None)).collect();
        self.upgrade_folder_fits(item, &names)
    }

    /// The offer did not work out: the next sure one, else the doubtful
    /// ones in «Подтверди», else later when a source turned the item away,
    /// else not found.
    pub(super) fn wish_next_candidate(&mut self, id: WishlistId) -> Next {
        // Turned down (or done) meanwhile: nothing more for it.
        if self
            .lib
            .get_wishlist_item(id)
            .ok()
            .flatten()
            .is_none_or(|i| matches!(i.status, WishlistStatus::Dismissed | WishlistStatus::Done))
        {
            let w = &mut self.streaming.wish;
            w.cands.remove(&id);
            w.doubtful.remove(&id);
            w.probe.remove(&id);
            return Next::NotFound;
        }
        let next = match self.streaming.wish.cands.get_mut(&id) {
            Some(list) if !list.is_empty() => {
                list.remove(0);
                list.first().cloned()
            }
            _ => None,
        };
        match next {
            Some(c) => {
                let source = c.source;
                self.wish_fetch(id, c);
                Next::Offer(source)
            }
            None => {
                self.streaming.wish.cands.remove(&id);
                let doubtful = self.streaming.wish.doubtful.remove(&id).unwrap_or_default();
                if !doubtful.is_empty() {
                    self.confirm_after_look(id, doubtful);
                    Next::Doubtful
                } else if self.streaming.wish.turned.get(&id).is_some_and(|t| !t.is_empty()) {
                    self.wish_later(id)
                } else {
                    // A better copy was found but did not come: no «nothing
                    // better» for it.
                    let tell = !self.is_upgrade(id);
                    self.no_torrent(id, tell);
                    Next::NotFound
                }
            }
        }
    }

    /// A source gave part of an album: what came is imported, the rest
    /// goes on once the import took it ([`Self::album_goes_on`]).
    fn wish_partial(&mut self, id: WishlistId, offer: Offer, files: Vec<PathBuf>, missing: usize, error: SourceError) {
        let all = files.len() + missing;
        log::warn!("wishlist: {} from {:?}: {} of {all} tracks, the rest: {error}", offer.title, offer.source, files.len());
        let why = if error.is_refusal() {
            self.wish_turned_away(id, &offer, &error);
            StoredLine::Refusal { why: refusal_at(offer.source, &error, What::Rest, unix_now()) }
        } else {
            if self.streaming.wish.refusals.worked(offer.source) {
                self.save_backoff();
            }
            StoredLine::Absent { missing, source: offer.source }
        };
        // A better copy says only what it found and what came of it.
        if !self.is_upgrade(id) {
            let what = self.item_title(id);
            let line = StoredLine::Partial { have: files.len(), all, why: Box::new(why) }.encode();
            self.wish_line(id, what, line, None);
        }
        self.streaming.wish.partial.insert(id);
        self.wish_files(id, offer, files);
    }

    /// `offer`'s source turned the item's download away with `e`: noted
    /// for the item and the source (set aside when it keeps doing so), and
    /// the item's other offers of that source go (they would be refused too).
    fn wish_turned_away(&mut self, id: WishlistId, offer: &Offer, e: &SourceError) {
        let key = offer.source;
        self.streaming.wish.turned.entry(id).or_default().push((key, e.clone()));
        if let Some(list) = self.streaming.wish.cands.get_mut(&id) {
            let mut first = true;
            list.retain(|o| std::mem::take(&mut first) || o.source != key);
        }
        if let Some(until) = self.streaming.wish.refusals.refused(key, e, Instant::now()) {
            let left = until.saturating_duration_since(Instant::now());
            log::info!("wishlist: {key:?} keeps turning downloads away, set aside for {} min", left.as_secs() / 60);
            // «Находит, но не скачивает — пропускаю до 02:07», the time
            // told while it holds ([`Self::source_status`]).
            self.streaming.wish.fetch_down.entry(key).or_insert_with(|| e.clone());
            self.publish_sources();
        }
        self.save_backoff();
    }

    /// A download of `key` worked after it had been set aside: the items
    /// that wait for it are searched again now.
    fn wish_wake(&mut self, key: SourceKey) {
        let waiting: Vec<WishlistId> =
            self.streaming.wish.retry_only.iter().filter(|(_, keys)| keys.contains(&key)).map(|(id, _)| *id).collect();
        let now = Self::now();
        for id in waiting {
            self.set_item(id, |i| {
                if i.status == WishlistStatus::New && i.next_try_at.is_some_and(|t| t > now) {
                    i.next_try_at = Some(now);
                }
            });
        }
        self.wish_tick();
    }

    /// «Загрузки → История»: `offer`'s source turned the item away, and
    /// what came of it (`next`): the next source, or the choice in
    /// «Подтверди». A wait has its line from [`Self::wish_later`].
    fn refusal_line(&mut self, id: WishlistId, offer: &Offer, e: &SourceError, next: &Next) {
        let then = match next {
            Next::Offer(source) => StoredLine::NextOffer { source: *source },
            Next::Doubtful => StoredLine::DoubtfulPick,
            Next::Later(_) | Next::NotFound => return,
        };
        if self.is_upgrade(id) {
            return;
        }
        let why = StoredLine::Refusal { why: refusal_at(offer.source, e, self.item_what(id), unix_now()) };
        let line = StoredLine::Capitalised { line: Box::new(StoredLine::Joined { a: Box::new(why), b: Box::new(then) }) }.encode();
        let title = self.item_title(id);
        self.wish_line(id, title, line, None);
    }

    /// Every offer of the item was turned away (or a source could not be
    /// asked): it is searched again ([`plan_retry`]) [`LATER_TRIES`] times,
    /// then in a week. The item's note and its line in «История» say why
    /// and when which sources are asked.
    pub(super) fn wish_later(&mut self, id: WishlistId) -> Next {
        let turned = self.streaming.wish.turned.remove(&id).unwrap_or_default();
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return Next::NotFound };
        if matches!(item.status, WishlistStatus::Dismissed | WishlistStatus::Done) {
            return Next::NotFound;
        }
        // One reason per source: what it kept doing when it is set aside.
        let now = Instant::now();
        let mut seen: Vec<(SourceKey, SourceError, Option<Duration>)> = Vec::new();
        for (k, e) in turned {
            if seen.iter().any(|(s, ..)| *s == k) {
                continue;
            }
            let aside = self.streaming.wish.refusals.aside(k, now).map(|u| u - now);
            // A web source sitting out after a bot check is back when its
            // pause ends (a check names no wait of its own).
            let paused = self.streaming.wish.pauses.until(k, now).map(|u| u - now);
            let back = [e.wait(), aside, paused].into_iter().flatten().max();
            let why = match aside {
                Some(_) => self.streaming.wish.refusals.why(k).cloned().unwrap_or(e),
                None => e,
            };
            seen.push((k, why, back));
        }
        let partly = match item.scope {
            WishlistScope::Album => match self.album_files(&item) {
                (have, all) if have > 0 && have < all => Some((have, all)),
                _ => None,
            },
            WishlistScope::Track => None,
        };
        let loc = self.locale();
        let what = match (item.scope, partly) {
            (_, Some(_)) => What::Rest,
            (WishlistScope::Album, None) => What::Album,
            (WishlistScope::Track, None) => What::Track,
        };
        let why: Vec<Refusal> = seen.iter().map(|(k, e, _)| refusal_at(*k, e, what, unix_now())).collect();
        let n = {
            let n = self.streaming.wish.later.entry(id).or_default();
            *n += 1;
            *n
        };
        if n > LATER_TRIES {
            // Tried enough for now: the weekly search, in every source.
            self.streaming.wish.later.remove(&id);
            self.streaming.wish.retry_only.remove(&id);
            self.save_backoff();
            let copy = self.copy_quality(&item).is_some();
            self.no_torrent(id, false);
            // A better copy is looked for when its schedule says, quietly.
            if item.origin == WishlistOrigin::Upgrade {
                return Next::NotFound;
            }
            let line = StoredLine::Capitalised {
                line: Box::new(StoredLine::Joined {
                    a: Box::new(StoredLine::Reasons { why }),
                    b: Box::new(StoredLine::Week),
                }),
            }
            .encode();
            if !copy {
                self.set_item(id, |i| i.note = Some(line.clone()));
                self.publish_wishlist();
            }
            let title = self.item_title(id);
            self.wish_line(id, title, String::new(), Some(line));
            return Next::NotFound;
        }
        let now_ms = Self::now();
        let keys: Vec<SourceKey> = seen.iter().map(|(k, ..)| *k).collect();
        let asked = self.streaming.wish.asked.get(&id);
        let others: Vec<(SourceKey, Duration)> = self
            .download_sources()
            .iter()
            .map(|s| s.key())
            .filter(|k| !keys.contains(k))
            .filter_map(|k| {
                asked
                    .and_then(|a| a.get(&k))
                    .map(|t| (k, Duration::from_millis(now_ms.saturating_sub(*t).max(0) as u64)))
            })
            .collect();
        let backs: Vec<(SourceKey, Option<Duration>)> = seen.iter().map(|(k, _, b)| (*k, *b)).collect();
        let retry = plan_retry(n, &backs, &others);
        let at = now_ms + retry.wait.as_millis() as i64;
        self.streaming.wish.retry_only.insert(id, keys);
        self.save_backoff();
        let note = StoredLine::Later {
            have: partly,
            why,
            at: at_words(retry.wait),
            asked: retry.ask.clone(),
        }
        .encode();
        log::info!(
            "wishlist: {id} was turned away ({}), again in {} min",
            seen.iter().map(|(k, e, _)| refusal_at(*k, e, what, unix_now()).words_in(loc)).collect::<Vec<_>>().join(", "),
            retry.wait.as_secs() / 60
        );
        self.set_item(id, |i| {
            i.status = WishlistStatus::New;
            i.next_try_at = Some(at);
            i.note = Some(note.clone());
        });
        if item.origin != WishlistOrigin::Upgrade {
            let title = self.item_title(id);
            self.wish_line(id, title, note, None);
        }
        self.publish_wishlist();
        Next::Later(at)
    }

    /// «этот трек» or «этот альбом», as the item is.
    fn item_what(&self, id: WishlistId) -> What {
        match self.lib.get_wishlist_item(id).ok().flatten().map(|i| i.scope) {
            Some(WishlistScope::Album) => What::Album,
            _ => What::Track,
        }
    }

    /// The item's name for the lines: «Artist — Title».
    pub(super) fn item_title(&self, id: WishlistId) -> String {
        match self.lib.get_wishlist_item(id).ok().flatten() {
            Some(i) => match (&i.artist, &i.title) {
                (Some(a), Some(t)) => format!("{a} — {t}"),
                (_, Some(t)) => t.clone(),
                _ => status_in(self.locale()).track.to_owned(),
            },
            None => status_in(self.locale()).track.to_owned(),
        }
    }

    pub(super) fn no_torrent(&mut self, id: WishlistId, tell: bool) {
        if self.is_upgrade(id) {
            self.upgrade_none(id, tell);
            return;
        }
        let copy = self.lib.get_wishlist_item(id).ok().flatten().is_some_and(|i| self.copy_quality(&i).is_some());
        let note = if copy { WishNote::HasCopy } else { WishNote::NotFound };
        let Some(item) = self.set_item(id, |i| {
            i.status = WishlistStatus::NoTorrent;
            i.next_try_at = Some(Self::now() + RETRY_AFTER.as_millis() as i64);
            i.candidates_json = None;
            i.note = Some(note_code(note));
        }) else {
            return;
        };
        if tell && !copy && self.state.read().prefs.download_toasts {
            let loc = self.locale();
            let what = match (&item.artist, &item.title) {
                (Some(a), Some(t)) => format!("{a} — {t}"),
                (_, Some(t)) => t.clone(),
                _ => nikgob_core::i18n::status_in(loc).track.to_owned(),
            };
            let action = (item.track_id.is_some() && self.service(Service::Youtube).is_some()).then(|| {
                (
                    nikgob_core::i18n::downloads_in(loc).save_from_youtube.to_owned(),
                    Command::WishlistSaveFromYoutube(id),
                )
            });
            let text = format!("{}: {what}", nikgob_core::i18n::errors_in(loc).nothing_found_to_download);
            self.toast_err(text, action);
        }
        self.publish_wishlist();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::indexer::BoxFuture;
    use nikgob_core::model::{ArtistCredit, Codec, Download, DownloadStatus, SeedPolicy, Track};

    struct DummySource(SourceKey);

    impl Source for DummySource {
        fn key(&self) -> SourceKey {
            self.0
        }
        fn name(&self) -> &str {
            self.0.display_name()
        }
        fn search<'a>(&'a self, _: &'a Want) -> BoxFuture<'a, Result<Vec<Offer>, SourceError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn fetch<'a>(
            &'a self,
            _: &'a Offer,
            _: &'a Want,
            _: &'a Path,
            _: nikgob_core::source::Progress,
        ) -> BoxFuture<'a, Result<Fetched, SourceError>> {
            Box::pin(async { Err(SourceError::NothingToFetch) })
        }
    }

    fn test_worker(
        lib: nikgob_library::Library,
        prefs: v::Prefs,
    ) -> (Worker, crossbeam_channel::Receiver<crate::import::Internal>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(parking_lot::RwLock::new(v::ViewState {
            prefs: prefs.clone(),
            ..v::ViewState::default()
        }));
        let (in_tx, in_rx) = crossbeam_channel::unbounded();
        let w = Worker::new(
            crate::RuntimeConfig {
                library: lib,
                library_dir: dir.path().to_path_buf(),
                prefs,
                prefs_path: None,
                settings_path: None,
                import: None,
                streams: Vec::new(),
            },
            Box::new(crate::NullPlayback),
            state,
            Arc::new(|| {}),
            in_tx,
        );
        (w, in_rx, dir)
    }

    #[test]
    fn plan_search_defers_when_all_retry_only_sources_are_paused_without_fanout() {
        let now = Instant::now();
        let now_ms = 1_000_000_000_000i64;
        let mut pauses = backoff::Pauses::default();
        pauses.failed(SourceKey::Qobuz, &SourceError::RateLimited { retry_after: Some(Duration::from_secs(600)) }, now);
        pauses.failed(SourceKey::Junkyard, &SourceError::RateLimited { retry_after: Some(Duration::from_secs(1800)) }, now);

        let all = [
            SourceKey::Torrents,
            SourceKey::Khinsider,
            SourceKey::Bandcamp,
            SourceKey::Soulseek,
            SourceKey::Qobuz,
            SourceKey::Tidal,
            SourceKey::Squidify,
            SourceKey::Archive,
            SourceKey::Soundcloud,
            SourceKey::Junkyard,
        ];
        let only = [SourceKey::Qobuz, SourceKey::Junkyard];
        let asked = HashMap::from([(SourceKey::Torrents, now_ms)]);

        let plan = plan_search(&all, Some(&only), Some(&asked), &pauses, now, now_ms);
        match plan {
            SearchPlan::Defer { paused, wait } => {
                let keys: Vec<SourceKey> = paused.iter().map(|(k, _)| *k).collect();
                assert_eq!(keys, vec![SourceKey::Qobuz, SourceKey::Junkyard]);
                assert_eq!(wait, Duration::from_secs(600), "reschedules to soonest pause expiry");
            }
            other => panic!("expected Defer, got {other:?}"),
        }

        // Even with empty `asked` (e.g. after a restart), must NOT fan out to
        // the other 8 non-paused sources.
        let plan_empty_asked = plan_search(&all, Some(&only), None, &pauses, now, now_ms);
        match plan_empty_asked {
            SearchPlan::Defer { paused, wait } => {
                let keys: Vec<SourceKey> = paused.iter().map(|(k, _)| *k).collect();
                assert_eq!(keys, vec![SourceKey::Qobuz, SourceKey::Junkyard]);
                assert_eq!(wait, Duration::from_secs(600));
            }
            other => panic!("expected Defer without fanout, got {other:?}"),
        }
    }

    #[test]
    fn upgrade_item_with_paused_source_settles_to_no_torrent_and_respects_day_tries() {
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let track = lib
            .upsert_track(&Track::new("Feel Good Inc.", ArtistCredit::single("Gorillaz", None)))
            .unwrap();
        let mut mp3 = nikgob_core::model::Source::new(track.id, SourceKind::LocalFile, "/music/fg.mp3", Codec::Mp3);
        mp3.quality_score = 500;
        lib.add_source(&mp3).unwrap();
        lib.set_active_source(track.id).unwrap();

        let mut item = WishlistItem::new(WishlistStatus::Searching, Worker::now());
        item.origin = WishlistOrigin::Upgrade;
        item.track_id = Some(track.id);
        item.artist = Some("Gorillaz".into());
        item.title = Some("Feel Good Inc.".into());
        lib.put_wishlist_item(&item).unwrap();

        let prefs = v::Prefs {
            download_sources: vec![
                v::SourceSwitch { key: SourceKey::Tidal, on: true },
                v::SourceSwitch { key: SourceKey::Qobuz, on: true },
            ],
            ..v::Prefs::default()
        };
        let (mut w, _in_rx, _dir) = test_worker(lib.clone(), prefs);
        w.sources = vec![
            Arc::new(DummySource(SourceKey::Tidal)),
            Arc::new(DummySource(SourceKey::Qobuz)),
        ];
        let now = Instant::now();
        let paused_err = SourceError::RateLimited { retry_after: Some(Duration::from_secs(7200)) };
        w.streaming.wish.pauses.failed(SourceKey::Qobuz, &paused_err, now);

        let before = Worker::now();
        w.wish_msg(WishMsg::Searched {
            item: item.id,
            result: Ok(Vec::new()),
            answered: vec![SourceKey::Tidal],
            down: vec![(SourceKey::Qobuz, paused_err)],
            paused: vec![SourceKey::Qobuz],
            clean: false,
        });

        let stored = lib.get_wishlist_item(item.id).unwrap().unwrap();
        assert_eq!(stored.status, WishlistStatus::NoTorrent, "upgrade settles to NoTorrent instead of wish_later");
        assert!(stored.next_try_at.is_some_and(|at| at >= before + 6 * 86_400_000), "waits for upgrade_every");
        assert!(w.streaming.wish.later.get(&item.id).is_none());
        assert!(w.streaming.wish.retry_only.get(&item.id).is_none());
        assert!(w.streaming.wish.asked.get(&item.id).is_some_and(|m| m.contains_key(&SourceKey::Tidal)));

        // Upgrade items also respect DayTries.
        for attempt in 0..backoff::DAY_TRIES {
            w.set_item(item.id, |i| {
                i.status = WishlistStatus::New;
                i.next_try_at = None;
            });
            let fresh = lib.get_wishlist_item(item.id).unwrap().unwrap();
            assert!(w.wish_search_item(fresh), "attempt {attempt} within daily limit");
        }
        w.set_item(item.id, |i| {
            i.status = WishlistStatus::New;
            i.next_try_at = None;
        });
        let fresh = lib.get_wishlist_item(item.id).unwrap().unwrap();
        assert!(!w.wish_search_item(fresh), "blocked after DAY_TRIES");
        let capped = lib.get_wishlist_item(item.id).unwrap().unwrap();
        assert_eq!(capped.status, WishlistStatus::New);
        assert!(capped.next_try_at.is_some_and(|at| at > before + 23 * 3_600_000));
    }

    #[test]
    fn non_upgrade_settles_on_pre_paused_long_pause_but_retries_fresh_rate_limit() {
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let track1 = lib
            .upsert_track(&Track::new("Song One", ArtistCredit::single("Artist", None)))
            .unwrap();
        let track2 = lib
            .upsert_track(&Track::new("Song Two", ArtistCredit::single("Artist", None)))
            .unwrap();
        let mut item1 = WishlistItem::new(WishlistStatus::Searching, Worker::now());
        item1.origin = WishlistOrigin::Like;
        item1.track_id = Some(track1.id);
        item1.artist = Some("Artist".into());
        item1.title = Some("Song One".into());
        lib.put_wishlist_item(&item1).unwrap();

        let mut item2 = WishlistItem::new(WishlistStatus::Searching, Worker::now());
        item2.origin = WishlistOrigin::Like;
        item2.track_id = Some(track2.id);
        item2.artist = Some("Artist".into());
        item2.title = Some("Song Two".into());
        lib.put_wishlist_item(&item2).unwrap();

        let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
        let now = Instant::now();
        let long_err = SourceError::RateLimited { retry_after: Some(Duration::from_secs(3 * 3600)) };
        w.streaming.wish.pauses.failed(SourceKey::Qobuz, &long_err, now);

        // Pre-paused long pause + another source answered -> settles to NoTorrent.
        w.wish_msg(WishMsg::Searched {
            item: item1.id,
            result: Ok(Vec::new()),
            answered: vec![SourceKey::Tidal],
            down: vec![(SourceKey::Qobuz, long_err)],
            paused: vec![SourceKey::Qobuz],
            clean: false,
        });
        let s1 = lib.get_wishlist_item(item1.id).unwrap().unwrap();
        assert_eq!(s1.status, WishlistStatus::NoTorrent);
        assert!(w.streaming.wish.later.get(&item1.id).is_none());

        // Fresh rate limit on this attempt -> keeps wish_later.
        let fresh_err = SourceError::RateLimited { retry_after: Some(Duration::from_secs(120)) };
        w.wish_msg(WishMsg::Searched {
            item: item2.id,
            result: Ok(Vec::new()),
            answered: vec![SourceKey::Tidal],
            down: vec![(SourceKey::Bandcamp, fresh_err)],
            paused: Vec::new(),
            clean: false,
        });
        let s2 = lib.get_wishlist_item(item2.id).unwrap().unwrap();
        assert_eq!(s2.status, WishlistStatus::New);
        assert_eq!(w.streaming.wish.later.get(&item2.id), Some(&1));
        assert_eq!(w.streaming.wish.retry_only.get(&item2.id), Some(&vec![SourceKey::Bandcamp]));
    }

    #[test]
    fn repeated_nothing_to_fetch_pauses_source_across_searched_messages() {
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let track = lib
            .upsert_track(&Track::new("Track", ArtistCredit::single("Artist", None)))
            .unwrap();
        let mut item = WishlistItem::new(WishlistStatus::Searching, Worker::now());
        item.track_id = Some(track.id);
        item.artist = Some("Artist".into());
        item.title = Some("Track".into());
        lib.put_wishlist_item(&item).unwrap();

        let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
        for strike in 1..=nikgob_sources::http::STRIKES {
            w.set_item(item.id, |i| i.status = WishlistStatus::Searching);
            w.wish_msg(WishMsg::Searched {
                item: item.id,
                result: Ok(Vec::new()),
                answered: vec![SourceKey::Tidal],
                down: vec![(SourceKey::Tidal, SourceError::NothingToFetch)],
                paused: Vec::new(),
                clean: true,
            });
            let paused = w.streaming.wish.pauses.until(SourceKey::Tidal, Instant::now()).is_some();
            assert_eq!(paused, strike >= nikgob_sources::http::STRIKES, "strike {strike}");
        }
        assert_eq!(
            w.streaming.wish.pauses.error(SourceKey::Tidal, Instant::now()),
            Some(SourceError::NothingToFetch),
        );
    }

    #[test]
    fn paused_retry_only_sources_do_not_spawn_empty_search_or_burn_attempts() {
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let track = lib
            .upsert_track(&Track::new("Feel Good Inc.", ArtistCredit::single("Gorillaz", None)))
            .unwrap();
        let mut item = WishlistItem::new(WishlistStatus::New, Worker::now());
        item.track_id = Some(track.id);
        item.artist = Some("Gorillaz".into());
        item.title = Some("Feel Good Inc.".into());
        lib.put_wishlist_item(&item).unwrap();

        let prefs = v::Prefs {
            download_sources: vec![
                v::SourceSwitch { key: SourceKey::Qobuz, on: true },
                v::SourceSwitch { key: SourceKey::Junkyard, on: true },
            ],
            ..v::Prefs::default()
        };
        let (mut w, in_rx, _dir) = test_worker(lib.clone(), prefs);
        w.sources = vec![
            Arc::new(DummySource(SourceKey::Qobuz)),
            Arc::new(DummySource(SourceKey::Junkyard)),
        ];
        let now = Instant::now();
        w.streaming
            .wish
            .pauses
            .failed(SourceKey::Qobuz, &SourceError::RateLimited { retry_after: Some(Duration::from_secs(900)) }, now);
        w.streaming
            .wish
            .pauses
            .failed(SourceKey::Junkyard, &SourceError::RateLimited { retry_after: Some(Duration::from_secs(3600)) }, now);
        w.streaming
            .wish
            .retry_only
            .insert(item.id, vec![SourceKey::Qobuz, SourceKey::Junkyard]);
        w.streaming.wish.later.insert(item.id, 2);

        let before = Worker::now();
        let started = w.wish_search_item(item.clone());
        assert!(!started, "must not spawn an empty search task");
        assert!(in_rx.try_recv().is_err(), "no background search message produced");

        let stored = lib.get_wishlist_item(item.id).unwrap().unwrap();
        assert_eq!(stored.status, WishlistStatus::New, "must not transition to Searching");
        assert_eq!(stored.attempts, 0, "must not burn attempts");
        assert_eq!(w.streaming.wish.later.get(&item.id), Some(&2), "must not burn LATER_TRIES");
        assert_eq!(
            w.streaming.wish.retry_only.get(&item.id),
            Some(&vec![SourceKey::Qobuz, SourceKey::Junkyard]),
            "retry_only must be preserved"
        );
        let next = stored.next_try_at.expect("rescheduled to soonest pause expiry");
        assert!(next >= before + 890_000 && next <= before + 920_000, "next_try_at delta = {}", next - before);
        assert!(stored.note.is_some(), "note updated cleanly");
    }

    #[test]
    fn nothing_to_fetch_does_not_prevent_clean_miss() {
        assert!(search_is_clean(&[(SourceKey::Tidal, SourceError::NothingToFetch)], 2, 2));
        assert!(search_is_clean(&[(SourceKey::Tidal, SourceError::NothingToFetch)], 1, 1));
        assert!(search_is_clean(&[], 3, 3));
        assert!(
            !search_is_clean(
                &[
                    (SourceKey::Tidal, SourceError::NothingToFetch),
                    (SourceKey::Qobuz, SourceError::RateLimited { retry_after: None }),
                ],
                1,
                2
            ),
            "other down source still makes search unclean"
        );
        assert!(
            !search_is_clean(&[(SourceKey::Tidal, SourceError::NothingToFetch)], 1, 2),
            "unconfigured / unanswered source makes search unclean"
        );
        assert!(!search_is_clean(&[], 0, 0), "empty search is never a clean miss");
    }

    #[test]
    fn orphaned_downloading_item_with_done_torrent_and_no_local_file_is_reconciled() {
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let track = lib
            .upsert_track(&Track::new("Feel Good Inc.", ArtistCredit::single("Gorillaz, De La Soul", None)))
            .unwrap();
        let mut item = WishlistItem::new(WishlistStatus::Downloading, Worker::now() - 60_000);
        item.track_id = Some(track.id);
        item.artist = Some("Gorillaz, De La Soul".into());
        item.title = Some("Feel Good Inc.".into());
        lib.put_wishlist_item(&item).unwrap();

        let dl = Download {
            info_hash: "c20eff9d00000000000000000000000000000000".into(),
            magnet: None,
            torrent_file: None,
            selected_files: vec!["0".into()],
            status: DownloadStatus::Done,
            seed_policy: SeedPolicy::Standard,
            bytes_up: 0,
            bytes_down: 24_508_889,
            wishlist_id: Some(item.id),
            created_at: Worker::now() - 120_000,
            updated_at: Worker::now() - 60_000,
        };
        lib.put_download(&dl).unwrap();

        let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
        assert!(w.reconcile_orphaned_downloading(), "orphaned Downloading item must be reconciled");

        let reconciled = lib.get_wishlist_item(item.id).unwrap().unwrap();
        assert_eq!(reconciled.status, WishlistStatus::New, "freed from stuck Downloading state");
        assert_eq!(reconciled.next_try_at, None);

        let detached = lib.get_download(&dl.info_hash).unwrap().unwrap();
        assert_eq!(detached.status, DownloadStatus::Done, "download history row preserved");
        assert_eq!(detached.wishlist_id, None, "stale wishlist link detached");

        let miss_key = format!("{MISS_KEY}:t{}:{}", track.id, dl.info_hash);
        assert!(lib.cache_get(&miss_key).unwrap().is_some(), "dead torrent hash cached as miss");

        // Second pass is a no-op.
        assert!(!w.reconcile_orphaned_downloading());
    }

    #[test]
    fn orphaned_downloading_item_with_real_local_file_is_marked_done() {
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let track = lib
            .upsert_track(&Track::new("Clint Eastwood", ArtistCredit::single("Gorillaz", None)))
            .unwrap();
        let mut local = nikgob_core::model::Source::new(track.id, SourceKind::LocalFile, "/music/clint.flac", Codec::Flac);
        local.quality_score = score::CD_LOSSLESS;
        lib.add_source(&local).unwrap();
        lib.set_active_source(track.id).unwrap();

        let mut item = WishlistItem::new(WishlistStatus::Downloading, Worker::now() - 60_000);
        item.track_id = Some(track.id);
        item.artist = Some("Gorillaz".into());
        item.title = Some("Clint Eastwood".into());
        lib.put_wishlist_item(&item).unwrap();

        let dl = Download {
            info_hash: "deadbeef00000000000000000000000000000000".into(),
            magnet: None,
            torrent_file: None,
            selected_files: vec!["0".into()],
            status: DownloadStatus::Done,
            seed_policy: SeedPolicy::Standard,
            bytes_up: 0,
            bytes_down: 10_000_000,
            wishlist_id: Some(item.id),
            created_at: Worker::now() - 120_000,
            updated_at: Worker::now() - 60_000,
        };
        lib.put_download(&dl).unwrap();

        let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
        assert!(w.reconcile_orphaned_downloading());

        let reconciled = lib.get_wishlist_item(item.id).unwrap().unwrap();
        assert_eq!(reconciled.status, WishlistStatus::Done);
    }

    #[test]
    fn orphan_detector_protects_active_work_and_grace_window() {
        let active_dl = Download {
            info_hash: "aa".into(),
            magnet: None,
            torrent_file: None,
            selected_files: Vec::new(),
            status: DownloadStatus::Downloading,
            seed_policy: SeedPolicy::Standard,
            bytes_up: 0,
            bytes_down: 0,
            wishlist_id: None,
            created_at: 0,
            updated_at: 0,
        };
        let done_dl = Download { status: DownloadStatus::Done, ..active_dl.clone() };
        let live = HashSet::from(["aa".to_owned()]);

        assert!(!is_orphaned_downloading(&DownloadingActivity { has_run: true, downloads: &[done_dl.clone()], ..Default::default() }));
        assert!(!is_orphaned_downloading(&DownloadingActivity { importer_busy: true, downloads: &[done_dl.clone()], ..Default::default() }));
        assert!(!is_orphaned_downloading(&DownloadingActivity { has_import_job: true, downloads: &[done_dl.clone()], ..Default::default() }));
        assert!(
            !is_orphaned_downloading(&DownloadingActivity {
                live_torrent_hashes: Some(&live),
                downloads: &[active_dl.clone()],
                ..Default::default()
            }),
            "live torrent in client is not orphaned"
        );
        assert!(
            is_orphaned_downloading(&DownloadingActivity {
                live_torrent_hashes: Some(&HashSet::new()),
                downloads: &[active_dl],
                ..Default::default()
            }),
            "download row absent from running torrent client is orphaned"
        );
        assert!(
            !is_orphaned_downloading(&DownloadingActivity { age_ms: ORPHAN_NO_DOWNLOAD_GRACE_MS - 1, ..Default::default() }),
            "fresh Downloading row with no download row yet stays within grace window"
        );
        assert!(
            is_orphaned_downloading(&DownloadingActivity { age_ms: ORPHAN_NO_DOWNLOAD_GRACE_MS, ..Default::default() }),
            "stale Downloading row with no download row and no active work is orphaned"
        );
    }

    #[test]
    fn rejecting_non_upgrade_confirm_skips_same_offers_and_accepts_new_ones() {
        use nikgob_core::source::{Format, OfferScope};

        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let track = lib
            .upsert_track(&Track::new("Feel Good Inc.", ArtistCredit::single("Gorillaz", None)))
            .unwrap();
        let make_offer = |id: &str, title: &str| Offer {
            source: SourceKey::Soulseek,
            provider: "peer1".into(),
            id: id.into(),
            title: title.into(),
            artist: Some("Gorillaz".into()),
            track_title: Some("Feel Good Inc.".into()),
            album: None,
            duration_ms: None,
            isrc: None,
            scope: OfferScope::Track,
            format: Some(Format { codec: Codec::Mp3, bitrate_kbps: Some(192), bit_depth: None, sample_rate: None }),
            size_bytes: Some(5_000_000),
            seeders: Some(1),
            info_url: None,
            handle: String::new(),
        };
        let offer_a = make_offer("peer1\\a.mp3", "Gorillaz - Feel Good Inc. [MP3 192]");
        let offer_b = make_offer("peer2\\b.mp3", "Gorillaz - Feel Good Inc. [MP3 192 alt]");

        let mut item = WishlistItem::new(WishlistStatus::Confirm, Worker::now());
        item.origin = WishlistOrigin::Like;
        item.track_id = Some(track.id);
        item.artist = Some("Gorillaz".into());
        item.title = Some("Feel Good Inc.".into());
        item.candidates_json = serde_json::to_string(&vec![offer_a.clone()]).ok();
        lib.put_wishlist_item(&item).unwrap();

        let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
        w.publish_wishlist();
        let confirm_id = w.streaming.wish.confirm_ids[&item.id];

        // User clicks «Поискать позже» -> rejects offer_a.
        w.wish_confirm(confirm_id, None);
        let after_reject = lib.get_wishlist_item(item.id).unwrap().unwrap();
        assert_eq!(after_reject.status, WishlistStatus::NoTorrent);
        assert_eq!(after_reject.candidates_json, None);

        // Next search returning only offer_a must NOT re-enter Confirm.
        w.set_item(item.id, |i| i.status = WishlistStatus::Searching);
        w.wish_msg(WishMsg::Searched {
            item: item.id,
            result: Ok(vec![offer_a.clone()]),
            answered: vec![SourceKey::Soulseek],
            down: Vec::new(),
            paused: Vec::new(),
            clean: true,
        });
        assert_eq!(
            lib.get_wishlist_item(item.id).unwrap().unwrap().status,
            WishlistStatus::NoTorrent,
            "rejected offer must not loop back into Confirm"
        );

        // Next search returning offer_a + a genuinely new offer_b offers only offer_b.
        w.set_item(item.id, |i| i.status = WishlistStatus::Searching);
        w.wish_msg(WishMsg::Searched {
            item: item.id,
            result: Ok(vec![offer_a, offer_b.clone()]),
            answered: vec![SourceKey::Soulseek],
            down: Vec::new(),
            paused: Vec::new(),
            clean: true,
        });
        let stored = lib.get_wishlist_item(item.id).unwrap().unwrap();
        assert_eq!(stored.status, WishlistStatus::Confirm);
        let shown = offers_of_json(stored.candidates_json.as_deref().unwrap());
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].id, offer_b.id);
    }

    #[test]
    fn dismissed_track_upgrade_not_pulled_into_album_and_album_dismiss_clears_tracks() {
        use nikgob_core::model::Release;

        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let rel = lib
            .upsert_release(&Release::new("Вот мой альбом", ArtistCredit::single("Серега Пират", None)))
            .unwrap();
        let mut t1 = Track::new("Трек 1", ArtistCredit::single("Серега Пират", None));
        t1.release_id = Some(rel.id);
        let t1 = lib.upsert_track(&t1).unwrap();
        let mut t2 = Track::new("Трек 2", ArtistCredit::single("Серега Пират", None));
        t2.release_id = Some(rel.id);
        let t2 = lib.upsert_track(&t2).unwrap();
        for t in [&t1, &t2] {
            let mut src = nikgob_core::model::Source::new(t.id, SourceKind::LocalFile, format!("/m/{}.flac", t.id), Codec::Flac);
            src.quality_score = score::FAKE_LOSSLESS;
            lib.add_source(&src).unwrap();
            lib.set_active_source(t.id).unwrap();
        }

        // User already dismissed upgrading track 1 («Оставить как есть»).
        let mut dismissed_t1 = WishlistItem::new(WishlistStatus::Dismissed, Worker::now());
        dismissed_t1.scope = WishlistScope::Track;
        dismissed_t1.origin = WishlistOrigin::Upgrade;
        dismissed_t1.track_id = Some(t1.id);
        dismissed_t1.release_id = Some(rel.id);
        lib.put_wishlist_item(&dismissed_t1).unwrap();

        // Only track 2 remains eligible -> must create a Track upgrade for track 2,
        // NOT an Album upgrade pulling dismissed track 1 back in.
        let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
        let created = w.upgrade_new(v::UpgradeBar::Lossless).expect("track 2 candidate");
        assert_eq!(created.scope, WishlistScope::Track);
        assert_eq!(created.track_id, Some(t2.id));

        // Now suppose an album upgrade is dismissed while track 2 has a waiting track upgrade:
        // dismissing the album upgrade must also dismiss the child track upgrade.
        let mut album_item = WishlistItem::new(WishlistStatus::Confirm, Worker::now());
        album_item.scope = WishlistScope::Album;
        album_item.origin = WishlistOrigin::Upgrade;
        album_item.release_id = Some(rel.id);
        album_item.title = Some(rel.title.clone());
        lib.put_wishlist_item(&album_item).unwrap();

        w.set_item(created.id, |i| i.status = WishlistStatus::NoTorrent);
        assert!(w.upgrade_kept(album_item.id));
        assert_eq!(lib.get_wishlist_item(album_item.id).unwrap().unwrap().status, WishlistStatus::Dismissed);
        assert_eq!(
            lib.get_wishlist_item(created.id).unwrap().unwrap().status,
            WishlistStatus::Dismissed,
            "dismissing album upgrade must also dismiss waiting child track upgrades"
        );
    }

    #[test]
    fn repeated_non_improving_downloads_over_lossless_retire_background_upgrade() {
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let track = lib
            .upsert_track(&Track::new("прости я не знаю", ArtistCredit::single("Серега Пират", None)))
            .unwrap();
        let mut src = nikgob_core::model::Source::new(track.id, SourceKind::LocalFile, "/m/06.flac", Codec::Flac);
        src.quality_score = score::FAKE_LOSSLESS;
        lib.add_source(&src).unwrap();
        lib.set_active_source(track.id).unwrap();

        let mut item = WishlistItem::new(WishlistStatus::Downloading, Worker::now());
        item.origin = WishlistOrigin::Upgrade;
        item.track_id = Some(track.id);
        item.artist = Some("Серега Пират".into());
        item.title = Some("прости я не знаю".into());
        item.attempts = 3;
        lib.put_wishlist_item(&item).unwrap();

        let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
        let dup_q = QualityWords::Label { codec: Codec::Flac, bitrate_kbps: None, check: None };

        // 1st non-improving download: permanently records offer key and backs off exponentially.
        let before = Worker::now();
        w.streaming.wish.offer_keys.insert(item.id, "soulseek:peer1\\06.flac".into());
        w.streaming.wish.upgrade_dups.insert(item.id, dup_q.clone());
        w.upgrade_settle(&item);
        let after_first = lib.get_wishlist_item(item.id).unwrap().unwrap();
        assert_eq!(after_first.status, WishlistStatus::NoTorrent);
        assert!(
            after_first.next_try_at.is_some_and(|at| at >= before + 27 * 86_400_000),
            "attempts=3 backs off to 28 days"
        );
        let rejected_key = format!("{REJECTED_OFFER_KEY}:t{}:soulseek:peer1\\06.flac", track.id);
        assert!(lib.cache_get(&rejected_key).unwrap().is_some(), "non-improving offer remembered permanently");

        // 2nd non-improving download over existing lossless file: retires background upgrade.
        w.set_item(item.id, |i| i.status = WishlistStatus::Downloading);
        let item2 = lib.get_wishlist_item(item.id).unwrap().unwrap();
        w.streaming.wish.offer_keys.insert(item.id, "soulseek:peer2\\06.flac".into());
        w.streaming.wish.upgrade_dups.insert(item.id, dup_q);
        w.upgrade_settle(&item2);
        let retired = lib.get_wishlist_item(item.id).unwrap().unwrap();
        assert_eq!(retired.status, WishlistStatus::Dismissed);
        assert_eq!(retired.next_try_at, None);
    }
}
