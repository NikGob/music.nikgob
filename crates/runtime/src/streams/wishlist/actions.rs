use super::*;
use super::retry::offers_of_json;

impl Worker {
    // ------------------------------------------------------------- user actions

    fn select(&self, select: &v::WishlistSelect) -> Vec<WishlistItem> {
        let all = self.lib.list_wishlist().unwrap_or_default();
        let artist_of = |i: &WishlistItem| -> Option<nikgob_core::model::ArtistId> {
            let rel = i
                .release_id
                .or(i.track_id.and_then(|t| self.lib.get_track(t).ok().flatten()).and_then(|t| t.release_id));
            let from_release = rel
                .and_then(|r| self.lib.get_release(r).ok().flatten())
                .and_then(|r| r.artist_credit.0.first().and_then(|p| p.artist_id));
            from_release.or_else(|| {
                i.track_id
                    .and_then(|t| self.lib.get_track(t).ok().flatten())
                    .and_then(|t| t.artist_credit.0.first().and_then(|p| p.artist_id))
            })
        };
        all.into_iter()
            .filter(|i| match select {
                v::WishlistSelect::Items(ids) => ids.contains(&i.id),
                v::WishlistSelect::Album(r) => {
                    i.release_id == Some(*r)
                        || i.track_id
                            .and_then(|t| self.lib.get_track(t).ok().flatten())
                            .is_some_and(|t| t.release_id == Some(*r))
                }
                v::WishlistSelect::Artist(a) => artist_of(i) == Some(*a),
                v::WishlistSelect::AllWaiting => i.status == WishlistStatus::Waiting,
            })
            .collect()
    }

    pub(crate) fn wish_download(&mut self, select: &v::WishlistSelect) {
        if self.stream_only_downloads {
            let mut tracks = Vec::new();
            for item in self.select(select) {
                if matches!(item.status, WishlistStatus::Waiting | WishlistStatus::NoTorrent | WishlistStatus::Failed) {
                    tracks.extend(self.targets_of(&item));
                }
            }
            if !tracks.is_empty() {
                self.save_tracks_from_youtube_checked(&tracks);
            }
            return;
        }
        let mut n = 0;
        for item in self.select(select) {
            if matches!(item.status, WishlistStatus::Waiting | WishlistStatus::NoTorrent | WishlistStatus::Failed) {
                self.streaming.wish.requested.insert(item.id);
                self.set_item(item.id, |i| {
                    i.status = WishlistStatus::New;
                    i.next_try_at = None;
                });
                n += 1;
            }
        }
        if n > 0 {
            self.toast_info(nikgob_core::i18n::ErrorStrings::fmt_queued_for_download_in(self.locale(), n), None);
        }
        self.wish_tick();
        self.publish_wishlist();
    }

    /// «Не качать» on items, and a download of theirs the user cancelled
    /// (its torrent's or its import's «Отменить»): nothing of them is
    /// fetched on. What is on its way stops (its torrent with what it
    /// downloaded, a direct download's folder once it ends, an import
    /// taking back what it added). An item the user's own «Скачать» made
    /// leaves «Хочу скачать» altogether ([`cancel_drops`]); any other is
    /// turned down and can come back.
    pub(crate) fn wish_dismiss(&mut self, ids: &[WishlistId]) {
        let mut title = None;
        let mut n = 0;
        let mut dismissed: Vec<WishlistId> = Vec::new();
        let (mut tracks, mut albums): (Vec<TrackId>, Vec<ReleaseId>) = (Vec::new(), Vec::new());
        for &id in ids {
            let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { continue };
            let w = &mut self.streaming.wish;
            w.requested.remove(&id);
            w.cands.remove(&id);
            w.doubtful.remove(&id);
            w.probe.remove(&id);
            w.partial.remove(&id);
            w.turned.remove(&id);
            w.retry_only.remove(&id);
            w.later.remove(&id);
            w.asked.remove(&id);
            w.tries.forget(id);
            w.upgrade_dups.remove(&id);
            w.from.remove(&id);
            w.offer_keys.remove(&id);
            w.confirmed_fetch.remove(&id);
            w.live.lock().remove(&id);
            w.yt_queue.retain(|q| *q != id);
            self.streaming.save_after_resolve.retain(|_, v| *v != id);
            // A saved copy the importer is still taking goes with it.
            let saved: Vec<PathBuf> = self
                .streaming
                .wish
                .saving
                .iter()
                .filter(|(_, v)| *v == &id)
                .map(|(p, _)| p.clone())
                .collect();
            for p in saved {
                self.streaming.wish.saving.remove(&p);
                let _ = std::fs::remove_file(&p);
            }
            // A download of another source stops (a Soulseek peer is told);
            // its folder goes once it has.
            let stopped = self.stop_run(id);
            self.album_dismissed(id);
            // A torrent on its way goes with what it downloaded (a better
            // copy's always: it must never replace a file); a seeding one
            // of an item done stays.
            let on_its_way = matches!(item.status, WishlistStatus::Downloading | WishlistStatus::Searching | WishlistStatus::Confirm);
            // Its imports stop first; the torrent's files go only once they
            // took back what they added ([`Self::cancel_wish_torrent`]).
            if on_its_way {
                self.cancel_imports_of(id);
            }
            if item.origin == WishlistOrigin::Upgrade || on_its_way {
                self.cancel_wish_torrent(id);
            }
            self.wish_line_drop(id);
            n += 1;
            title.clone_from(&item.title);
            if cancel_drops(&item) {
                log::info!("wishlist: {} cancelled, it leaves «Хочу скачать»", item.title.as_deref().unwrap_or("?"));
                let _ = self.lib.delete_wishlist_item(id);
                self.streaming.wish.confirm_ids.remove(&id);
                if !stopped {
                    self.drop_direct(id);
                }
                match (item.scope, item.track_id, item.release_id) {
                    (WishlistScope::Track, Some(t), _) => tracks.push(t),
                    (WishlistScope::Album, _, Some(r)) => albums.push(r),
                    _ => {}
                }
                continue;
            }
            self.set_item(id, |i| {
                i.status = WishlistStatus::Dismissed;
                i.next_try_at = None;
                i.candidates_json = None;
            });
            dismissed.push(id);
        }
        if n > 0 {
            self.save_backoff();
            let loc = self.locale();
            let text = match (n, title) {
                (1, Some(t)) => nikgob_core::i18n::ErrorStrings::fmt_wont_download_one_in(loc, &t),
                (n, _) => nikgob_core::i18n::ErrorStrings::fmt_wont_download_in(loc, n),
            };
            // «Отменить» brings back what was turned down, or asks again
            // for what left.
            let undo = match (dismissed.is_empty(), tracks.is_empty(), albums.as_slice()) {
                (false, true, []) => Command::WishlistRestore(dismissed),
                (true, false, []) => Command::DownloadTracks(tracks),
                (true, true, [r]) => Command::DownloadRelease(*r),
                // Of several kinds: all of it at once.
                _ => Command::WishlistUndoDismiss { restore: dismissed, tracks, albums },
            };
            let act = self.undo_action(undo);
            self.toast_info(text, Some(act));
        }
        self.publish_wishlist();
    }

    /// `Command::WishlistUndoDismiss`: a «Не качать» of items of several
    /// kinds taken back at once.
    pub(crate) fn wish_undo_dismiss(&mut self, restore: &[WishlistId], tracks: &[TrackId], albums: &[ReleaseId]) {
        if self.stream_only_downloads {
            for &r in albums {
                self.save_release_from_youtube(r);
            }
            if !tracks.is_empty() {
                self.save_tracks_from_youtube_checked(tracks);
            }
            self.refresh_stream_page();
            return;
        }
        for &r in albums {
            let _ = self.wish_release_now(r);
        }
        for &t in tracks {
            let _ = self.wish_track_now(t, true);
        }
        self.wish_restore(restore);
        self.refresh_stream_page();
    }

    /// `Command::WishlistRestore`: dismissed items come back; an imported
    /// one waits for «скачать» again, the others start.
    pub(crate) fn wish_restore(&mut self, ids: &[WishlistId]) {
        for &id in ids {
            let restored = self.set_item(id, |i| {
                if i.status == WishlistStatus::Dismissed {
                    i.status = if i.origin == WishlistOrigin::Import {
                        WishlistStatus::Waiting
                    } else {
                        WishlistStatus::New
                    };
                    i.next_try_at = None;
                }
            });
            if restored.is_some_and(|item| item.status == WishlistStatus::New) {
                self.streaming.wish.requested.insert(id);
            }
        }
        self.publish_wishlist();
        self.wish_tick();
    }

    pub(crate) fn wish_retry(&mut self, id: WishlistId) {
        if self.stream_only_downloads {
            self.wish_save_from_youtube(id);
            return;
        }
        self.streaming.wish.later.remove(&id);
        self.streaming.wish.retry_only.remove(&id);
        self.streaming.wish.asked.remove(&id);
        // The user asks: the day's count starts over.
        self.streaming.wish.tries.forget(id);
        self.save_backoff();
        let item = self.set_item(id, |i| {
            if i.status != WishlistStatus::Dismissed {
                i.status = WishlistStatus::New;
                i.next_try_at = None;
            }
        });
        if item.as_ref().is_some_and(|i| i.status == WishlistStatus::New && i.origin != WishlistOrigin::Upgrade) {
            self.streaming.wish.requested.insert(id);
        }
        // A better copy the user asks for now is searched now, not at the
        // pace of the ones that look by themselves.
        if let Some(item) = item
            && item.origin == WishlistOrigin::Upgrade
            && item.status == WishlistStatus::New
            && self.import.is_some()
            && self.can_download()
            && self.wish_search_item(item)
        {
            self.streaming.wish.upgrade_runs.push(Self::now());
            self.save_backoff();
        }
        self.wish_tick();
        self.publish_wishlist();
    }

    /// Everything not found (or only saved from YouTube) is searched for
    /// again, in every source that is on now.
    pub(crate) fn wish_retry_all(&mut self, manual: bool) {
        if self.stream_only_downloads {
            let mut tracks = Vec::new();
            for status in [WishlistStatus::NoTorrent, WishlistStatus::Failed] {
                for item in self.lib.list_wishlist_by_status(status).unwrap_or_default() {
                    if item.origin != WishlistOrigin::Upgrade {
                        tracks.extend(self.targets_of(&item));
                    }
                }
            }
            if !tracks.is_empty() {
                self.save_tracks_from_youtube_checked(&tracks);
            }
            return;
        }
        let now = Self::now();
        let mut n = 0;
        for status in [WishlistStatus::NoTorrent, WishlistStatus::Failed] {
            for mut item in self.lib.list_wishlist_by_status(status).unwrap_or_default() {
                // Better copies keep their own schedule.
                if item.origin == WishlistOrigin::Upgrade {
                    continue;
                }
                item.status = WishlistStatus::New;
                item.next_try_at = None;
                item.updated_at = now;
                self.streaming.wish.later.remove(&item.id);
                self.streaming.wish.retry_only.remove(&item.id);
                self.streaming.wish.asked.remove(&item.id);
                self.streaming.wish.tries.forget(item.id);
                if manual {
                    self.streaming.wish.requested.insert(item.id);
                }
                self.put_item(&item);
                n += 1;
            }
        }
        // And what waits to be searched again after a source turned it away.
        for mut item in self.lib.list_wishlist_by_status(WishlistStatus::New).unwrap_or_default() {
            if item.origin != WishlistOrigin::Upgrade && item.next_try_at.is_some_and(|t| t > now) {
                self.streaming.wish.later.remove(&item.id);
                self.streaming.wish.retry_only.remove(&item.id);
                self.streaming.wish.asked.remove(&item.id);
                self.streaming.wish.tries.forget(item.id);
                item.next_try_at = None;
                item.updated_at = now;
                if manual {
                    self.streaming.wish.requested.insert(item.id);
                }
                self.put_item(&item);
                n += 1;
            }
        }
        if n > 0 {
            self.save_backoff();
            self.toast_work(nikgob_core::i18n::ErrorStrings::fmt_searching_again_in(self.locale(), n), None);
        }
        self.wish_tick();
        self.publish_wishlist();
    }

    /// "Подтверди" for a wishlist item: `Some(i)` downloads release `i`,
    /// `None` = none of them (searched again in a week).
    pub(crate) fn wish_confirm(&mut self, confirm: u64, option: Option<usize>) {
        let Some(id) = self
            .streaming
            .wish
            .confirm_ids
            .iter()
            .find(|(_, n)| **n == confirm)
            .map(|(id, _)| *id)
        else {
            return;
        };
        // A copy of an album that came: «Заменить» or «Оставить как есть».
        if self.album_better_answer(id, option) {
            return;
        }
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return };
        let offers = item.candidates_json.as_deref().map(offers_of_json).unwrap_or_default();
        match option.and_then(|i| offers.get(i).cloned()) {
            Some(c) => {
                self.set_item(id, |i| {
                    i.status = WishlistStatus::Searching;
                    i.candidates_json = None;
                });
                self.streaming.wish.cands.insert(id, vec![c.clone()]);
                self.streaming.wish.doubtful.remove(&id);
                self.streaming.wish.confirmed_fetch.insert(id);
                self.wish_fetch(id, c);
            }
            // A quality upgrade the user keeps: dismissed permanently.
            None if self.upgrade_kept(id) => {}
            // Non-upgrade «Подтверди» rejected («Поискать позже»): remember all
            // shown offers so the exact same choices are never re-offered later.
            None => {
                for offer in &offers {
                    self.note_rejected_offer(&item, offer);
                }
                self.set_item(id, |i| {
                    i.candidates_json = None;
                });
                if self.streaming.wish.turned.get(&id).is_some_and(|t| !t.is_empty()) {
                    self.wish_later(id);
                } else {
                    self.no_torrent(id, false);
                }
            }
        }
        self.publish_wishlist();
    }

    fn ensure_track_wish_for_youtube(&mut self, track: TrackId) -> Option<WishlistId> {
        let existing = self.lib.wishlist_for_track(track).unwrap_or_default();
        if let Some(item) = existing
            .iter()
            .find(|i| i.scope == WishlistScope::Track && i.origin != WishlistOrigin::Upgrade && i.status != WishlistStatus::Done)
        {
            return Some(item.id);
        }
        let mut item = self.item_for(Some(track), None)?;
        item.scope = WishlistScope::Track;
        item.origin = WishlistOrigin::Manual;
        item.status = WishlistStatus::Waiting;
        self.put_item(&item);
        Some(item.id)
    }

    /// Tracks of `release` that lack any local file (neither real nor a
    /// temporary stream copy). When `respect_partial` is true on a partial
    /// album, prefers the user's missing tracks of that album.
    fn release_tracks_for_youtube(&self, release: ReleaseId, respect_partial: bool) -> Vec<TrackId> {
        if respect_partial {
            let listing = self.lib.release_listing(release).ok().flatten();
            let rules = self.album_rules();
            if let Some((l, plan)) = listing.as_ref().map(|l| (l, l.plan(rules))).filter(|(_, plan)| plan.split) {
                let mine: Vec<TrackId> = l
                    .tracks()
                    .filter(|t| !t.is_downloaded() && plan.mine.contains(&t.id))
                    .map(|t| t.id)
                    .collect();
                if !mine.is_empty() {
                    return mine;
                }
            }
        }
        self.lib
            .tracks_of_release_all(release)
            .unwrap_or_default()
            .into_iter()
            .filter(|t| !t.is_downloaded())
            .map(|t| t.id)
            .collect()
    }

    /// Transitions a pending YouTube-save wishlist item out of `Searching`/`Waiting`
    /// when YouTube resolution could not complete (rate limit, missing track, or
    /// service disabled), so it never wedges in `Searching`.
    pub(crate) fn fail_youtube_save_resolve(&mut self, id: WishlistId, reason: Option<String>, toast: bool) {
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return };
        if matches!(item.status, WishlistStatus::Searching | WishlistStatus::Waiting) {
            if self.stream_only_downloads {
                self.set_item(id, |i| {
                    i.status = WishlistStatus::Failed;
                    i.next_try_at = None;
                    i.note = Some(note_code(WishNote::SaveFailed));
                });
                let what = self.item_title(id);
                let err = reason
                    .clone()
                    .unwrap_or_else(|| nikgob_core::i18n::errors_in(self.locale()).not_found_on_youtube.to_owned());
                self.wish_line(id, what, StoredLine::SavingFromYoutube.encode(), Some(err));
            } else {
                self.set_item(id, |i| {
                    i.status = WishlistStatus::NoTorrent;
                    i.next_try_at = Some(Self::now() + RETRY_AFTER.as_millis() as i64);
                    i.note = Some(note_code(WishNote::SaveFailed));
                });
            }
            self.publish_wishlist();
        }
        if toast {
            let msg = reason
                .unwrap_or_else(|| nikgob_core::i18n::errors_in(self.locale()).not_found_on_youtube.to_owned());
            self.toast_err(msg, None);
        }
    }

    fn start_track_youtube_save(
        &mut self,
        id: WishlistId,
        track: TrackId,
        yt: Arc<dyn nikgob_core::streaming::StreamService>,
        limit: Option<Arc<tokio::sync::Semaphore>>,
        toast_each: bool,
    ) -> YoutubeSaveStart {
        if self.streaming.wish.runs.runs(id)
            && self.streaming.wish.from.get(&id).is_some_and(|f| f == "YouTube")
        {
            return YoutubeSaveStart::Downloading;
        }
        if self.streaming.save_after_resolve.get(&track) == Some(&id) {
            if self.is_resolving_on(track, Service::Youtube) || self.is_retrying_on(track, Service::Youtube) {
                return YoutubeSaveStart::Resolving;
            }
            self.streaming.save_after_resolve.remove(&track);
        }
        let source = self
            .lib
            .sources_of_track(track)
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.kind == SourceKind::Youtube && s.available && s.trashed_at.is_none())
            .max_by_key(|s| s.quality_score);
        let Some(source) = source else {
            let item = self.lib.get_wishlist_item(id).ok().flatten();
            let just_resolved = item.as_ref().is_some_and(|i| {
                i.status == WishlistStatus::Searching && i.note.as_deref() == Some(WishNote::SavingYoutube.code())
            });
            if !just_resolved && self.can_resolve(track) && self.begin_resolve(track) {
                self.set_item(id, |i| {
                    i.status = WishlistStatus::Searching;
                    i.note = Some(note_code(WishNote::SavingYoutube));
                });
                self.streaming.save_after_resolve.insert(track, id);
                if toast_each {
                    self.toast_work(nikgob_core::i18n::errors_in(self.locale()).finding_on_youtube, None);
                }
                return YoutubeSaveStart::Resolving;
            }
            if self.streaming.save_after_resolve.get(&track) == Some(&id) {
                self.streaming.save_after_resolve.remove(&track);
            }
            if item.as_ref().is_some_and(|i| matches!(i.status, WishlistStatus::Searching | WishlistStatus::Waiting)) {
                if self.stream_only_downloads {
                    self.set_item(id, |i| {
                        i.status = WishlistStatus::Failed;
                        i.next_try_at = None;
                        i.note = Some(note_code(WishNote::SaveFailed));
                    });
                    let what = self.item_title(id);
                    let err = nikgob_core::i18n::errors_in(self.locale()).not_found_on_youtube.to_owned();
                    self.wish_line(id, what, StoredLine::SavingFromYoutube.encode(), Some(err));
                } else {
                    self.set_item(id, |i| {
                        i.status = WishlistStatus::NoTorrent;
                        i.next_try_at = Some(Self::now() + RETRY_AFTER.as_millis() as i64);
                        i.note = Some(note_code(WishNote::SaveFailed));
                    });
                }
            }
            if toast_each {
                self.toast_err(nikgob_core::i18n::errors_in(self.locale()).not_found_on_youtube, None);
            }
            return YoutubeSaveStart::NotFound;
        };
        self.streaming.wish.later.remove(&id);
        self.streaming.wish.retry_only.remove(&id);
        self.set_item(id, |i| {
            i.status = WishlistStatus::Downloading;
            i.note = Some(note_code(WishNote::SavingYoutube));
        });
        let dir = self.save_dir();
        let run = self.streaming.wish.runs.reserve();
        let task = self.streaming.spawn(async move {
            let _permit = match limit {
                Some(sem) => sem.acquire_owned().await.ok(),
                None => None,
            };
            let result = yt.save_audio(&source.locator, &dir).await;
            Msg::Wish(WishMsg::Saved { item: id, track, run, quiet: false, result })
        });
        self.streaming.wish.from.insert(id, "YouTube".into());
        let title = self.item_title(id);
        self.streaming.wish.runs.start(id, run, title, "YouTube".into(), None, None, Some(task));
        YoutubeSaveStart::Downloading
    }

    fn save_tracks_from_youtube(
        &mut self,
        tracks: &[TrackId],
        yt: Arc<dyn nikgob_core::streaming::StreamService>,
        announce: bool,
    ) -> bool {
        let mut seen = HashSet::new();
        let targets: Vec<TrackId> = tracks
            .iter()
            .copied()
            .filter(|t| seen.insert(*t))
            .filter(|t| !self.lib.get_track_row(*t).ok().flatten().is_some_and(|r| r.is_downloaded()))
            .collect();
        if targets.is_empty() {
            if announce {
                self.toast_info(nikgob_core::i18n::errors_in(self.locale()).everything_downloaded, None);
            }
            return false;
        }
        if targets.len() == 1 {
            let track = targets[0];
            let Some(wid) = self.ensure_track_wish_for_youtube(track) else { return false };
            let res = self.start_track_youtube_save(wid, track, yt, None, announce);
            if announce && res == YoutubeSaveStart::Downloading {
                let loc = self.locale();
                let open = nikgob_core::i18n::common_in(loc).open;
                self.toast_open(
                    v::ToastKind::Info,
                    nikgob_core::i18n::downloads_in(loc).save_from_youtube,
                    open,
                    v::Link::Route(v::Route::Downloads(v::DownloadsTab::Active)),
                );
            }
            self.publish_wishlist();
            self.publish_running();
            return res != YoutubeSaveStart::NotFound;
        }
        let limit = Arc::new(tokio::sync::Semaphore::new(4));
        let (mut started, mut resolving) = (0usize, 0usize);
        for track in targets {
            let Some(wid) = self.ensure_track_wish_for_youtube(track) else { continue };
            match self.start_track_youtube_save(wid, track, yt.clone(), Some(limit.clone()), false) {
                YoutubeSaveStart::Downloading => started += 1,
                YoutubeSaveStart::Resolving => resolving += 1,
                YoutubeSaveStart::NotFound => {}
            }
        }
        self.publish_wishlist();
        self.publish_running();
        let total = started + resolving;
        if announce {
            let loc = self.locale();
            let err = nikgob_core::i18n::errors_in(loc);
            if total == 0 {
                self.toast_err(err.not_found_on_youtube, None);
            } else if started == 0 {
                self.toast_work(err.finding_on_youtube, None);
            } else {
                let open = nikgob_core::i18n::common_in(loc).open;
                let text = format!(
                    "{}: {}",
                    nikgob_core::i18n::downloads_in(loc).save_from_youtube,
                    nikgob_core::i18n::tracks_count_in(loc, total as u64)
                );
                self.toast_open(
                    v::ToastKind::Info,
                    text,
                    open,
                    v::Link::Route(v::Route::Downloads(v::DownloadsTab::Active)),
                );
            }
        }
        total > 0
    }

    pub(super) fn save_tracks_from_youtube_checked(&mut self, tracks: &[TrackId]) {
        if self.effective_offline() {
            self.toast_err(nikgob_core::i18n::update_in(self.locale()).offline, None);
            return;
        }
        let err = nikgob_core::i18n::errors_in(self.locale());
        let Some(yt) = self.service(Service::Youtube) else {
            self.toast_err(err.youtube_disabled, None);
            return;
        };
        self.save_tracks_from_youtube(tracks, yt, true);
    }

    pub(super) fn save_tracks_from_youtube_auto(&mut self, tracks: &[TrackId]) -> bool {
        if self.effective_offline() {
            return false;
        }
        let Some(yt) = self.service(Service::Youtube) else {
            return false;
        };
        self.save_tracks_from_youtube(tracks, yt, false)
    }

    pub(super) fn save_release_from_youtube_auto(&mut self, release: ReleaseId) -> bool {
        if self.effective_offline() {
            return false;
        }
        let Some(yt) = self.service(Service::Youtube) else {
            return false;
        };
        let tracks = self.release_tracks_for_youtube(release, true);
        if tracks.is_empty() {
            return false;
        }
        let started = self.save_tracks_from_youtube(&tracks, yt, false);
        if started {
            self.refresh_stream_page();
        }
        started
    }

    pub(super) fn save_whole_release_from_youtube(&mut self, release: ReleaseId) {
        if self.effective_offline() {
            self.toast_err(nikgob_core::i18n::update_in(self.locale()).offline, None);
            return;
        }
        let err = nikgob_core::i18n::errors_in(self.locale());
        let Some(yt) = self.service(Service::Youtube) else {
            self.toast_err(err.youtube_disabled, None);
            return;
        };
        let tracks = self.release_tracks_for_youtube(release, false);
        if tracks.is_empty() {
            self.toast_info(err.everything_downloaded, None);
            return;
        }
        self.save_tracks_from_youtube(&tracks, yt, true);
    }

    pub(crate) fn wish_save_from_youtube(&mut self, id: WishlistId) {
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return };
        let err = nikgob_core::i18n::errors_in(self.locale());
        let Some(yt) = self.service(Service::Youtube) else {
            if item.status == WishlistStatus::Searching
                && item.note.as_deref() == Some(WishNote::SavingYoutube.code())
            {
                self.fail_youtube_save_resolve(id, Some(err.youtube_disabled.to_owned()), false);
            }
            self.toast_err(err.youtube_disabled, None);
            return;
        };
        if item.scope == WishlistScope::Album {
            let release = nikgob_import::wished_release(&self.lib, &item)
                .ok()
                .flatten()
                .map(|r| r.id)
                .or(item.release_id);
            let Some(release) = release else {
                self.toast_err(err.not_found_on_youtube, None);
                return;
            };
            let tracks = self.release_tracks_for_youtube(release, false);
            if tracks.is_empty() {
                self.toast_info(err.everything_downloaded, None);
                return;
            }
            if self.can_download()
                && !self.stream_only_downloads
                && matches!(item.status, WishlistStatus::New | WishlistStatus::Searching | WishlistStatus::Waiting | WishlistStatus::Failed)
            {
                self.set_item(id, |i| {
                    i.status = WishlistStatus::NoTorrent;
                    i.next_try_at = Some(Self::now() + RETRY_AFTER.as_millis() as i64);
                    i.note = Some(note_code(WishNote::HasCopy));
                });
            }
            self.save_tracks_from_youtube(&tracks, yt, true);
            return;
        }
        let Some(track) = item.track_id else {
            self.toast_err(err.youtube_save_tracks_only, None);
            return;
        };
        if self.lib.get_track_row(track).ok().flatten().is_some_and(|r| r.is_downloaded()) {
            self.toast_info(err.everything_downloaded, None);
            return;
        }
        self.start_track_youtube_save(id, track, yt, None, true);
        self.publish_wishlist();
        self.publish_running();
    }

    pub(crate) fn save_track_from_youtube(&mut self, track: TrackId) {
        self.save_tracks_from_youtube_checked(&[track]);
    }

    pub(crate) fn save_release_from_youtube(&mut self, release: ReleaseId) {
        if self.effective_offline() {
            self.toast_err(nikgob_core::i18n::update_in(self.locale()).offline, None);
            return;
        }
        let err = nikgob_core::i18n::errors_in(self.locale());
        let Some(yt) = self.service(Service::Youtube) else {
            self.toast_err(err.youtube_disabled, None);
            return;
        };
        let tracks = self.release_tracks_for_youtube(release, true);
        if tracks.is_empty() {
            self.toast_info(err.everything_downloaded, None);
            return;
        }
        self.save_tracks_from_youtube(&tracks, yt, true);
        self.refresh_stream_page();
    }

    pub(crate) fn save_stream_from_youtube(&mut self, remotes: &[nikgob_core::streaming::RemoteId]) {
        if self.effective_offline() {
            self.toast_err(nikgob_core::i18n::update_in(self.locale()).offline, None);
            return;
        }
        let err = nikgob_core::i18n::errors_in(self.locale());
        let Some(yt) = self.service(Service::Youtube) else {
            self.toast_err(err.youtube_disabled, None);
            return;
        };
        let known: Vec<nikgob_core::streaming::StreamTrack> = remotes
            .iter()
            .filter_map(|r| self.streaming.known.get(r).cloned())
            .collect();
        if known.is_empty() {
            self.toast_err(err.stream_track_stale, None);
            return;
        }
        let ids = self.upsert_streams(&known);
        self.save_tracks_from_youtube(&ids, yt, true);
        self.refresh_stream_page();
    }

    pub(super) fn wish_saved(&mut self, id: WishlistId, track: TrackId, run: u64, quiet: bool, result: Result<PathBuf, StreamError>) {
        // Stopped (✕, «Не качать») or started again since: what it saved
        // goes, the item stays as it is now.
        if !self.streaming.wish.runs.is_current(id, run) {
            log::info!("wishlist: a save from YouTube of {id} came after it was stopped, dropped");
            if let Ok(path) = result {
                let _ = std::fs::remove_file(path);
            }
            return;
        }
        self.streaming.wish.runs.end(id);
        match result {
            Ok(path) => {
                let targets = ImportTargets {
                    tracks: vec![track],
                    force: true,
                    wishlist: Some(id),
                    ..ImportTargets::default()
                };
                let title = if self.stream_only_downloads {
                    self.item_title(id)
                } else {
                    StoredLine::SavingFromYoutube.encode()
                };
                if self.import_for(vec![path.clone()], title, SourceOrigin::Stream, targets) {
                    self.streaming.wish.saving.insert(path, id);
                } else {
                    // The import did not take it: the copy goes.
                    let _ = std::fs::remove_file(&path);
                    if self.stream_only_downloads {
                        self.set_item(id, |i| {
                            i.status = WishlistStatus::Failed;
                            i.next_try_at = None;
                            i.note = Some(note_code(WishNote::SaveFailed));
                        });
                        let what = self.item_title(id);
                        let err = nikgob_core::i18n::errors_in(self.locale()).import_unavailable.to_owned();
                        self.wish_line(id, what, StoredLine::SavingFromYoutube.encode(), Some(err));
                    } else {
                        self.set_item(id, |i| {
                            i.status = WishlistStatus::NoTorrent;
                            i.next_try_at = Some(Self::now() + RETRY_AFTER.as_millis() as i64);
                            i.note = Some(note_code(if quiet { WishNote::NotFound } else { WishNote::SaveFailed }));
                        });
                    }
                    self.publish_wishlist();
                }
            }
            Err(e) => {
                log::warn!("saving from YouTube: {e}");
                if self.stream_only_downloads {
                    let loc = self.locale();
                    let msg = nikgob_core::i18n::ErrorStrings::youtube_save_failed_in(loc, &super::super::error_text_in(&e, loc));
                    if !quiet {
                        self.toast_err(msg.clone(), None);
                    }
                    let what = self.item_title(id);
                    self.wish_line(id, what, StoredLine::SavingFromYoutube.encode(), Some(msg));
                    self.set_item(id, |i| {
                        i.status = WishlistStatus::Failed;
                        i.next_try_at = None;
                        i.note = Some(note_code(WishNote::SaveFailed));
                    });
                    self.publish_wishlist();
                    return;
                }
                // A save the fallback started by itself is quiet: no toast,
                // and the item just stays «не нашёл» as it would have been.
                if quiet {
                    self.set_item(id, |i| {
                        i.status = WishlistStatus::NoTorrent;
                        i.next_try_at = Some(Self::now() + RETRY_AFTER.as_millis() as i64);
                        i.note = Some(note_code(WishNote::NotFound));
                    });
                } else {
                    let loc = self.locale();
                    let msg = nikgob_core::i18n::ErrorStrings::youtube_save_failed_in(loc, &super::super::error_text_in(&e, loc));
                    self.toast_err(msg, None);
                    self.set_item(id, |i| {
                        i.status = WishlistStatus::NoTorrent;
                        i.next_try_at = Some(Self::now() + RETRY_AFTER.as_millis() as i64);
                        i.note = Some(note_code(WishNote::SaveFailed));
                    });
                }
                self.publish_wishlist();
            }
        }
        // A slot freed: the next queued fallback save may start.
        if !self.stream_only_downloads {
            self.yt_fallback_next();
        }
    }

    pub(crate) fn wish_attach(&mut self, id: WishlistId, what: v::WishlistAttach) {
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return };
        let tracks = self.targets_of(&item).len();
        let loc = self.locale();
        let note = match &what {
            v::WishlistAttach::TorrentFile(_) | v::WishlistAttach::Magnet(_) => note_code(WishNote::OwnTorrent),
            v::WishlistAttach::Files(_) | v::WishlistAttach::Folder(_) => note_code(WishNote::OwnFile),
        };
        let started = match what {
            v::WishlistAttach::Files(paths) => {
                let force = paths.len() == 1 && item.scope == WishlistScope::Track && tracks == 1;
                let targets = self.item_targets(&item, force);
                self.import_for(paths, StoredLine::ImportForWishlist.encode(), SourceOrigin::Inbox, targets)
            }
            v::WishlistAttach::Folder(dir) => {
                let targets = self.item_targets(&item, false);
                self.import_for(vec![dir], StoredLine::ImportForWishlist.encode(), SourceOrigin::Inbox, targets)
            }
            v::WishlistAttach::TorrentFile(_) | v::WishlistAttach::Magnet(_) if self.stream_only_downloads => false,
            v::WishlistAttach::TorrentFile(path) => match std::fs::read(&path) {
                Ok(bytes) => {
                    self.add_payload_for(TorrentPayload::TorrentFile(bytes), None, None, Some(id));
                    true
                }
                Err(e) => {
                    log::warn!("{}: {e}", path.display());
                    self.toast_err(nikgob_core::i18n::errors_in(loc).could_not_read_torrent, None);
                    false
                }
            },
            v::WishlistAttach::Magnet(m) => {
                let m = m.trim().to_owned();
                if m.starts_with("magnet:") {
                    self.add_payload_for(TorrentPayload::Magnet(m.clone()), None, Some(m), Some(id));
                    true
                } else {
                    self.toast_err(nikgob_core::i18n::errors_in(loc).not_a_magnet, None);
                    false
                }
            }
        };
        if started {
            self.set_item(id, |i| {
                i.status = WishlistStatus::Downloading;
                i.note = Some(note);
            });
            self.publish_wishlist();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum YoutubeSaveStart {
    Downloading,
    Resolving,
    NotFound,
}

#[cfg(test)]
mod youtube_save_tests {
    use super::*;
    use nikgob_core::streaming::{FakeService, StreamService};

    fn rig(
        lib: &nikgob_library::Library,
        streams: Vec<Arc<dyn StreamService>>,
        dir: &Path,
    ) -> (crate::Runtime, crate::ImportConfig) {
        let cfg = crate::ImportConfig::with_root(dir);
        for d in [&cfg.library_dir, &cfg.inbox_dir, &cfg.downloads_dir, &cfg.trash_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        let rt = crate::Runtime::start(
            crate::RuntimeConfig {
                library: lib.clone(),
                streams,
                library_dir: cfg.library_dir.clone(),
                prefs: v::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: Some(crate::ImportSetup {
                    config: cfg.clone(),
                    metadata: None,
                    watch_inbox: false,
                    torrent_state_dir: dir.join("torrent-state"),
                    torrent_offline: true,
                    models_dir: None,
                }),
            },
            Box::new(crate::NullPlayback),
            Arc::new(|| {}),
        );
        (rt, cfg)
    }

    fn wait_until(what: &str, f: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_state(rt: &crate::Runtime, what: &str, f: impl Fn(&v::ViewState) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            {
                let s = rt.state();
                if f(&s) {
                    return;
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn wish_save_from_youtube_saves_all_missing_tracks_of_album_item() {
        let dir = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let yt = FakeService::youtube().logged_out();
        let tracks: Vec<TrackId> = ["yt-gruppa-1", "yt-gruppa-2"]
            .iter()
            .map(|id| {
                let t = yt.tracks().into_iter().find(|t| t.id.id == *id).unwrap();
                lib.upsert_stream_track(&t).unwrap()
            })
            .collect();
        let release = lib.get_track(tracks[0]).unwrap().unwrap().release_id.unwrap();
        assert_eq!(lib.get_track(tracks[1]).unwrap().unwrap().release_id, Some(release));

        let mut album_wish = WishlistItem::new(WishlistStatus::New, nikgob_library::now_ms());
        album_wish.scope = WishlistScope::Album;
        album_wish.origin = WishlistOrigin::Manual;
        album_wish.release_id = Some(release);
        album_wish.title = Some("Группа крови".into());
        album_wish.artist = Some("Кино".into());
        lib.put_wishlist_item(&album_wish).unwrap();

        let (rt, _cfg) = rig(&lib, vec![Arc::new(yt)], dir.path());
        rt.send(Command::LoadWishlist);
        wait_state(&rt, "album row savable from YouTube", |s| {
            s.downloads
                .wishlist
                .items
                .iter()
                .any(|r| r.id == album_wish.id && r.can_save_from_youtube && !r.has_copy)
        });

        rt.send(Command::WishlistSaveFromYoutube(album_wish.id));
        wait_until("both album tracks saved locally from YouTube", || {
            tracks.iter().all(|&t| {
                lib.active_source(t)
                    .unwrap()
                    .is_some_and(|s| s.kind.is_local() && s.quality_score == score::SAVED_STREAM)
            })
        });
        wait_state(&rt, "album row marked done after all tracks saved without download sources", |s| {
            s.downloads
                .wishlist
                .items
                .iter()
                .any(|r| r.id == album_wish.id && r.status == WishlistStatus::Done && !r.has_copy)
        });
    }

    #[test]
    fn save_track_and_release_from_youtube_work_directly_and_resolve_on_the_fly() {
        let dir = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let yt = FakeService::youtube().logged_out();
        let sp = FakeService::spotify().logged_out();

        // Single track with an existing YouTube source: one-tap save.
        let single_yt = yt.tracks().into_iter().find(|t| t.id.id == "yt-michi-1").unwrap();
        let single_id = lib.upsert_stream_track(&single_yt).unwrap();

        // Spotify-only album tracks (no YouTube source yet): resolved on YouTube on the fly.
        let sp_tracks: Vec<TrackId> = ["sp-discovery-1", "sp-discovery-2"]
            .iter()
            .map(|id| {
                let t = sp.tracks().into_iter().find(|t| t.id.id == *id).unwrap();
                lib.upsert_stream_track(&t).unwrap()
            })
            .collect();
        let sp_release = lib.get_track(sp_tracks[0]).unwrap().unwrap().release_id.unwrap();

        let (rt, _cfg) = rig(&lib, vec![Arc::new(yt), Arc::new(sp)], dir.path());

        rt.send(Command::SaveTrackFromYoutube(single_id));
        wait_until("direct single track saved from YouTube", || {
            lib.active_source(single_id)
                .unwrap()
                .is_some_and(|s| s.kind.is_local() && s.quality_score == score::SAVED_STREAM)
        });
        assert!(!lib.wishlist_for_track(single_id).unwrap().is_empty());

        rt.send(Command::SaveReleaseFromYoutube(sp_release));
        wait_until("resolved Spotify album tracks saved from YouTube", || {
            sp_tracks.iter().all(|&t| {
                lib.active_source(t)
                    .unwrap()
                    .is_some_and(|s| s.kind.is_local() && s.quality_score == score::SAVED_STREAM)
            })
        });
    }

    #[test]
    fn stream_only_downloads_routes_commands_to_youtube_and_cleans_stale_flac_wishes() {
        let dir = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let yt = FakeService::youtube().logged_out();
        let sp = FakeService::spotify().logged_out();

        // Pre-populate stale FLAC / Upgrade wishlist rows as an upgraded Android install would have.
        let mut stale_flac = WishlistItem::new(WishlistStatus::New, nikgob_library::now_ms());
        stale_flac.origin = WishlistOrigin::Manual;
        stale_flac.title = Some("самокрутки".into());
        stale_flac.artist = Some("CUPSIZE".into());
        lib.put_wishlist_item(&stale_flac).unwrap();
        let mut stale_upgrade = WishlistItem::new(WishlistStatus::NoTorrent, nikgob_library::now_ms());
        stale_upgrade.origin = WishlistOrigin::Upgrade;
        stale_upgrade.title = Some("old mp3".into());
        lib.put_wishlist_item(&stale_upgrade).unwrap();

        let sp_tracks: Vec<TrackId> = ["sp-discovery-1", "sp-discovery-2"]
            .iter()
            .map(|id| {
                let t = sp.tracks().into_iter().find(|t| t.id.id == *id).unwrap();
                lib.upsert_stream_track(&t).unwrap()
            })
            .collect();
        let sp_release = lib.get_track(sp_tracks[0]).unwrap().unwrap().release_id.unwrap();
        let single_yt = yt.tracks().into_iter().find(|t| t.id.id == "yt-michi-1").unwrap();
        let single_id = lib.upsert_stream_track(&single_yt).unwrap();

        let mut cfg = crate::ImportConfig::with_root(dir.path());
        cfg.skip_masters = true;
        cfg.stream_downloads_permanent = true;
        for d in [&cfg.library_dir, &cfg.inbox_dir, &cfg.downloads_dir, &cfg.trash_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        let rt = crate::Runtime::start_with(
            crate::RuntimeConfig {
                library: lib.clone(),
                streams: vec![Arc::new(yt), Arc::new(sp)],
                library_dir: cfg.library_dir.clone(),
                prefs: v::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: Some(crate::ImportSetup {
                    config: cfg,
                    metadata: None,
                    watch_inbox: false,
                    torrent_state_dir: dir.path().join("torrent-state"),
                    torrent_offline: true,
                    models_dir: None,
                }),
            },
            Box::new(crate::NullPlayback),
            Arc::new(|| {}),
            crate::StreamSchedule::default(),
            crate::RuntimeOptions {
                stream_only_downloads: true,
                background_compute: false,
                userdata_export: false,
                ..crate::RuntimeOptions::default()
            },
        );

        wait_state(&rt, "stream-only mode initialized", |s| {
            s.downloads.sources.is_empty() && s.downloads.wishlist.can_search
        });
        assert!(lib.get_wishlist_item(stale_flac.id).unwrap().is_none(), "stale FLAC wish must be cleaned");
        assert!(lib.get_wishlist_item(stale_upgrade.id).unwrap().is_none(), "stale upgrade wish must be cleaned");

        rt.send(Command::DownloadRelease(sp_release));
        rt.send(Command::DownloadTracks(vec![single_id]));
        let all = [sp_tracks[0], sp_tracks[1], single_id];
        wait_until("all Spotify & YouTube downloads saved permanently", || {
            all.iter().all(|&t| {
                lib.active_source(t)
                    .unwrap()
                    .is_some_and(|s| s.kind.is_local() && s.quality_score > score::SAVED_STREAM)
            })
        });
        wait_until("wishlist items settled as Done (not NoTorrent)", || {
            all.iter().all(|&t| {
                lib.wishlist_for_track(t)
                    .unwrap()
                    .iter()
                    .all(|w| w.status == WishlistStatus::Done)
            })
        });
        rt.shutdown();
    }

    #[test]
    fn stream_only_restart_preserves_pending_confirmations_and_stream_saves() {
        let dir = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let yt = FakeService::youtube().logged_out();
        let sp = FakeService::spotify().logged_out();

        let sp_tracks: Vec<TrackId> = [
            "sp-discovery-1",
            "sp-discovery-2",
            "sp-discovery-3",
            "sp-discovery-4",
            "sp-gruppa-1",
        ]
        .iter()
        .map(|id| {
            let t = sp.tracks().into_iter().find(|t| t.id.id == *id).unwrap();
            lib.upsert_stream_track(&t).unwrap()
        })
        .collect();
        let sp_release = lib.get_track(sp_tracks[0]).unwrap().unwrap().release_id.unwrap();

        let mut cfg = crate::ImportConfig::with_root(dir.path());
        cfg.skip_masters = true;
        cfg.stream_downloads_permanent = true;
        for d in [&cfg.library_dir, &cfg.inbox_dir, &cfg.downloads_dir, &cfg.trash_dir] {
            std::fs::create_dir_all(d).unwrap();
        }

        // Legacy obsolete rows that MUST be pruned.
        let mut stale_flac = WishlistItem::new(WishlistStatus::New, nikgob_library::now_ms());
        stale_flac.origin = WishlistOrigin::Manual;
        stale_flac.title = Some("legacy flac".into());
        lib.put_wishlist_item(&stale_flac).unwrap();

        let mut stale_upgrade = WishlistItem::new(WishlistStatus::NoTorrent, nikgob_library::now_ms());
        stale_upgrade.origin = WishlistOrigin::Upgrade;
        stale_upgrade.track_id = Some(sp_tracks[0]);
        lib.put_wishlist_item(&stale_upgrade).unwrap();

        let mut stale_album = WishlistItem::new(WishlistStatus::NoTorrent, nikgob_library::now_ms());
        stale_album.scope = WishlistScope::Album;
        stale_album.release_id = Some(sp_release);
        lib.put_wishlist_item(&stale_album).unwrap();

        // Stream-save items that MUST survive restart (interrupted ones reconciled to retryable Waiting).
        let mut waiting_save = WishlistItem::new(WishlistStatus::Waiting, nikgob_library::now_ms());
        waiting_save.track_id = Some(sp_tracks[0]);
        lib.put_wishlist_item(&waiting_save).unwrap();

        let mut failed_save = WishlistItem::new(WishlistStatus::Failed, nikgob_library::now_ms());
        failed_save.track_id = Some(sp_tracks[1]);
        failed_save.note = Some(note_code(WishNote::SaveFailed));
        lib.put_wishlist_item(&failed_save).unwrap();

        let mut interrupted_dl = WishlistItem::new(WishlistStatus::Downloading, nikgob_library::now_ms());
        interrupted_dl.track_id = Some(sp_tracks[2]);
        interrupted_dl.note = Some(note_code(WishNote::SavingYoutube));
        lib.put_wishlist_item(&interrupted_dl).unwrap();

        let mut interrupted_search = WishlistItem::new(WishlistStatus::Searching, nikgob_library::now_ms());
        interrupted_search.track_id = Some(sp_tracks[3]);
        interrupted_search.note = Some(note_code(WishNote::SavingYoutube));
        lib.put_wishlist_item(&interrupted_search).unwrap();

        // Pending confirmation item + staged file in `downloads/.sources/<wid>/staged.opus`:
        // both DB row and staged file MUST survive stream-only restart!
        let mut confirm_wish = WishlistItem::new(WishlistStatus::Confirm, nikgob_library::now_ms());
        confirm_wish.track_id = Some(sp_tracks[4]);
        confirm_wish.note = Some(note_code(WishNote::FilesWait));
        lib.put_wishlist_item(&confirm_wish).unwrap();

        let sources_root = cfg.downloads_dir.join(SOURCES_DIR);
        let staged_dir = sources_root.join(confirm_wish.id.to_string());
        std::fs::create_dir_all(&staged_dir).unwrap();
        let staged_file = staged_dir.join("staged.opus");
        std::fs::write(&staged_file, b"staged audio payload").unwrap();
        let payload = serde_json::json!({
            "origin": SourceOrigin::Stream,
            "targets": ImportTargets {
                wishlist: Some(confirm_wish.id),
                ..ImportTargets::default()
            },
            "tags": {
                "title": "Staged Song",
                "artist": "Кино",
                "album": null,
                "year": null,
                "track_no": null,
                "duration_ms": null,
                "quality": null
            },
            "choices": [{ "kind": "tags" }],
            "job_started": null
        })
        .to_string();
        lib.put_confirm_item(&staged_file.to_string_lossy(), Some(confirm_wish.id), &payload).unwrap();

        // Unreferenced stale directory in `downloads/.sources` should still be cleaned up.
        let orphan_dir = sources_root.join("orphan-stale-download");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(orphan_dir.join("junk.flac"), b"junk").unwrap();

        let rt = crate::Runtime::start_with(
            crate::RuntimeConfig {
                library: lib.clone(),
                streams: vec![Arc::new(yt), Arc::new(sp)],
                library_dir: cfg.library_dir.clone(),
                prefs: v::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: Some(crate::ImportSetup {
                    config: cfg,
                    metadata: None,
                    watch_inbox: false,
                    torrent_state_dir: dir.path().join("torrent-state"),
                    torrent_offline: true,
                    models_dir: None,
                }),
            },
            Box::new(crate::NullPlayback),
            Arc::new(|| {}),
            crate::StreamSchedule::default(),
            crate::RuntimeOptions {
                stream_only_downloads: true,
                background_compute: false,
                userdata_export: false,
                ..crate::RuntimeOptions::default()
            },
        );

        wait_state(&rt, "stream-only startup wishlist loaded", |s| s.downloads.wishlist.loaded);

        assert!(lib.get_wishlist_item(stale_flac.id).unwrap().is_none(), "legacy New wish must be pruned");
        assert!(lib.get_wishlist_item(stale_upgrade.id).unwrap().is_none(), "legacy Upgrade wish must be pruned");
        assert!(lib.get_wishlist_item(stale_album.id).unwrap().is_none(), "legacy Album wish must be pruned");

        assert_eq!(
            lib.get_wishlist_item(waiting_save.id).unwrap().map(|i| i.status),
            Some(WishlistStatus::Waiting),
            "waiting stream save must survive restart"
        );
        let kept_failed = lib.get_wishlist_item(failed_save.id).unwrap().expect("failed stream save must survive");
        assert_eq!(kept_failed.status, WishlistStatus::Failed);
        assert_eq!(kept_failed.note.as_deref(), Some(WishNote::SaveFailed.code()));

        assert_eq!(
            lib.get_wishlist_item(interrupted_dl.id).unwrap().map(|i| i.status),
            Some(WishlistStatus::Waiting),
            "interrupted Downloading stream save must reconcile to retryable Waiting"
        );
        assert_eq!(
            lib.get_wishlist_item(interrupted_search.id).unwrap().map(|i| i.status),
            Some(WishlistStatus::Waiting),
            "interrupted Searching stream save must reconcile to retryable Waiting"
        );

        assert_eq!(
            lib.get_wishlist_item(confirm_wish.id).unwrap().map(|i| i.status),
            Some(WishlistStatus::Confirm),
            "pending confirmation wishlist item must survive restart"
        );
        assert!(staged_file.exists(), "staged confirmation file in downloads/.sources must survive restart");
        assert!(!orphan_dir.exists(), "unreferenced orphan directory in downloads/.sources should be pruned");

        rt.shutdown();
    }

    #[test]
    fn save_after_resolve_recovers_from_short_and_long_rate_limits() {
        let dir = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let yt = Arc::new(FakeService::youtube().logged_out());
        let sp = Arc::new(FakeService::spotify().logged_out());

        let t_short = lib
            .upsert_stream_track(&sp.tracks().into_iter().find(|t| t.id.id == "sp-discovery-1").unwrap())
            .unwrap();
        let t_long = lib
            .upsert_stream_track(&sp.tracks().into_iter().find(|t| t.id.id == "sp-discovery-2").unwrap())
            .unwrap();

        let (rt, _cfg) = rig(
            &lib,
            vec![Arc::clone(&yt) as Arc<dyn StreamService>, Arc::clone(&sp) as Arc<dyn StreamService>],
            dir.path(),
        );

        // 1) Short rate-limit pause while NOT playing: retries automatically and saves track.
        yt.rate_limit_next("find_isrc", 1, Some(Duration::from_millis(40)));
        rt.send(Command::SaveTrackFromYoutube(t_short));
        wait_until("short rate-limited YouTube save retried and landed locally", || {
            lib.active_source(t_short)
                .unwrap()
                .is_some_and(|s| s.kind.is_local() && s.quality_score == score::SAVED_STREAM)
        });

        // 2) Long rate-limit pause (> SHORT_WAIT): clears save_after_resolve and leaves Searching,
        // so a subsequent user retry succeeds instead of wedging forever in Resolving.
        yt.rate_limit_next("find_isrc", 1, Some(Duration::from_secs(600)));
        rt.send(Command::SaveTrackFromYoutube(t_long));
        wait_until("long rate-limited YouTube save exited Searching", || {
            lib.wishlist_for_track(t_long)
                .unwrap()
                .iter()
                .any(|w| w.status == WishlistStatus::NoTorrent && w.note.as_deref() == Some(WishNote::SaveFailed.code()))
        });
        let wid = lib.wishlist_for_track(t_long).unwrap()[0].id;
        rt.send(Command::WishlistSaveFromYoutube(wid));
        wait_until("retry after long rate-limit resolves and saves locally", || {
            lib.active_source(t_long)
                .unwrap()
                .is_some_and(|s| s.kind.is_local() && s.quality_score == score::SAVED_STREAM)
        });

        rt.shutdown();
    }

    #[test]
    fn save_after_resolve_handles_concurrent_spotify_resolve_and_missing_track() {
        let dir = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let yt = Arc::new(FakeService::youtube().logged_out());
        let sp = Arc::new(FakeService::spotify());
        let dz = Arc::new(FakeService::deezer());

        // Delay Spotify lookup so it stays in flight while we request a YouTube save.
        sp.delay("find_isrc", Duration::from_millis(800));
        sp.delay("search_kind", Duration::from_millis(800));

        // Use `dz-discovery-4` (not in FakeService's LIKED/PLAYLISTS/RECENT), so startup
        // likes sync does not pre-attach a Spotify source before playback starts.
        let dz_track = lib
            .upsert_stream_track(&dz.tracks().into_iter().find(|t| t.id.id == "dz-discovery-4").unwrap())
            .unwrap();

        let cfg = crate::ImportConfig::with_root(dir.path());
        for d in [&cfg.library_dir, &cfg.inbox_dir, &cfg.downloads_dir, &cfg.trash_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        let initial_prefs = v::Prefs {
            youtube_enabled: false,
            spotify_enabled: true,
            ..v::Prefs::default()
        };
        let rt = crate::Runtime::start(
            crate::RuntimeConfig {
                library: lib.clone(),
                streams: vec![
                    Arc::clone(&yt) as Arc<dyn StreamService>,
                    Arc::clone(&sp) as Arc<dyn StreamService>,
                    Arc::clone(&dz) as Arc<dyn StreamService>,
                ],
                library_dir: cfg.library_dir.clone(),
                prefs: initial_prefs,
                prefs_path: None,
                settings_path: None,
                import: Some(crate::ImportSetup {
                    config: cfg,
                    metadata: None,
                    watch_inbox: false,
                    torrent_state_dir: dir.path().join("torrent-state"),
                    torrent_offline: true,
                    models_dir: None,
                }),
            },
            Box::new(crate::NullPlayback),
            Arc::new(|| {}),
        );

        // Start playback with YouTube disabled -> triggers an in-flight Spotify lookup for `dz_track`.
        rt.send(Command::PlayTracks {
            tracks: vec![dz_track],
            start: 0,
            context: v::QueueOrigin::Library,
        });
        wait_until("Spotify lookup in flight for dz_track", || {
            sp.calls("find_isrc") + sp.calls("search_kind") > 0
        });

        // Re-enable YouTube and trigger SaveTrackFromYoutube while Spotify lookup is still running.
        rt.send(Command::SetPrefs(Box::new(v::Prefs {
            youtube_enabled: true,
            spotify_enabled: true,
            ..v::Prefs::default()
        })));
        wait_state(&rt, "youtube pref enabled", |s| s.prefs.youtube_enabled);

        rt.send(Command::SaveTrackFromYoutube(dz_track));
        wait_until("YouTube save resolved and downloaded despite concurrent Spotify resolve", || {
            lib.active_source(dz_track)
                .unwrap()
                .is_some_and(|s| s.kind.is_local() && s.quality_score == score::SAVED_STREAM)
        });

        // Missing track (`lookup_of` returns None): must transition cleanly instead of wedging in Searching.
        let mut missing_wish = WishlistItem::new(WishlistStatus::Waiting, nikgob_library::now_ms());
        missing_wish.track_id = Some(TrackId::new());
        missing_wish.title = Some("Ghost Track".into());
        lib.put_wishlist_item(&missing_wish).unwrap();
        rt.send(Command::WishlistSaveFromYoutube(missing_wish.id));
        wait_until("missing track wish transitions out of Waiting/Searching cleanly", || {
            lib.get_wishlist_item(missing_wish.id)
                .unwrap()
                .is_some_and(|w| w.status == WishlistStatus::NoTorrent)
        });

        rt.shutdown();
    }
}
