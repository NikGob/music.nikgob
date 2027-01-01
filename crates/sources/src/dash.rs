//! MPEG-DASH FLAC remuxer shared by Tidal sources ([`crate::tidal`] and
//! [`crate::junkyard`]): parses a static MPD, picks the best unencrypted FLAC
//! `<Representation>` (24-bit hi-res over CD FLAC, skipping AAC and Dolby
//! Atmos tiers), fetches its init segment (`ftyp` + `moov` carrying the FLAC
//! `dfLa` metadata blocks) and numbered media segments (`mdat` FLAC frames),
//! and writes a plain `.flac` without decoding anything.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use futures_util::{StreamExt, stream};

use nikgob_core::source::{Progress, SourceError};
use tokio::io::AsyncWriteExt as _;

use crate::http::{
    BOT_CHECK, MAX_FILE, MAX_SEGMENT_BYTES, MAX_TEXT_BYTES, PAGE_TIMEOUT, is_bot_check, is_daily_limit,
    read_bytes_capped, read_text_capped, unreachable, until_utc_midnight,
};

/// A track's manifest is a few hundred segments; a timeline that names
/// more than this is not one.
const MOST_SEGMENTS: u64 = 10_000;
/// Transient CDN segment retries allowed for one track at most.
const MAX_SEGMENT_RETRIES: u32 = 3;
/// Pause before retrying a single transient CDN segment error.
const SEGMENT_RETRY_WAIT: Duration = Duration::from_secs(1);

/// What a static FLAC MPD says to fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub init: String,
    /// The media template, with `$Number$` (or `$Number%0Nd$`) in it.
    pub media: String,
    pub start: u64,
    pub count: u64,
    /// The file's size as the MPD estimates it (bandwidth × duration).
    pub total: Option<u64>,
}

impl Plan {
    pub fn of(mpd: &[u8]) -> Result<Self, SourceError> {
        let text = std::str::from_utf8(mpd).map_err(|e| SourceError::Parse(format!("the MPD: {e}")))?;
        let picked = best_flac(text)?;
        let rep_id = attr(picked.head, "id").unwrap_or_default();
        let init_raw = attr(picked.body, "initialization")
            .or_else(|| attr(&picked.shared, "initialization"))
            .ok_or_else(|| SourceError::Parse("an MPD without an initialization".into()))?;
        let media_raw = attr(picked.body, "media")
            .or_else(|| attr(&picked.shared, "media"))
            .ok_or_else(|| SourceError::Parse("an MPD without media segments".into()))?;
        let start: u64 = attr(picked.body, "startNumber")
            .or_else(|| attr(&picked.shared, "startNumber"))
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        let timeline = between(picked.body, "<SegmentTimeline>", "</SegmentTimeline>")
            .or_else(|| between(&picked.shared, "<SegmentTimeline>", "</SegmentTimeline>"))
            .ok_or_else(|| SourceError::Parse("an MPD without a segment timeline".into()))?;
        let count = segments(timeline)?;
        if count == 0 {
            return Err(SourceError::Parse("an MPD with no segment".into()));
        }
        if start.checked_add(count).is_none() {
            return Err(SourceError::Parse("a segment numbering that does not fit".into()));
        }
        let base = base_url_of(picked.body).or(picked.base.as_deref());
        let init = resolve_url(base, init_raw, rep_id);
        let media = resolve_url(base, media_raw, rep_id);
        let total = attr(picked.head, "bandwidth")
            .and_then(|v| v.parse::<u64>().ok())
            .zip(duration_secs(text))
            .map(|(bandwidth, secs)| (bandwidth as f64 * secs / 8.0) as u64);
        Ok(Self { init, media, start, count, total })
    }

    /// The URL of the `n`th segment (from 0).
    pub fn segment(&self, n: u64) -> String {
        format_number(&self.media, self.start.saturating_add(n))
    }
}

struct Picked<'a> {
    head: &'a str,
    body: &'a str,
    /// Enclosing `<AdaptationSet>` content outside any `<Representation>`.
    shared: String,
    /// Inherited `<BaseURL>` from the MPD or `<AdaptationSet>`.
    base: Option<String>,
}

/// The best unencrypted FLAC `<Representation>` in an MPD. Adaptive
/// manifests list AAC tiers ahead of FLAC and CD FLAC ahead of 24-bit FLAC,
/// so non-FLAC and DRM-protected representations are skipped and the
/// highest `(bit depth, sample rate, bandwidth)` FLAC wins.
fn best_flac(text: &str) -> Result<Picked<'_>, SourceError> {
    let mpd_prefix = text.find("<AdaptationSet").map_or("", |at| &text[..at]);
    let mpd_base = base_url_of(mpd_prefix);
    let sets = elements(text, "AdaptationSet");
    let sets: Vec<(&str, &str)> = if sets.is_empty() { vec![("", text)] } else { sets };

    let mut best: Option<((u32, u32, u64), Picked<'_>)> = None;
    let mut saw_encrypted = false;

    for (set_head, set_body) in sets {
        let shared = without_elements(set_body, "Representation");
        let set_encrypted = has_content_protection(&shared);
        let set_base = base_url_of(&shared).or(mpd_base).map(str::to_owned);
        for (rep_head, rep_body) in elements(set_body, "Representation") {
            let codecs = attr(rep_head, "codecs").or_else(|| attr(set_head, "codecs"));
            if !codecs.is_some_and(|c| c.eq_ignore_ascii_case("flac")) {
                continue;
            }
            if set_encrypted || has_content_protection(rep_body) {
                saw_encrypted = true;
                continue;
            }
            let rank = flac_rank(rep_head);
            if best.as_ref().is_none_or(|(b, _)| rank >= *b) {
                best = Some((
                    rank,
                    Picked { head: rep_head, body: rep_body, shared: shared.clone(), base: set_base.clone() },
                ));
            }
        }
    }

    match best {
        Some((_, picked)) => Ok(picked),
        None if saw_encrypted => Err(SourceError::Parse("an encrypted DASH stream".into())),
        None => Err(SourceError::Parse("an MPD without a FLAC representation".into())),
    }
}

/// Every non-self-closing `<name ...>...</name>` in `text`: `(open tag attrs, body)`.
fn elements<'a>(text: &'a str, name: &str) -> Vec<(&'a str, &'a str)> {
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(&open) {
        let after = &rest[at + open.len()..];
        let Some(first) = after.as_bytes().first() else { break };
        if !first.is_ascii_whitespace() && *first != b'>' {
            rest = after;
            continue;
        }
        let Some(gt) = after.find('>') else { break };
        let head = &after[..gt];
        if head.ends_with('/') {
            rest = &after[gt + 1..];
            continue;
        }
        let tail = &after[gt + 1..];
        let Some(end) = tail.find(&close) else { break };
        out.push((head, &tail[..end]));
        rest = &tail[end + close.len()..];
    }
    out
}

/// `text` with every `<name ...>...</name>` (and `<name .../>`) removed, so
/// parent-level tags are read without colliding with child elements.
fn without_elements(text: &str, name: &str) -> String {
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(&open) {
        let after = &rest[at + open.len()..];
        let Some(first) = after.as_bytes().first() else {
            out.push_str(rest);
            return out;
        };
        if !first.is_ascii_whitespace() && *first != b'>' {
            out.push_str(&rest[..at + open.len()]);
            rest = after;
            continue;
        }
        out.push_str(&rest[..at]);
        let Some(gt) = after.find('>') else { return out };
        if after[..gt].ends_with('/') {
            rest = &after[gt + 1..];
            continue;
        }
        let tail = &after[gt + 1..];
        let Some(end) = tail.find(&close) else { return out };
        rest = &tail[end + close.len()..];
    }
    out.push_str(rest);
    out
}

fn has_content_protection(xml: &str) -> bool {
    const TAG: &str = "<ContentProtection";
    let mut rest = xml;
    while let Some(at) = rest.find(TAG) {
        let after = &rest[at + TAG.len()..];
        if after.as_bytes().first().is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/') {
            return true;
        }
        rest = after;
    }
    false
}

fn base_url_of(xml: &str) -> Option<&str> {
    const OPEN: &str = "<BaseURL";
    const CLOSE: &str = "</BaseURL>";
    let mut rest = xml;
    while let Some(at) = rest.find(OPEN) {
        let after = &rest[at + OPEN.len()..];
        let first = *after.as_bytes().first()?;
        if !first.is_ascii_whitespace() && first != b'>' {
            rest = after;
            continue;
        }
        let gt = after.find('>')?;
        if after[..gt].ends_with('/') {
            rest = &after[gt + 1..];
            continue;
        }
        let tail = &after[gt + 1..];
        let end = tail.find(CLOSE)?;
        let url = tail[..end].trim();
        if !url.is_empty() {
            return Some(url);
        }
        rest = &tail[end + CLOSE.len()..];
    }
    None
}

fn resolve_url(base: Option<&str>, raw: &str, rep_id: &str) -> String {
    let url = unescape(raw).replace("$RepresentationID$", rep_id);
    if url.starts_with("http://") || url.starts_with("https://") {
        return url;
    }
    match base.map(unescape) {
        Some(b) if !b.is_empty() => format!("{}/{}", b.trim_end_matches('/'), url.trim_start_matches('/')),
        _ => url,
    }
}

/// Replaces `$Number$` and zero-padded `$Number%0Nd$` with `number`.
fn format_number(template: &str, number: u64) -> String {
    let mut out = template.replace("$Number$", &number.to_string());
    while let Some(at) = out.find("$Number%0") {
        let after = &out[at + 9..];
        let Some(d) = after.find("d$") else { break };
        let Ok(width) = after[..d].parse::<usize>() else { break };
        let formatted = format!("{number:0width$}", width = width.min(20));
        out.replace_range(at..at + 9 + d + 2, &formatted);
    }
    out
}

/// Ordering key `(bit depth, sample rate, bandwidth)` of a FLAC
/// `<Representation>` tag. Tidal names ids `FLAC,44100,16` or
/// `FLAC_HIRES,96000,24`; when an id omits those fields, `audioSamplingRate`
/// and `bandwidth` still rank the stream.
fn flac_rank(head: &str) -> (u32, u32, u64) {
    let id = attr(head, "id").unwrap_or_default();
    let mut parts = id.split(',');
    let kind = parts.next().unwrap_or_default();
    let id_rate = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let id_bits = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or_else(|| if kind.to_ascii_uppercase().contains("HIRES") { 24 } else { 0 });
    let rate = attr(head, "audioSamplingRate").and_then(|s| s.parse::<u32>().ok()).unwrap_or(id_rate);
    let bandwidth = attr(head, "bandwidth").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    (id_bits, rate, bandwidth)
}

/// The value of the attribute `name` in `text`: `name="…"` after the
/// whitespace that separates it from the tag or the attribute before it, so
/// an attribute that merely ends in the same letters is not it.
pub(crate) fn attr<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let mut offset = 0;
    while let Some(found) = text[offset..].find(&needle) {
        let pos = offset + found;
        if pos > 0 && text.as_bytes()[pos - 1].is_ascii_whitespace() {
            let at = pos + needle.len();
            let end = text[at..].find('"')?;
            return Some(&text[at..at + end]);
        }
        offset = pos + needle.len();
    }
    None
}

/// What sits between `open` and the next `close`.
fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let at = text.find(open)? + open.len();
    let end = text[at..].find(close)?;
    Some(&text[at..at + end])
}

/// How many segments a `SegmentTimeline` names: each `<S>` is one, plus its
/// `r` repeats. A repeat that is not a number, or a timeline longer than
/// [`MOST_SEGMENTS`], is a shape this does not read.
fn segments(timeline: &str) -> Result<u64, SourceError> {
    let mut count = 0u64;
    let mut rest = timeline;
    while let Some(at) = rest.find("<S ") {
        let Some(end) = rest[at..].find('>') else { break };
        let tag = &rest[at..at + end];
        let repeats = match attr(tag, "r") {
            Some(v) => v.parse::<u64>().map_err(|_| SourceError::Parse(format!("a segment repeat: {v}")))?,
            None => 0,
        };
        let one = repeats.checked_add(1).ok_or_else(|| SourceError::Parse("a segment repeat: too many".into()))?;
        count = count
            .checked_add(one)
            .filter(|n| *n <= MOST_SEGMENTS)
            .ok_or_else(|| SourceError::Parse("a timeline of too many segments".into()))?;
        rest = &rest[at + end..];
    }
    Ok(count)
}

/// `PT2M41.25S` → 161.25 seconds.
pub(crate) fn duration_secs(text: &str) -> Option<f64> {
    let rest = attr(text, "mediaPresentationDuration")?.strip_prefix("PT")?;
    let mut total = 0.0;
    let mut number = String::new();
    for c in rest.chars() {
        match c {
            '0'..='9' | '.' => number.push(c),
            'H' => {
                total += number.parse::<f64>().ok()? * 3600.0;
                number.clear();
            }
            'M' => {
                total += number.parse::<f64>().ok()? * 60.0;
                number.clear();
            }
            'S' => {
                total += number.parse::<f64>().ok()?;
                number.clear();
            }
            _ => return None,
        }
    }
    Some(total)
}

/// The XML escapes an attribute value carries.
fn unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'")
}

/// The payload of the first box of `kind` in `data` (a list of boxes).
pub(crate) fn box_of<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    let mut at = 0usize;
    while at + 8 <= data.len() {
        let size = u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
        let name = &data[at + 4..at + 8];
        let (header, size) = match size {
            0 => (8, data.len() - at),
            1 => {
                let large = u64::from_be_bytes(data.get(at + 8..at + 16)?.try_into().ok()?);
                (16, usize::try_from(large).ok()?)
            }
            n => (8, n),
        };
        // A size the file cannot hold is not a box: a largesize of
        // `u64::MAX` must not wrap the walk into itself.
        let end = at.checked_add(size)?;
        if size < header || end > data.len() {
            return None;
        }
        if name == kind.as_slice() {
            return Some(&data[at + header..end]);
        }
        at = end;
    }
    None
}

/// The head of the `.flac`: `fLaC` and the metadata blocks the init
/// segment's `dfLa` box carries (STREAMINFO first).
pub(crate) fn flac_header(init: &[u8]) -> Result<Vec<u8>, SourceError> {
    let missing = |what: &str| SourceError::Parse(format!("the init segment has no {what}"));
    let moov = box_of(init, b"moov").ok_or_else(|| missing("moov"))?;
    let trak = box_of(moov, b"trak").ok_or_else(|| missing("trak"))?;
    let mdia = box_of(trak, b"mdia").ok_or_else(|| missing("mdia"))?;
    let minf = box_of(mdia, b"minf").ok_or_else(|| missing("minf"))?;
    let stbl = box_of(minf, b"stbl").ok_or_else(|| missing("stbl"))?;
    let stsd = box_of(stbl, b"stsd").ok_or_else(|| missing("stsd"))?;
    // A FullBox: version and flags, then the entry count.
    let entries = stsd.get(8..).ok_or_else(|| missing("stsd entries"))?;
    let entry = box_of(entries, b"fLaC").ok_or_else(|| missing("fLaC sample entry"))?;
    // The audio sample entry's own fields, before its child boxes.
    let children = entry.get(28..).ok_or_else(|| missing("fLaC sample entry fields"))?;
    let dfla = box_of(children, b"dfLa").ok_or_else(|| missing("dfLa"))?;
    // A FullBox: version and flags, then the FLAC metadata blocks.
    let blocks = dfla.get(4..).ok_or_else(|| missing("dfLa blocks"))?;
    let mut out = Vec::with_capacity(4 + blocks.len());
    out.extend_from_slice(b"fLaC");
    out.extend_from_slice(blocks);
    Ok(out)
}

/// The FLAC frames of one media segment: its `mdat` payload.
fn frames(segment: &[u8]) -> Result<&[u8], SourceError> {
    box_of(segment, b"mdat").ok_or_else(|| SourceError::Parse("a segment without mdat".into()))
}

fn transient_segment(e: &SourceError) -> bool {
    match e {
        SourceError::Unreachable(s) if s.contains("timed out") => true,
        SourceError::Http { status } => matches!(status, 502..=504),
        _ => false,
    }
}

async fn fetch_segment_with_token(
    http: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    retries_left: &AtomicU32,
) -> Result<impl std::ops::Deref<Target = [u8]> + use<>, SourceError> {
    match read_bytes(http, url, token).await {
        Ok(b) => Ok(b),
        Err(e) if transient_segment(&e)
            && retries_left.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)).is_ok() =>
        {
            tokio::time::sleep(SEGMENT_RETRY_WAIT).await;
            read_bytes(http, url, token).await
        }
        Err(e) => Err(e),
    }
}

/// The `.flac` of `plan` into `dest`, through a `.part` file renamed when
/// whole.
pub async fn write_flac(http: &reqwest::Client, plan: &Plan, dest: &Path, progress: &Progress) -> Result<PathBuf, SourceError> {
    let io = |e: std::io::Error| SourceError::Io(e.to_string());
    let retries = AtomicU32::new(MAX_SEGMENT_RETRIES);
    let init = fetch_segment_with_token(http, &plan.init, None, &retries).await?;
    let header = flac_header(&init)?;
    if let Some(dir) = dest.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(io)?;
    }
    let part = dest.with_extension("flac.part");
    let file = tokio::fs::File::create(&part).await.map_err(io)?;
    let mut file = tokio::io::BufWriter::with_capacity(256 * 1024, file);
    let mut done = header.len() as u64;
    let result: Result<(), SourceError> = async {
        file.write_all(&header).await.map_err(io)?;
        progress(done, plan.total);
        let budget = &retries;
        let mut media = stream::iter(0..plan.count)
            .map(|n| async move {
                let url = plan.segment(n);
                fetch_segment_with_token(http, &url, None, budget).await
            })
            .buffered(4);
        while let Some(segment) = media.next().await {
            let segment = segment?;
            let payload = frames(&segment)?;
            done = done.saturating_add(payload.len() as u64);
            if done > MAX_FILE {
                return Err(SourceError::Parse("the file is too large".into()));
            }
            file.write_all(payload).await.map_err(io)?;
            progress(done, plan.total);
        }
        file.flush().await.map_err(io)?;
        Ok(())
    }
    .await;
    drop(file);
    if let Err(e) = result {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e);
    }
    tokio::fs::rename(&part, dest).await.map_err(io)?;
    Ok(dest.to_owned())
}

/// Remuxes an explicit list of `(url, optional bearer token)` DASH segments
/// (segment 0 = `ftyp`+`moov`/`dfLa` init segment, remaining = `mdat` FLAC
/// frame segments) into a plain `.flac` at `dest`.
pub async fn write_flac_segments(
    http: &reqwest::Client,
    segments: &[(String, Option<String>)],
    total: Option<u64>,
    dest: &Path,
    progress: &Progress,
) -> Result<PathBuf, SourceError> {
    let Some(((init_url, init_tok), media)) = segments.split_first() else {
        return Err(SourceError::Parse("no DASH segments to fetch".into()));
    };
    if media.is_empty() {
        return Err(SourceError::Parse("DASH segment list has no media segments".into()));
    }
    if media.len() as u64 > MOST_SEGMENTS {
        return Err(SourceError::Parse("a timeline of too many segments".into()));
    }
    let io = |e: std::io::Error| SourceError::Io(e.to_string());
    let retries = AtomicU32::new(MAX_SEGMENT_RETRIES);
    let init = fetch_segment_with_token(http, init_url, init_tok.as_deref(), &retries).await?;
    let header = flac_header(&init)?;
    if let Some(dir) = dest.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(io)?;
    }
    let part = dest.with_extension("flac.part");
    let file = tokio::fs::File::create(&part).await.map_err(io)?;
    let mut file = tokio::io::BufWriter::with_capacity(256 * 1024, file);
    let mut done = header.len() as u64;
    let result: Result<(), SourceError> = async {
        file.write_all(&header).await.map_err(io)?;
        progress(done, total);
        let mut pending = stream::iter(0..media.len())
            .map(|i| {
                let (url, tok) = &media[i];
                fetch_segment_with_token(http, url, tok.as_deref(), &retries)
            })
            .buffered(4);
        while let Some(segment) = pending.next().await {
            let segment = segment?;
            let payload = frames(&segment)?;
            done = done.saturating_add(payload.len() as u64);
            if done > MAX_FILE {
                return Err(SourceError::Parse("the file is too large".into()));
            }
            file.write_all(payload).await.map_err(io)?;
            progress(done, total);
        }
        file.flush().await.map_err(io)?;
        Ok(())
    }
    .await;
    drop(file);
    if let Err(e) = result {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e);
    }
    tokio::fs::rename(&part, dest).await.map_err(io)?;
    Ok(dest.to_owned())
}

/// A bot check, a daily quota, a wait asked for, or the status.
pub(crate) fn classify(status: reqwest::StatusCode, body: &str, retry_after: Option<Duration>) -> SourceError {
    if is_bot_check(status, body) {
        return SourceError::Blocked(BOT_CHECK.into());
    }
    if is_daily_limit(status, body) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        return SourceError::RateLimited { retry_after: Some(until_utc_midnight(now)) };
    }
    match status {
        reqwest::StatusCode::TOO_MANY_REQUESTS => SourceError::RateLimited { retry_after },
        s => SourceError::Http { status: s.as_u16() },
    }
}

/// The bytes of `url` (a segment, an MPD), with a bearer token when given.
pub(crate) async fn read_bytes(http: &reqwest::Client, url: &str, token: Option<&str>) -> Result<impl std::ops::Deref<Target = [u8]> + AsRef<[u8]> + use<>, SourceError> {
    let mut req = http.get(url).timeout(PAGE_TIMEOUT);
    if let Some(token) = token {
        req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let resp = req.send().await.map_err(unreachable)?;
    let status = resp.status();
    if !status.is_success() {
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let body = read_text_capped(resp, MAX_TEXT_BYTES).await.unwrap_or_default();
        return Err(classify(status, &body, retry_after));
    }
    read_bytes_capped(resp, MAX_SEGMENT_BYTES).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::http::client;

    const MPD: &str = r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT2M41.25S"><Period id="0"><AdaptationSet id="0" contentType="audio" mimeType="audio/mp4"><Representation id="FLAC,44100,16" codecs="flac" bandwidth="838204" audioSamplingRate="44100"><AudioChannelConfiguration schemeIdUri="urn:mpeg:dash:23003:3:audio_channel_configuration:2011" value="2"/><SegmentTemplate timescale="44100" initialization="https://sp-ad-fa.audio.tidal.com/mediatracks/GisI/0.mp4?token=1795206429~L21l&amp;info=UExB" media="https://sp-ad-fa.audio.tidal.com/mediatracks/GisI/$Number$.mp4?token=1795206429~L21l&amp;info=UExB" startNumber="1"><SegmentTimeline><S d="176128" r="39"/><S d="66005"/></SegmentTimeline></SegmentTemplate></Representation></AdaptationSet></Period></MPD>"#;

    fn mpd(init: &str, media: &str, segments: &str) -> String {
        format!(
            r#"<MPD type="static" mediaPresentationDuration="PT0M2S"><Period><AdaptationSet><Representation id="FLAC,44100,16" codecs="flac" bandwidth="1000"><SegmentTemplate timescale="44100" initialization="{init}" media="{media}" startNumber="1"><SegmentTimeline>{segments}</SegmentTimeline></SegmentTemplate></Representation></AdaptationSet></Period></MPD>"#
        )
    }

    fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn init_segment() -> Vec<u8> {
        let mut streaminfo = vec![0x80, 0x00, 0x00, 0x22];
        streaminfo.extend_from_slice(&[0x11; 34]);
        let mut dfla = vec![0u8; 4];
        dfla.extend_from_slice(&streaminfo);
        let mut entry = vec![0u8; 28];
        entry.extend_from_slice(&boxed(b"dfLa", &dfla));
        let mut stsd = vec![0u8; 8];
        stsd.extend_from_slice(&boxed(b"fLaC", &entry));
        let stbl = boxed(b"stbl", &boxed(b"stsd", &stsd));
        let minf = boxed(b"minf", &stbl);
        let mdia = boxed(b"mdia", &minf);
        let trak = boxed(b"trak", &mdia);
        let mut out = boxed(b"ftyp", b"isom");
        out.extend_from_slice(&boxed(b"moov", &trak));
        out
    }

    fn media_segment(frames: &[u8]) -> Vec<u8> {
        let mut out = boxed(b"moof", b"mfhd");
        out.extend_from_slice(&boxed(b"mdat", frames));
        out
    }

    fn progress() -> Progress {
        Arc::new(|_, _| {})
    }

    #[test]
    fn the_mpd_names_the_init_and_every_segment() {
        let plan = Plan::of(MPD.as_bytes()).unwrap();
        assert_eq!(plan.init, "https://sp-ad-fa.audio.tidal.com/mediatracks/GisI/0.mp4?token=1795206429~L21l&info=UExB");
        assert_eq!(plan.count, 41, "40 repeats and one");
        assert_eq!(plan.start, 1);
        assert_eq!(
            plan.segment(0),
            "https://sp-ad-fa.audio.tidal.com/mediatracks/GisI/1.mp4?token=1795206429~L21l&info=UExB"
        );
        assert_eq!(
            plan.segment(40),
            "https://sp-ad-fa.audio.tidal.com/mediatracks/GisI/41.mp4?token=1795206429~L21l&info=UExB"
        );
        assert_eq!(plan.total, Some((838_204.0 * 161.25 / 8.0) as u64), "the estimate of the size");
        assert_eq!(duration_secs(MPD), Some(161.25));
        assert!(Plan::of(b"<MPD></MPD>").is_err(), "an MPD without segments is not a plan");
    }

    #[test]
    fn the_adaptive_mpd_picks_the_best_flac_representation() {
        let rep = |id: &str, codecs: &str, bw: u64, rate: u32, prefix: &str, segs: &str| {
            format!(
                r#"<Representation id="{id}" codecs="{codecs}" bandwidth="{bw}" audioSamplingRate="{rate}"><SegmentTemplate timescale="{rate}" initialization="https://x/{prefix}/0.mp4" media="https://x/{prefix}/$Number$.mp4" startNumber="1"><SegmentTimeline>{segs}</SegmentTimeline></SegmentTemplate></Representation>"#
            )
        };
        let wrap = |reps: &[String]| {
            format!(
                r#"<MPD type="static" mediaPresentationDuration="PT1M40S"><Period><AdaptationSet>{}</AdaptationSet></Period></MPD>"#,
                reps.concat()
            )
        };
        let aac = rep("HEAACV1", "mp4a.40.5", 96_972, 44_100, "aac", r#"<S d="1" r="9"/>"#);
        let aac_lc = rep("AACLC", "mp4a.40.2", 321_688, 44_100, "aaclc", r#"<S d="1" r="9"/>"#);
        let cd = rep("FLAC,44100,16", "flac", 861_542, 44_100, "cd", r#"<S d="1" r="9"/>"#);
        let hires = rep("FLAC_HIRES,96000,24", "flac", 2_726_352, 96_000, "hires", r#"<S d="1" r="11"/>"#);

        let plan = Plan::of(wrap(&[aac.clone(), aac_lc.clone(), cd.clone(), hires]).as_bytes()).unwrap();
        assert_eq!(plan.init, "https://x/hires/0.mp4");
        assert_eq!(plan.segment(0), "https://x/hires/1.mp4");
        assert_eq!(plan.count, 12);
        assert_eq!(plan.total, Some((2_726_352.0 * 100.0 / 8.0) as u64));

        let cd_plan = Plan::of(wrap(&[aac.clone(), aac_lc.clone(), cd]).as_bytes()).unwrap();
        assert_eq!(cd_plan.init, "https://x/cd/0.mp4");
        assert_eq!(cd_plan.count, 10);

        let cd48 = rep("FLAC,48000,16", "flac", 1_100_000, 48_000, "cd48", r#"<S d="1"/>"#);
        let hi44 = rep("FLAC_HIRES,44100,24", "flac", 1_638_115, 44_100, "hi44", r#"<S d="1"/>"#);
        assert_eq!(Plan::of(wrap(&[cd48, hi44]).as_bytes()).unwrap().init, "https://x/hi44/0.mp4");

        assert!(Plan::of(wrap(&[aac, aac_lc]).as_bytes()).is_err());
    }

    #[test]
    fn base_url_rep_id_padded_numbers_and_drm_are_handled() {
        let rel = r#"<MPD type="static" mediaPresentationDuration="PT0M10S"><BaseURL>https://cdn.example/track/</BaseURL><Period><AdaptationSet codecs="flac"><SegmentTemplate initialization="$RepresentationID$/init.mp4" media="$RepresentationID$/seg-$Number%04d$.mp4" startNumber="1"><SegmentTimeline><S d="1" r="2"/></SegmentTimeline></SegmentTemplate><Representation id="hires" bandwidth="2000000" audioSamplingRate="96000"></Representation></AdaptationSet></Period></MPD>"#;
        let plan = Plan::of(rel.as_bytes()).unwrap();
        assert_eq!(plan.init, "https://cdn.example/track/hires/init.mp4");
        assert_eq!(plan.segment(0), "https://cdn.example/track/hires/seg-0001.mp4");
        assert_eq!(plan.segment(2), "https://cdn.example/track/hires/seg-0003.mp4");
        assert_eq!(plan.count, 3);

        let drm = r#"<MPD type="static"><Period><AdaptationSet><ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011"/><Representation id="FLAC_HIRES,96000,24" codecs="flac" bandwidth="2000000"><SegmentTemplate initialization="https://x/0.mp4" media="https://x/$Number$.mp4"><SegmentTimeline><S d="1"/></SegmentTimeline></SegmentTemplate></Representation></AdaptationSet></Period></MPD>"#;
        let err = Plan::of(drm.as_bytes()).unwrap_err();
        assert!(matches!(err, SourceError::Parse(ref s) if s.contains("encrypted")), "{err:?}");
    }

    #[test]
    fn a_shape_this_does_not_read_is_refused() {
        let at = |segments: &str| mpd("https://x/0.mp4", "https://x/$Number$.mp4", segments);
        assert!(Plan::of(at(r#"<S d="1" r="18446744073709551615"/>"#).as_bytes()).is_err(), "a repeat that overflows");
        assert!(Plan::of(at(r#"<S d="1" r="-1"/>"#).as_bytes()).is_err(), "a repeat that is not a number");
        assert!(Plan::of(at(r#"<S d="1" r="1000000000"/>"#).as_bytes()).is_err(), "a timeline of too many segments");
        let far = at(r#"<S d="1"/><S d="1"/>"#).replace("startNumber=\"1\"", "startNumber=\"18446744073709551615\"");
        assert!(Plan::of(far.as_bytes()).is_err(), "a numbering that does not fit");
        assert_eq!(attr(r#"<S fooBar="7" r="3"/>"#, "r"), Some("3"), "an attribute that ends in r is not r");
    }

    #[test]
    fn a_box_that_does_not_fit_is_refused() {
        let mut data = boxed(b"ftyp", b"isom");
        data.extend_from_slice(&1u32.to_be_bytes());
        data.extend_from_slice(b"moov");
        data.extend_from_slice(&u64::MAX.to_be_bytes());
        assert_eq!(box_of(&data, b"ftyp"), Some(b"isom".as_slice()), "the box before it is still read");
        assert_eq!(box_of(&data, b"moov"), None, "a size of u64::MAX is not a box");
        let mut open = boxed(b"ftyp", b"isom");
        open.extend_from_slice(&0u32.to_be_bytes());
        open.extend_from_slice(b"mdat");
        open.extend_from_slice(b"tail");
        assert_eq!(box_of(&open, b"mdat"), Some(b"tail".as_slice()));
    }

    #[tokio::test]
    async fn the_remux_writes_a_flac() {
        let server = MockServer::start().await;
        let init = init_segment();
        let (first, second) = (media_segment(b"frame-one"), media_segment(b"frame-two"));
        for (at, body) in [("/0.mp4", init.clone()), ("/1.mp4", first.clone()), ("/2.mp4", second.clone())] {
            Mock::given(path(at))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
                .mount(&server)
                .await;
        }
        let plan = Plan {
            init: format!("{}/0.mp4", server.uri()),
            media: format!("{}/$Number$.mp4", server.uri()),
            start: 1,
            count: 2,
            total: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("01 - Warum warum.flac");
        let path = write_flac(&client(), &plan, &dest, &progress()).await.unwrap();
        let got = std::fs::read(&path).unwrap();
        let mut expected = b"fLaC".to_vec();
        expected.extend_from_slice(&[0x80, 0x00, 0x00, 0x22]);
        expected.extend_from_slice(&[0x11; 34]);
        expected.extend_from_slice(b"frame-one");
        expected.extend_from_slice(b"frame-two");
        assert_eq!(got, expected);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "nothing left of the .part file");
    }
}
