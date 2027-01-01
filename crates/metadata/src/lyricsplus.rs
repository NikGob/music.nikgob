//! LyricsPlus v2: millisecond line and syllable timing.
//!
//! LyricsPlus answers from several providers (`metadata.source`: Apple,
//! Musixmatch, QQ Music …). QQ Music's word timing of a song that is not
//! Chinese, Japanese or Korean is generated (words back to back, lengths in
//! proportion to the letters), so such a text keeps only its line times
//! ([`LyricsPlusText::words_dropped`]). Credit lines («Composed by：…»,
//! «作词 : …») are left out whatever the provider. A timing type it does not
//! know («Static», «None», …) is read by what the entries carry: syllable
//! times as word timing, line times as line timing, else a plain text.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use nikgob_core::lyrics::{LyricLine, LyricWord};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use crate::http::{Service, base_url, build_url, ok_body, parse_json};
use crate::{Http, MetadataError, Result};

const DEFAULT_BASES: &[&str] = &[
    "https://lyricsplus.prjktla.my.id/",
];
/// Leave room for mirror failover inside the runtime's 20-second deadline.
const HOST_TIMEOUT: Duration = Duration::from_secs(6);
/// A failing host sits out while healthy mirrors answer instead.
const HOST_COOLDOWN: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Debug)]
pub struct LyricsPlus {
    http: Http,
    bases: Vec<Url>,
    cooldowns: Arc<Mutex<HashMap<usize, Instant>>>,
}

impl LyricsPlus {
    pub fn new(http: Http) -> Self {
        Self::with_base_urls(http, DEFAULT_BASES).expect("valid base URLs")
    }

    pub fn with_base_url(http: Http, base: &str) -> Result<Self> {
        Self::with_base_urls(http, &[base])
    }

    pub fn with_base_urls(http: Http, bases: &[&str]) -> Result<Self> {
        if bases.is_empty() {
            return Err(MetadataError::InvalidArgument(
                "at least one base URL is required".into(),
            ));
        }
        let bases = bases
            .iter()
            .copied()
            .map(base_url)
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            http,
            bases,
            cooldowns: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    fn candidate_indices(&self, now: Instant) -> Vec<usize> {
        let mut map = self.cooldowns.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain(|_, until| *until > now);
        (0..self.bases.len()).filter(|i| !map.contains_key(i)).collect()
    }

    /// Save only host names and remaining durations. A reordered mirror list
    /// must never inherit another host's cooldown.
    pub fn host_pauses(&self) -> Vec<(String, Duration)> {
        let map = self.cooldowns.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        map.iter().filter_map(|(&idx, until)| {
            let left = until.checked_duration_since(now)?;
            Some((self.bases.get(idx)?.host_str()?.to_owned(), left))
        }).collect()
    }

    pub fn hold_host(&self, host: &str, left: Duration) {
        if let Some(idx) = self.bases.iter().position(|base| base.host_str() == Some(host)) {
            let until = Instant::now() + left.min(HOST_COOLDOWN);
            self.cooldowns.lock().unwrap_or_else(PoisonError::into_inner).insert(idx, until);
        }
    }

    fn mark_host_down(&self, idx: usize, now: Instant) {
        let mut map = self.cooldowns.lock().unwrap_or_else(PoisonError::into_inner);
        map.insert(idx, now + HOST_COOLDOWN);
    }

    fn clear_host_down(&self, idx: usize) {
        let mut map = self.cooldowns.lock().unwrap_or_else(PoisonError::into_inner);
        map.remove(&idx);
    }

    /// The lines alone (see [`Self::find_text`]).
    pub async fn find(
        &self,
        artist: &str,
        title: &str,
        album: Option<&str>,
        duration: Option<Duration>,
    ) -> Result<Option<Vec<LyricLine>>> {
        Ok(self.find_text(artist, title, album, duration).await?.map(|t| t.lines))
    }

    async fn get(&self, base: &Url, params: &[(&str, &str)]) -> Result<Option<LyricsPlusText>> {
        let url = build_url(base, "v2/lyrics/get", params)?;
        let request = self.http.client().get(url).timeout(HOST_TIMEOUT);
        let payload = async {
            let response = self.http.send(Service::LyricsPlus, request).await?;
            parse_json::<Payload>(&ok_body(response).await?)
        }
        .await;
        match payload {
            Ok(payload) => Ok(Some(payload.text()?).filter(|t| !t.lines.is_empty() || t.plain.is_some())),
            Err(MetadataError::NotFound) => Ok(None),
            Err(e) => Err(sanitize_error(e)),
        }
    }

    /// The text for `artist` (sent as given: «A, B» finds what «A» may
    /// not) and `title`; `None` when LyricsPlus has none.
    ///
    /// When the main address cannot answer (network error or 5xx status),
    /// remaining mirrors are tried in order. That primary failure is logged
    /// and stays the answer when no mirror has a text, so it is not cached
    /// as a miss.
    pub async fn find_text(
        &self,
        artist: &str,
        title: &str,
        album: Option<&str>,
        duration: Option<Duration>,
    ) -> Result<Option<LyricsPlusText>> {
        if artist.trim().is_empty() || title.trim().is_empty() {
            return Err(MetadataError::InvalidArgument(
                "title and artist are required".into(),
            ));
        }
        let seconds = duration.map(|d| d.as_secs_f64().to_string());
        let mut params = vec![("title", title), ("artist", artist)];
        if let Some(album) = album.filter(|a| !a.trim().is_empty()) {
            params.push(("album", album));
        }
        if let Some(seconds) = seconds.as_deref() {
            params.push(("duration", seconds));
        }
        let now = Instant::now();
        let order = self.candidate_indices(now);
        if order.is_empty() {
            return Err(MetadataError::Network("all LyricsPlus hosts are cooling down".into()));
        }
        let mut primary_err: Option<MetadataError> = None;
        for (pos, &idx) in order.iter().enumerate() {
            let base = &self.bases[idx];
            match self.get(base, &params).await {
                Ok(Some(text)) => {
                    self.clear_host_down(idx);
                    return Ok(Some(text));
                }
                Ok(None) => {
                    self.clear_host_down(idx);
                    if primary_err.is_none() {
                        return Ok(None);
                    }
                }
                Err(e) if is_failover_error(&e) => {
                    self.mark_host_down(idx, Instant::now());
                    if let Some(&next_idx) = order.get(pos + 1) {
                        let next = &self.bases[next_idx];
                        log::info!(
                            "lyricsplus: «{artist} — {title}»: {e}; asking mirror {}",
                            next.host_str().unwrap_or(next.as_str())
                        );
                    }
                    record_failover_err(&mut primary_err, e);
                }
                Err(e) => {
                    if primary_err.is_none() {
                        return Err(e);
                    }
                    if let Some(&next_idx) = order.get(pos + 1) {
                        let next = &self.bases[next_idx];
                        log::info!(
                            "lyricsplus: «{artist} — {title}»: mirror error {e}; asking mirror {}",
                            next.host_str().unwrap_or(next.as_str())
                        );
                    }
                }
            }
        }
        Err(primary_err.unwrap_or_else(|| {
            MetadataError::InvalidArgument("at least one base URL is required".into())
        }))
    }
}

/// Prefer a server refusal (`5xx` status or TLS cert error) over a generic
/// transport failure so `Pauses` can back off when mirrors are all returning
/// 502/503 while the primary fails to connect.
fn record_failover_err(slot: &mut Option<MetadataError>, err: MetadataError) {
    let upgrade = match (&*slot, &err) {
        (None, _) => true,
        (
            Some(MetadataError::Network(prev)),
            MetadataError::Status { status: 500..=599, .. },
        ) if !crate::http::is_tls_cert_message(prev) => true,
        (
            Some(MetadataError::Network(prev)),
            MetadataError::Network(next),
        ) if !crate::http::is_tls_cert_message(prev) && crate::http::is_tls_cert_message(next) => true,
        _ => false,
    };
    if upgrade {
        *slot = Some(err);
    }
}

fn sanitize_error(err: MetadataError) -> MetadataError {
    match err {
        MetadataError::Status { status, body } => MetadataError::Status {
            status,
            body: summarize_error_body(&body, 120),
        },
        other => other,
    }
}

/// Collapses an HTTP error body into a clean single-line summary for logs:
/// HTML error pages (e.g. Cloudflare 530 / proxy 502) become their `<title>`
/// when present or `"HTML error page"`, while plain/JSON bodies have newlines
/// and repeated whitespace collapsed to a single bounded line.
pub(crate) fn summarize_error_body(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if looks_like_html(trimmed) {
        if let Some(title) = html_title(trimmed) {
            let summary = single_line_excerpt(&title, max_chars);
            if !summary.is_empty() {
                return summary;
            }
        }
        return "HTML error page".to_owned();
    }
    single_line_excerpt(trimmed, max_chars)
}

fn looks_like_html(trimmed: &str) -> bool {
    let head: String = trimmed.chars().take(32).collect::<String>().to_ascii_lowercase();
    head.starts_with("<!doctype html")
        || head.starts_with("<html")
        || head.starts_with("<!--")
        || head.starts_with("<head")
        || head.starts_with("<body")
}

fn html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let open = lower.find("<title")?;
    let after_open = open + "<title".len();
    let gt = lower[after_open..].find('>')?;
    let start = after_open + gt + 1;
    let end_rel = lower[start..].find("</title>")?;
    Some(html[start..start + end_rel].to_owned())
}

fn single_line_excerpt(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in text.trim().chars() {
        let c = if ch.is_whitespace() { ' ' } else { ch };
        if c == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if out.chars().count() >= max_chars {
            out.push('…');
            break;
        }
        out.push(c);
    }
    out
}

fn is_failover_error(err: &MetadataError) -> bool {
    matches!(
        err,
        MetadataError::Network(_)
            | MetadataError::Status {
                status: 402 | 403 | 500..=599,
                ..
            }
    )
}

/// One LyricsPlus answer.
#[derive(Clone, Debug, PartialEq)]
pub struct LyricsPlusText {
    pub lines: Vec<LyricLine>,
    /// Who LyricsPlus took it from (`metadata.source`), when it says.
    pub provider: Option<String>,
    /// The provider's word timing was generated (QQ Music, a song that is
    /// not CJK) and was dropped: the lines keep their own times, which are
    /// less trustworthy than another source's line sync.
    pub words_dropped: bool,
    /// A text without any timing (a timing type LyricsPlus has no times
    /// for): the lines in order, one per line; `lines` is empty then.
    pub plain: Option<String>,
}

#[derive(Deserialize)]
struct Payload {
    #[serde(rename = "type")]
    kind: String,
    lyrics: Vec<Entry>,
    #[serde(default)]
    metadata: Option<Meta>,
}

#[derive(Default, Deserialize)]
struct Meta {
    #[serde(default)]
    source: Option<String>,
}

/// QQ Music (`"QQ Music"`, `"qq"`).
fn is_qq(provider: &str) -> bool {
    provider.to_ascii_lowercase().contains("qq")
}

fn is_cjk(c: char) -> bool {
    matches!(c,
        '\u{3040}'..='\u{30FF}'   // Hiragana, Katakana
        | '\u{3400}'..='\u{4DBF}' // CJK Extension A
        | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
        | '\u{AC00}'..='\u{D7AF}' // Hangul syllables
        | '\u{1100}'..='\u{11FF}' // Hangul Jamo
        | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
    )
}

/// The lines are Chinese, Japanese or Korean: at least a tenth of their
/// letters are (an ideograph is a word, a Latin word many letters).
fn mostly_cjk(lines: &[LyricLine]) -> bool {
    let (mut cjk, mut letters) = (0usize, 0usize);
    for c in lines.iter().flat_map(|l| l.text.chars()).filter(|c| c.is_alphabetic()) {
        letters += 1;
        cjk += usize::from(is_cjk(c));
    }
    cjk > 0 && cjk * 10 >= letters
}

/// Credit labels a line may start with (before a `:` or `：`).
const CREDITS: &[&str] = &[
    "composed by", "composer", "lyrics by", "lyricist", "written by", "writer", "words by",
    "music by", "arranged by", "arranger", "producer", "produced by", "mixed by", "mastered by",
    "recorded by", "vocals by",
    "作词", "作曲", "编曲", "作詞", "編曲", "词", "曲", "制作人", "监制", "混音", "母带", "录音",
    "和声", "出品", "发行", "企划", "统筹", "吉他", "贝斯", "鼓",
];

/// «Composed by：Еремин Василий Сергеевич», «作词 : 周杰伦»: a credit, not
/// a sung line.
pub fn is_credit_line(text: &str) -> bool {
    let lower = text.trim_start().to_lowercase();
    CREDITS.iter().any(|label| {
        lower
            .strip_prefix(label)
            .is_some_and(|rest| rest.trim_start().starts_with([':', '：']))
    })
}

#[derive(Deserialize)]
struct Entry {
    /// When the line starts; `None` when the answer gives no time (a
    /// duration alone is no start).
    #[serde(default)]
    time: Option<u64>,
    #[serde(default)]
    duration: u64,
    #[serde(default)]
    text: String,
    #[serde(default)]
    syllabus: Vec<Syllable>,
    #[serde(default)]
    element: Element,
    #[serde(default, rename = "isBackground")]
    background: bool,
    #[serde(default)]
    translation: Option<Value>,
}

#[derive(Default, Deserialize)]
struct Element {
    #[serde(default)]
    singer: String,
    #[serde(default, rename = "isBackground")]
    background: bool,
}

#[derive(Deserialize)]
struct Syllable {
    time: u64,
    duration: u64,
    text: String,
    #[serde(default, rename = "isBackground")]
    background: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Timing {
    Word,
    Line,
    Plain,
}

impl Payload {
    fn text(mut self) -> Result<LyricsPlusText> {
        let provider = self
            .metadata
            .take()
            .and_then(|m| m.source)
            .filter(|p| !p.trim().is_empty());
        let timing = self.timing();
        if timing == Timing::Plain {
            let text: Vec<String> = self
                .lyrics
                .into_iter()
                .map(|e| e.text.trim().to_owned())
                .filter(|t| !t.is_empty() && !is_credit_line(t))
                .collect();
            let plain = (!text.is_empty()).then(|| text.join("\n"));
            return Ok(LyricsPlusText { lines: Vec::new(), provider, words_dropped: false, plain });
        }
        let mut lines = self.lines()?;
        lines.retain(|l| !is_credit_line(&l.text));
        let generated = provider.as_deref().is_some_and(is_qq) && !mostly_cjk(&lines);
        let words_dropped = generated && lines.iter().any(LyricLine::is_word_synced);
        if generated {
            for l in &mut lines {
                l.words.clear();
            }
        }
        Ok(LyricsPlusText { lines, provider, words_dropped, plain: None })
    }

    /// How the entries are timed: by the type, or for a type not known by
    /// what they carry.
    fn timing(&self) -> Timing {
        if self.kind.eq_ignore_ascii_case("word") || self.kind.eq_ignore_ascii_case("syllable") {
            return Timing::Word;
        }
        if self.kind.eq_ignore_ascii_case("line") {
            return Timing::Line;
        }
        // Starts that are given and say something: a line or syllable that
        // starts after the song does (a given 0 of the first line stays 0).
        if self.lyrics.iter().any(|e| e.syllabus.iter().any(|s| s.time > 0)) {
            Timing::Word
        } else if self.lyrics.iter().any(|e| e.time.is_some_and(|t| t > 0)) {
            Timing::Line
        } else {
            Timing::Plain
        }
    }

    fn lines(self) -> Result<Vec<LyricLine>> {
        let word = match self.timing() {
            Timing::Word => true,
            Timing::Line => false,
            Timing::Plain => return Err(MetadataError::Parse("LyricsPlus text has no timing".into())),
        };
        let mut entries = self.lyrics;
        entries.sort_by_key(|l| l.time.unwrap_or(0));
        let mut out = Vec::new();
        for entry in entries {
            let time = entry.time.unwrap_or(0);
            let mut line = LyricLine {
                start: Duration::from_millis(time),
                end: Some(Duration::from_millis(time.saturating_add(entry.duration))),
                text: entry.text,
                background: entry.background || entry.element.background,
                duet: entry
                    .element
                    .singer
                    .strip_prefix('v')
                    .and_then(|v| v.parse::<u32>().ok())
                    .is_some_and(|v| v > 1 && v < 1000),
                translation: entry
                    .translation
                    .as_ref()
                    .and_then(|t| t.as_str().or_else(|| t.get("text")?.as_str()))
                    .map(str::to_owned),
                ..Default::default()
            };
            let mut bg = LyricLine {
                background: true,
                duet: line.duet,
                ..Default::default()
            };
            if word {
                for syllable in entry.syllabus {
                    let target = if syllable.background && !line.background {
                        &mut bg
                    } else {
                        &mut line
                    };
                    target.words.push(LyricWord {
                        start: Duration::from_millis(syllable.time),
                        end: Duration::from_millis(syllable.time.saturating_add(syllable.duration)),
                        text: syllable.text,
                    });
                }
                if !line.words.is_empty() {
                    line.text = line.words.iter().map(|w| w.text.as_str()).collect();
                } else if !bg.words.is_empty() {
                    line.text.clear();
                }
            }
            if !line.text.trim().is_empty() {
                out.push(line);
            } else {
                bg.translation = line.translation;
            }
            if let (Some(first), Some(last)) = (bg.words.first(), bg.words.last()) {
                bg.start = first.start;
                bg.end = Some(last.end);
                bg.text = bg.words.iter().map(|w| w.text.as_str()).collect();
                out.push(bg);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_background_duet_and_translation() {
        let payload: Payload = serde_json::from_str(r#"{"type":"Word","lyrics":[{"time":1000,"duration":3000,"text":"Hello world (oh)","element":{"singer":"v2"},"translation":{"lang":"ru","text":"Привет"},"syllabus":[{"time":1000,"duration":200,"text":"Hel"},{"time":1200,"duration":500,"text":"lo "},{"time":2000,"duration":1000,"text":"world"},{"time":2500,"duration":500,"text":"oh","isBackground":true}]}]}"#).unwrap();
        let lines = payload.lines().unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Hello world");
        assert_eq!(lines[0].words[1].text, "lo ");
        assert_eq!(lines[0].words[1].end, Duration::from_millis(1700));
        assert!(lines[0].duet && !lines[0].background);
        assert_eq!(lines[0].translation.as_deref(), Some("Привет"));
        assert!(lines[1].background && lines[1].duet);
        assert_eq!(lines[1].text, "oh");
        assert_eq!(lines[1].start, Duration::from_millis(2500));
    }

    /// A QQ Music answer of `type: Word` with `lines` (text, time) whose
    /// words are cut at spaces, back to back.
    fn qq(lines: &[(&str, u64)]) -> String {
        let entries: Vec<String> = lines
            .iter()
            .map(|(text, time)| {
                let mut t = *time;
                let words: Vec<String> = text
                    .split_inclusive(' ')
                    .map(|w| {
                        let d = 100 * w.chars().count() as u64;
                        let s = format!(r#"{{"time":{t},"duration":{d},"text":{}}}"#, serde_json::to_string(w).unwrap());
                        t += d;
                        s
                    })
                    .collect();
                format!(
                    r#"{{"time":{time},"duration":{},"text":{},"syllabus":[{}]}}"#,
                    t - time,
                    serde_json::to_string(text).unwrap(),
                    words.join(",")
                )
            })
            .collect();
        format!(r#"{{"type":"Word","metadata":{{"source":"QQ Music"}},"lyrics":[{}]}}"#, entries.join(","))
    }

    #[test]
    fn qq_word_timing_of_a_russian_song_is_dropped_with_the_credits() {
        let json = qq(&[
            ("Lyrics by：Еремин Василий Сергеевич", 0),
            ("Composed by：Еремин Василий Сергеевич", 500),
            ("Ты мой лёд ", 12_000),
            ("И я таю ", 15_000),
        ]);
        let text = serde_json::from_str::<Payload>(&json).unwrap().text().unwrap();
        assert_eq!(text.provider.as_deref(), Some("QQ Music"));
        assert!(text.words_dropped);
        let got: Vec<(&str, u64)> = text.lines.iter().map(|l| (l.text.as_str(), l.start.as_millis() as u64)).collect();
        assert_eq!(got, [("Ты мой лёд ", 12_000), ("И я таю ", 15_000)]);
        assert!(text.lines.iter().all(|l| l.words.is_empty()));
        assert_eq!(nikgob_core::lyrics::LyricsSync::of(&text.lines), Some(nikgob_core::lyrics::LyricsSync::Line));
    }

    #[test]
    fn qq_word_timing_of_a_chinese_song_stays() {
        let json = qq(&[("作词 : 周杰伦", 0), ("作曲：周杰伦", 300), ("窗外的 麻雀 ", 20_000), ("在电线杆上 多嘴 ", 24_000)]);
        let text = serde_json::from_str::<Payload>(&json).unwrap().text().unwrap();
        assert!(!text.words_dropped);
        assert_eq!(text.lines.len(), 2, "no credits: {:?}", text.lines);
        assert!(text.lines.iter().all(LyricLine::is_word_synced));
    }

    #[test]
    fn other_providers_keep_their_words_and_lose_credits() {
        let json = r#"{"type":"Word","metadata":{"source":"Apple"},"lyrics":[{"time":0,"duration":500,"text":"Written by: Somebody"},{"time":1000,"duration":1000,"text":"Hello ","syllabus":[{"time":1000,"duration":400,"text":"Hel"},{"time":1400,"duration":600,"text":"lo "}]}]}"#;
        let text = serde_json::from_str::<Payload>(json).unwrap().text().unwrap();
        assert!(!text.words_dropped);
        assert_eq!(text.lines.len(), 1);
        assert_eq!(text.lines[0].words.len(), 2);
        // Not a credit: a sung line that mentions one.
        assert!(!is_credit_line("Producer of my dreams"));
        assert!(is_credit_line("  PRODUCER : X"));
        assert!(is_credit_line("编曲：X"));
    }

    #[test]
    fn an_unknown_timing_type_with_line_times_reads_as_line_timing() {
        let payload: Payload = serde_json::from_str(r#"{"type":"Static","lyrics":[{"time":2000,"duration":1500,"text":"Второй"},{"time":500,"duration":1500,"text":"Первый"}],"metadata":{"source":"Apple"}}"#).unwrap();
        let t = payload.text().unwrap();
        assert_eq!(t.plain, None);
        assert_eq!(t.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Первый", "Второй"]);
        assert_eq!(t.lines[0].start, Duration::from_millis(500));
        assert!(t.lines.iter().all(|l| l.words.is_empty()));
    }

    #[test]
    fn an_unknown_timing_type_without_times_is_a_plain_text() {
        let payload: Payload = serde_json::from_str(r#"{"type":"None","lyrics":[{"text":"Раз"},{"time":0,"duration":0,"text":"Два"},{"text":"Composed by：X"},{"text":" "}]}"#).unwrap();
        let t = payload.text().unwrap();
        assert!(t.lines.is_empty());
        assert_eq!(t.plain.as_deref(), Some("Раз\nДва"));
    }

    #[test]
    fn durations_without_starts_are_no_timing() {
        let payload: Payload = serde_json::from_str(r#"{"type":"Static","lyrics":[{"duration":1000,"text":"First"},{"duration":1000,"text":"Second"}]}"#).unwrap();
        let t = payload.text().unwrap();
        assert!(t.lines.is_empty());
        assert_eq!(t.plain.as_deref(), Some("First\nSecond"));
        // A given 0 of the first line stays its start.
        let payload: Payload = serde_json::from_str(r#"{"type":"Static","lyrics":[{"time":0,"duration":900,"text":"First"},{"time":1000,"duration":900,"text":"Second"}]}"#).unwrap();
        let t = payload.text().unwrap();
        assert_eq!(t.lines.iter().map(|l| l.start.as_millis()).collect::<Vec<_>>(), [0, 1000]);
    }

    #[test]
    fn an_unknown_timing_type_with_syllables_keeps_the_words() {
        let payload: Payload = serde_json::from_str(r#"{"type":"Karaoke","lyrics":[{"time":1000,"duration":1000,"text":"ab","syllabus":[{"time":1000,"duration":400,"text":"a"},{"time":1400,"duration":600,"text":"b"}]}]}"#).unwrap();
        let t = payload.text().unwrap();
        assert_eq!(t.lines[0].words.len(), 2);
    }

    #[test]
    fn line_timing_and_background() {
        let payload: Payload = serde_json::from_str(r#"{"type":"Line","lyrics":[{"time":1000,"duration":1200,"text":"Oh","isBackground":true,"element":{"singer":"v1"},"translation":"О"}]}"#).unwrap();
        let line = &payload.lines().unwrap()[0];
        assert!(line.words.is_empty() && line.background && !line.duet);
        assert_eq!(line.end, Some(Duration::from_millis(2200)));
        assert_eq!(line.translation.as_deref(), Some("О"));
    }

    fn test_http() -> Http {
        Http::new(&crate::MetadataConfig::new("tests@example.invalid"))
            .unwrap()
            .with_rate_limits(crate::RateLimits::unlimited())
            .with_retry_policy(crate::RetryPolicy {
                max_attempts: 1,
                base_delay: Duration::from_millis(1),
                max_delay: Duration::from_millis(1),
            })
    }

    #[tokio::test]
    async fn all_mirrors_cooling_down_make_no_request() {
        let server = wiremock::MockServer::start().await;
        let client = LyricsPlus::with_base_url(test_http(), &server.uri()).unwrap();
        client.mark_host_down(0, Instant::now());
        assert!(client.find("artist", "title", None, None).await.is_err());
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn with_base_urls_rejects_empty_list() {
        assert!(matches!(
            LyricsPlus::with_base_urls(test_http(), &[]),
            Err(MetadataError::InvalidArgument(_))
        ));
    }

    #[tokio::test]
    async fn mirrors_fail_over_on_502_and_network_errors_but_not_404_or_429() {
        use wiremock::matchers::{path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let ok_body = serde_json::json!({
            "type": "Line",
            "lyrics": [{"time": 1000, "duration": 500, "text": "Hi"}]
        });

        for status in [502u16, 503, 404, 429] {
            let primary = MockServer::start().await;
            let mirror = MockServer::start().await;
            Mock::given(path("/v2/lyrics/get"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&primary)
                .await;
            Mock::given(path("/v2/lyrics/get"))
                .and(query_param("artist", "Artist"))
                .and(query_param("title", "Song"))
                .respond_with(ResponseTemplate::new(200).set_body_json(ok_body.clone()))
                .expect(if status >= 500 { 1 } else { 0 })
                .mount(&mirror)
                .await;
            let client =
                LyricsPlus::with_base_urls(test_http(), &[&primary.uri(), &mirror.uri()]).unwrap();
            let res = client.find("Artist", "Song", None, None).await;
            match status {
                404 => assert!(res.unwrap().is_none()),
                429 => assert!(matches!(res, Err(MetadataError::RateLimited(_)))),
                _ => assert_eq!(res.unwrap().unwrap()[0].text, "Hi"),
            }
        }

        // Failover through multiple mirrors when first mirror also returns 502.
        let primary = MockServer::start().await;
        let mirror1 = MockServer::start().await;
        let mirror2 = MockServer::start().await;
        Mock::given(path("/v2/lyrics/get"))
            .respond_with(ResponseTemplate::new(502))
            .expect(1)
            .mount(&primary)
            .await;
        Mock::given(path("/v2/lyrics/get"))
            .respond_with(ResponseTemplate::new(502))
            .expect(1)
            .mount(&mirror1)
            .await;
        Mock::given(path("/v2/lyrics/get"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok_body.clone()))
            .expect(1)
            .mount(&mirror2)
            .await;
        let client = LyricsPlus::with_base_urls(
            test_http(),
            &[&primary.uri(), &mirror1.uri(), &mirror2.uri()],
        )
        .unwrap();
        assert_eq!(
            client.find("Artist", "Song", None, None).await.unwrap().unwrap()[0].text,
            "Hi"
        );

        // Transport failure on primary fails over to mirror.
        let mirror = MockServer::start().await;
        Mock::given(path("/v2/lyrics/get"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok_body))
            .expect(1)
            .mount(&mirror)
            .await;
        let client =
            LyricsPlus::with_base_urls(test_http(), &["http://127.0.0.1:9/", &mirror.uri()])
                .unwrap();
        assert_eq!(
            client.find("Artist", "Song", None, None).await.unwrap().unwrap()[0].text,
            "Hi"
        );
    }

    #[tokio::test]
    async fn keeps_primary_failure_when_mirrors_fail_or_have_nothing() {
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        for mirror_status in [404u16, 502] {
            let primary = MockServer::start().await;
            let mirror = MockServer::start().await;
            Mock::given(path("/v2/lyrics/get"))
                .respond_with(ResponseTemplate::new(502))
                .expect(1)
                .mount(&primary)
                .await;
            Mock::given(path("/v2/lyrics/get"))
                .respond_with(ResponseTemplate::new(mirror_status))
                .expect(1)
                .mount(&mirror)
                .await;
            let client =
                LyricsPlus::with_base_urls(test_http(), &[&primary.uri(), &mirror.uri()]).unwrap();
            let res = client.find("Artist", "Song", None, None).await;
            assert!(
                matches!(res, Err(MetadataError::Status { status: 502, .. })),
                "mirror {mirror_status}: {res:?}"
            );
        }

        let mirror = MockServer::start().await;
        Mock::given(path("/v2/lyrics/get"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&mirror)
            .await;
        let client =
            LyricsPlus::with_base_urls(test_http(), &["http://127.0.0.1:9/", &mirror.uri()])
                .unwrap();
        assert!(matches!(
            client.find("Artist", "Song", None, None).await,
            Err(MetadataError::Network(_))
        ));
    }

    #[tokio::test]
    async fn mirror_502_beats_primary_network_error_and_broken_host_cools_down() {
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // Primary network error + mirror 502 must surface HTTP 502 so Pauses
        // records a refusal instead of Verdict::Unknown.
        let bad_mirror = MockServer::start().await;
        Mock::given(path("/v2/lyrics/get"))
            .respond_with(ResponseTemplate::new(502))
            .expect(1)
            .mount(&bad_mirror)
            .await;
        let client =
            LyricsPlus::with_base_urls(test_http(), &["http://127.0.0.1:9/", &bad_mirror.uri()])
                .unwrap();
        let err = client.find("Artist", "Song", None, None).await;
        assert!(
            matches!(err, Err(MetadataError::Status { status: 502, .. })),
            "expected mirror 502 to surface, got {err:?}"
        );
        assert_eq!(crate::pause::Verdict::of(&err), crate::pause::Verdict::Refused);

        // Once primary fails with 502 and mirror succeeds, the next call skips
        // the cooled-down primary and hits the healthy mirror directly.
        let primary = MockServer::start().await;
        let mirror = MockServer::start().await;
        let ok_body = serde_json::json!({
            "type": "Line",
            "lyrics": [{"time": 1000, "duration": 500, "text": "Hi"}]
        });
        Mock::given(path("/v2/lyrics/get"))
            .respond_with(ResponseTemplate::new(502))
            .expect(1)
            .mount(&primary)
            .await;
        Mock::given(path("/v2/lyrics/get"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok_body))
            .expect(2)
            .mount(&mirror)
            .await;
        let client =
            LyricsPlus::with_base_urls(test_http(), &[&primary.uri(), &mirror.uri()]).unwrap();
        assert_eq!(client.find("Artist", "Song", None, None).await.unwrap().unwrap()[0].text, "Hi");
        assert_eq!(client.find("Artist", "Song", None, None).await.unwrap().unwrap()[0].text, "Hi");
    }

    #[tokio::test]
    async fn http_402_cools_down_host_and_sanitizes_multiline_body() {
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let dead = MockServer::start().await;
        let mirror = MockServer::start().await;
        let ok_body = serde_json::json!({
            "type": "Line",
            "lyrics": [{"time": 1000, "duration": 500, "text": "Ok"}]
        });
        Mock::given(path("/v2/lyrics/get"))
            .respond_with(
                ResponseTemplate::new(402)
                    .set_body_string("Payment required\n\n    DEPLOYMENT_DISABLED\n\n    fra1::xyz"),
            )
            .expect(1)
            .mount(&dead)
            .await;
        Mock::given(path("/v2/lyrics/get"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok_body))
            .expect(2)
            .mount(&mirror)
            .await;

        let client =
            LyricsPlus::with_base_urls(test_http(), &[&dead.uri(), &mirror.uri()]).unwrap();
        // First call fails over from 402 to mirror and cools down the 402 host.
        assert_eq!(client.find("Artist", "Song", None, None).await.unwrap().unwrap()[0].text, "Ok");
        // Second call skips the cooled-down 402 host (`dead` expects exactly 1 hit).
        assert_eq!(client.find("Artist", "Song", None, None).await.unwrap().unwrap()[0].text, "Ok");

        // Multi-line HTML/Vercel bodies collapse to a single short line.
        let single = single_line_excerpt("Payment required\n\n   DEPLOYMENT_DISABLED\n   abc", 120);
        assert!(!single.contains('\n'));
        assert_eq!(single, "Payment required DEPLOYMENT_DISABLED abc");

        // Dead TLS-broken atomix.one mirror is no longer in defaults.
        assert!(!DEFAULT_BASES.iter().any(|u| u.contains("atomix.one")));

        // Raw HTML error pages collapse cleanly instead of dumping doctype/markup.
        assert_eq!(
            summarize_error_body(
                "<!doctype html>\n<!--[if lt IE 7]> <html class=\"no-js ie6 oldie\" lang=\"en-US\"> <![endif]-->",
                120
            ),
            "HTML error page"
        );
        assert_eq!(
            summarize_error_body(
                "<html><head><title>  502 Bad\nGateway </title></head><body>oops</body></html>",
                120
            ),
            "502 Bad Gateway"
        );
    }
}
