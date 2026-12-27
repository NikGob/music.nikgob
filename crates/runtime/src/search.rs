//! Torrent search through the configured [`Indexer`] (Prowlarr) and the
//! choice of a release for download (format → release match →
//! seeders → sane size).

use std::sync::Arc;
use std::time::Duration;

use nikgob_core::i18n::Locale;
use nikgob_core::i18n::activity::{fmt_prowlarr_answers_in, fmt_prowlarr_http_error_in};
use nikgob_core::i18n::activity_in;
use nikgob_core::indexer::{Candidate, Indexer, SearchQuery};
use nikgob_view as v;

use crate::Worker;
use crate::import::Internal;

/// The indexer from settings.toml, if configured.
#[cfg(feature = "downloads")]
pub(crate) fn indexer_from(path: Option<&std::path::Path>) -> Option<Arc<dyn Indexer>> {
    let settings = nikgob_core::settings::Settings::load(path?).ok()?;
    nikgob_indexer_prowlarr::Prowlarr::from_settings(&settings)
        .map(|p| Arc::new(p) as Arc<dyn Indexer>)
        .ok()
}

#[cfg(not(feature = "downloads"))]
pub(crate) fn indexer_from(_path: Option<&std::path::Path>) -> Option<Arc<dyn Indexer>> {
    None
}

/// The download sources that need no setup (khinsider, the free FLAC
/// services). Qobuz and Tidal take their lists from `sources.toml` beside
/// `settings.toml` (created with the built-in addresses when missing).
/// None without a settings file (tests, demos).
pub(crate) fn web_sources_from(path: Option<&std::path::Path>) -> nikgob_sources::WebSources {
    let Some(path) = path else { return nikgob_sources::WebSources::empty() };
    let settings = nikgob_core::settings::Settings::load(path).unwrap_or_default();
    let defaults = nikgob_sources::config::Defaults {
        qobuz: nikgob_sources::qobuz::DEFAULT_INSTANCES,
        tidal: nikgob_sources::tidal::DEFAULT_INSTANCES,
        monochrome: nikgob_sources::monochrome::DEFAULT_INSTANCES,
    };
    let lists = nikgob_sources::config::load(&nikgob_sources::config::beside(path), defaults, &settings.sources);
    nikgob_sources::web_sources(&settings, &lists)
}

/// `needle` occurs in `hay` not glued to letters on either side ("wav" is not
/// in "new wave", "ape" not in "tape", "live" not in "alive"). `hay` and
/// `needle` are lowercase.
fn has_word(hay: &str, needle: &str) -> bool {
    hay.match_indices(needle).any(|(i, _)| {
        let before = hay[..i].chars().next_back();
        let after = hay[i + needle.len()..].chars().next();
        !before.is_some_and(char::is_alphabetic) && !after.is_some_and(char::is_alphabetic)
    })
}

/// Like [`has_word`] but the word may continue ("remaster" in "remastered");
/// it must still not start in the middle of another word ("live" in "olive").
fn has_stem(hay: &str, stem: &str) -> bool {
    hay.match_indices(stem)
        .any(|(i, _)| !hay[..i].chars().next_back().is_some_and(char::is_alphabetic))
}

/// "FLAC 24/96", "MP3 320"… from a release title.
pub(crate) fn guess_format(title: &str) -> Option<String> {
    let t = title.to_lowercase();
    let has = |w: &str| has_word(&t, w);
    let codec = if has("flac") {
        "FLAC"
    } else if has("alac") {
        "ALAC"
    } else if has("ape") && (has("cue") || has("image")) {
        "APE"
    } else if has("wav") {
        "WAV"
    } else if has("mp3") {
        "MP3"
    } else if has("aac") || has("m4a") {
        "AAC"
    } else if has("opus") {
        "Opus"
    } else {
        return None;
    };
    let mut out = codec.to_owned();
    for (needle, label) in [
        ("24/192", " 24/192"),
        ("24-192", " 24/192"),
        ("24/96", " 24/96"),
        ("24-96", " 24/96"),
        ("24/48", " 24/48"),
        ("24/44", " 24/44"),
        ("24bit", " 24 bit"),
        ("24 bit", " 24 bit"),
        ("hi-res", " Hi-Res"),
        ("320", " 320"),
        ("v0", " V0"),
    ] {
        if has_stem(&t, needle) {
            out.push_str(label);
            break;
        }
    }
    Some(out)
}

fn fold_yo(s: &str) -> String {
    s.to_lowercase().replace('ё', "е")
}

/// Higher is better for automatic download.
pub(crate) fn score(c: &Candidate, query: &str) -> f64 {
    let t = fold_yo(&c.title);
    let q = fold_yo(query);
    let wanted = |w: &str| has_stem(&q, w);
    let mut s = 0.0;
    match guess_format(&c.title).as_deref().map(|f| f.split(' ').next().unwrap_or(f)) {
        Some("FLAC" | "ALAC" | "WAV" | "APE") => s += 100.0,
        Some("MP3" | "AAC" | "Opus") => s += 30.0,
        _ => {}
    }
    for (bad, w) in [
        ("live", 40.0),
        ("concert", 40.0),
        ("bootleg", 50.0),
        ("remaster", 15.0),
        ("deluxe", 5.0),
        ("karaoke", 80.0),
        ("instrumental", 30.0),
        ("cover", 20.0),
        ("tribute", 60.0),
    ] {
        if has_stem(&t, bad) && !wanted(bad) {
            s -= w;
        }
    }
    if (has_stem(&t, "discography") || has_stem(&t, "дискография") || has_stem(&t, "collection"))
        && !wanted("discography")
        && !wanted("дискография")
    {
        s -= 60.0;
    }
    // Words of the query found in the title.
    let words: Vec<&str> = q.split_whitespace().filter(|w| w.len() > 1).collect();
    if !words.is_empty() {
        let hit = words.iter().filter(|w| t.contains(**w)).count() as f64;
        s += 40.0 * hit / words.len() as f64;
    }
    if let Some(seed) = c.seeders {
        s += (f64::from(seed) + 1.0).log2() * 6.0;
        if seed == 0 {
            s -= 100.0;
        }
    }
    if let Some(size) = c.size_bytes {
        let gb = size as f64 / 1e9;
        if gb > 6.0 {
            s -= (gb - 6.0) * 3.0;
        }
    }
    s
}

/// Index of the best candidate.
pub(crate) fn recommend(cands: &[Candidate], query: &str) -> Option<usize> {
    cands
        .iter()
        .enumerate()
        .map(|(i, c)| (i, score(c, query)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

pub(crate) fn results_view(cands: &[Candidate], query: &str) -> Vec<v::TorrentResult> {
    let best = recommend(cands, query);
    cands
        .iter()
        .enumerate()
        .map(|(i, c)| v::TorrentResult {
            index: i,
            title: c.title.clone(),
            format: guess_format(&c.title),
            size_bytes: c.size_bytes,
            seeders: c.seeders,
            indexer: c.indexer_name.clone(),
            recommended: Some(i) == best,
        })
        .collect()
}

impl Worker {
    pub(crate) fn search_torrents(&mut self, query: String) {
        let q = query.trim().to_owned();
        if q.is_empty() {
            return;
        }
        let Some(indexer) = self.indexer.clone() else {
            let text = activity_in(self.locale()).prowlarr_not_set_up_sources;
            self.publish(|s| {
                s.search.torrents = v::TorrentSearch {
                    query: q,
                    error: Some(text.into()),
                    ..Default::default()
                };
            });
            return;
        };
        let Some(svc) = &self.import else { return };
        let tx = svc.internal();
        let q2 = q.clone();
        let loc = self.locale();
        svc.spawn(async move {
            let mut query = SearchQuery::new(q2.clone());
            query.limit = Some(100);
            let r = tokio::time::timeout(Duration::from_secs(90), indexer.search(&query))
                .await
                .map_err(|_| activity_in(loc).prowlarr_no_answer_90.to_owned())
                .and_then(|r| r.map_err(|e| e.to_string()));
            let _ = tx.send(Internal::TorrentResults(q2, r));
        });
        self.publish(|s| {
            s.search.torrents = v::TorrentSearch {
                query: q,
                searching: true,
                ..Default::default()
            };
        });
    }

    /// `Command::CheckIndexer`: asks Prowlarr whether it answers (no search),
    /// at the typed address and key when there are any, else at the saved ones.
    pub(crate) fn check_indexer(&mut self, url: String, api_key: String) {
        let loc = self.locale();
        let indexer = if url.trim().is_empty() {
            self.indexer.clone().ok_or(activity_in(loc).prowlarr_not_set_up)
        } else {
            self.typed_indexer(url, api_key, loc)
        };
        let indexer = match indexer {
            Ok(i) => i,
            Err(text) => {
                self.publish(|s| {
                    s.indexer_check = Some(v::IndexerCheck { checking: false, ok: false, text: text.into() });
                });
                return;
            }
        };
        let Some(svc) = &self.import else { return };
        let tx = svc.internal();
        svc.spawn(async move {
            let r = tokio::time::timeout(Duration::from_secs(20), indexer.check())
                .await
                .unwrap_or_else(|_| Err(nikgob_core::indexer::IndexerError::Unreachable("timeout".into())));
            let _ = tx.send(Internal::IndexerChecked(r));
        });
        self.publish(|s| {
            s.indexer_check = Some(v::IndexerCheck { checking: true, ok: false, text: activity_in(loc).checking.into() });
        });
    }

    /// Prowlarr at an address typed in the settings; an empty key is the saved one.
    fn typed_indexer(&self, url: String, api_key: String, loc: Locale) -> Result<Arc<dyn Indexer>, &'static str> {
        let s = activity_in(loc);
        let api_key = if api_key.trim().is_empty() {
            let saved = self.settings_path.as_deref().and_then(|p| nikgob_core::settings::Settings::load(p).ok());
            match saved.and_then(|s| s.indexer.prowlarr) {
                Some(p) => p.api_key,
                None => return Err(s.enter_prowlarr_key),
            }
        } else {
            api_key
        };
        #[cfg(feature = "downloads")]
        {
            nikgob_indexer_prowlarr::Prowlarr::new(&nikgob_core::settings::ProwlarrSettings { url, api_key })
                .map(|p| Arc::new(p) as Arc<dyn Indexer>)
                .map_err(|_| s.prowlarr_bad_address)
        }
        #[cfg(not(feature = "downloads"))]
        {
            let _ = (url, api_key);
            Err(s.prowlarr_bad_address)
        }
    }

    pub(crate) fn indexer_checked(&mut self, r: Result<usize, nikgob_core::indexer::IndexerError>) {
        if let Err(e) = &r {
            log::warn!("prowlarr check: {e}");
        }
        let check = check_view(&r, self.locale());
        self.publish(|s| s.indexer_check = Some(check));
    }

    pub(crate) fn torrent_results(&mut self, query: String, r: Result<Vec<Candidate>, String>) {
        if self.state.read().search.torrents.query != query {
            return;
        }
        match r {
            Ok(mut cands) => {
                cands.sort_by(|a, b| b.seeders.unwrap_or(0).cmp(&a.seeders.unwrap_or(0)));
                let results = results_view(&cands, &query);
                self.candidates = cands;
                let text = activity_in(self.locale()).no_torrents_found;
                self.publish(|s| {
                    s.search.torrents.searching = false;
                    s.search.torrents.error = results.is_empty().then(|| text.to_owned());
                    s.search.torrents.results = results;
                });
            }
            Err(e) => {
                log::warn!("torrent search: {e}");
                self.publish(|s| {
                    s.search.torrents.searching = false;
                    s.search.torrents.error = Some(e);
                });
            }
        }
    }
}

/// What a check of Prowlarr says, in words.
fn check_view(r: &Result<usize, nikgob_core::indexer::IndexerError>, loc: Locale) -> v::IndexerCheck {
    use nikgob_core::indexer::IndexerError as E;
    let s = activity_in(loc);
    let (ok, text) = match r {
        Ok(0) => (true, s.prowlarr_no_trackers.to_owned()),
        Ok(n) => (true, fmt_prowlarr_answers_in(loc, *n)),
        Err(E::Unauthorized) => (false, s.prowlarr_key_refused.to_owned()),
        Err(E::Unreachable(_)) => (false, s.prowlarr_unreachable.to_owned()),
        Err(E::Http { status }) => (false, fmt_prowlarr_http_error_in(loc, *status)),
        Err(E::NotConfigured) => (false, s.prowlarr_not_set_up.to_owned()),
        Err(E::Parse(_) | E::NothingToFetch) => (false, s.not_prowlarr.to_owned()),
    };
    v::IndexerCheck { checking: false, ok, text }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::indexer::CandidateHandle;

    fn cand(title: &str, seeders: u32, gb: f64) -> Candidate {
        Candidate {
            id: title.into(),
            title: title.into(),
            indexer_name: "t".into(),
            size_bytes: Some((gb * 1e9) as u64),
            seeders: Some(seeders),
            leechers: None,
            published: None,
            categories: vec![],
            info_url: None,
            info_hash: None,
            handle: CandidateHandle::default(),
        }
    }

    #[test]
    fn formats() {
        assert_eq!(guess_format("Artist - Album (2019) [FLAC 24/96]").as_deref(), Some("FLAC 24/96"));
        assert_eq!(guess_format("Artist - Album MP3 320 kbps").as_deref(), Some("MP3 320"));
        assert_eq!(guess_format("Artist - Album"), None);
    }

    #[test]
    fn format_words_are_not_found_inside_other_words() {
        assert_eq!(guess_format("Artist - New Wave Hits MP3 320kbps").as_deref(), Some("MP3 320"));
        assert_eq!(guess_format("Buckingham Palace - Tape"), None);
        assert!(has_stem("remastered 2011", "remaster"));
        assert!(!has_stem("olive tree", "live"));
        assert!(!has_stem("alive 2007", "live"));
    }

    #[test]
    fn prefers_flac_studio_over_live_and_discography() {
        let c = vec![
            cand("Artist - Album (2019) MP3 320", 200, 0.1),
            cand("Artist - Album (Live) FLAC", 80, 0.5),
            cand("Artist - Discography 1990-2020 FLAC", 300, 40.0),
            cand("Artist - Album (2019) FLAC", 40, 0.4),
        ];
        assert_eq!(recommend(&c, "Artist Album"), Some(3));
    }

    #[test]
    fn a_check_of_prowlarr_says_what_it_found() {
        use nikgob_core::indexer::IndexerError as E;
        let text = |r: Result<usize, E>| {
            let c = check_view(&r, Locale::Ru);
            (c.ok, c.text)
        };
        assert_eq!(text(Ok(12)), (true, "Prowlarr отвечает · 12 трекеров".to_owned()));
        assert_eq!(text(Ok(1)), (true, "Prowlarr отвечает · 1 трекер".to_owned()));
        assert!(text(Ok(0)).1.contains("не включены"));
        assert_eq!(text(Err(E::Unauthorized)), (false, "Prowlarr не принял ключ — проверь API-ключ".to_owned()));
        assert_eq!(text(Err(E::Unreachable("refused".into()))).1, "Prowlarr не отвечает по этому адресу");
        assert_eq!(text(Err(E::Http { status: 500 })).1, "Prowlarr ответил ошибкой 500");
    }

    #[test]
    fn torrent_score_folds_yo_and_ye() {
        let a = cand("Кино - Звезда по имени Солнце FLAC", 20, 0.4);
        let b = cand("Кино - Звёзды FLAC", 20, 0.4);
        assert_eq!(score(&a, "звёзда"), score(&a, "звезда"));
        assert_eq!(score(&b, "звезды"), score(&b, "звёзды"));
    }
}
