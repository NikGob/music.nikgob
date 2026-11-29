//! WebM (Matroska) Opus → Ogg Opus, packet for packet, no re-encoding.
//!
//! The Ogg stream (RFC 7845) gets the `OpusHead` from the track's
//! `CodecPrivate` (its pre-skip set from `CodecDelay` when present), an
//! `OpusTags` with what is known about the track, and the audio packets with
//! granule positions counted from each packet's TOC. The last page's granule
//! drops the samples the WebM marks as padding (`DiscardPadding`, or the
//! samples past the segment `Duration`), so the length stays exact.

use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use ogg::writing::{PacketWriteEndInfo, PacketWriter};

/// Matroska element ids used here.
mod id {
    pub const EBML: u32 = 0x1A45_DFA3;
    pub const SEGMENT: u32 = 0x1853_8067;
    pub const INFO: u32 = 0x1549_A966;
    pub const TIMECODE_SCALE: u32 = 0x2A_D7B1;
    pub const DURATION: u32 = 0x4489;
    pub const TRACKS: u32 = 0x1654_AE6B;
    pub const TRACK_ENTRY: u32 = 0xAE;
    pub const TRACK_NUMBER: u32 = 0xD7;
    pub const CODEC_ID: u32 = 0x86;
    pub const CODEC_PRIVATE: u32 = 0x63A2;
    pub const CODEC_DELAY: u32 = 0x56AA;
    pub const CLUSTER: u32 = 0x1F43_B675;
    pub const TIMECODE: u32 = 0xE7;
    pub const POSITION: u32 = 0xA7;
    pub const PREV_SIZE: u32 = 0xAB;
    pub const SIMPLE_BLOCK: u32 = 0xA3;
    pub const BLOCK_GROUP: u32 = 0xA0;
    pub const BLOCK: u32 = 0xA1;
    pub const BLOCK_DURATION: u32 = 0x9B;
    pub const REFERENCE_BLOCK: u32 = 0xFB;
    pub const DISCARD_PADDING: u32 = 0x75A2;
    pub const VOID: u32 = 0xEC;
    pub const CRC32: u32 = 0xBF;
}

/// Opus always runs at 48 kHz on the granule timeline.
const OPUS_RATE: u64 = 48_000;
/// Force a page end after this many packets (about a second of 20 ms
/// packets), so pages stay small for seeking.
const PACKETS_PER_PAGE: usize = 50;

/// Maximum size of a metadata EBML element (`Info`, `Tracks`) read into RAM.
const MAX_META_ELEMENT: usize = 4 * 1024 * 1024;
/// Maximum size of a single WebM audio block / BlockGroup read into RAM.
const MAX_BLOCK_BYTES: usize = 2 * 1024 * 1024;

/// Converts nanoseconds to 48 kHz Opus samples without u64 multiplication
/// overflow.
fn ns_to_samples(ns: u64) -> u64 {
    let samples = u128::from(ns)
        .saturating_mul(u128::from(OPUS_RATE))
        .div_ceil(1_000_000_000);
    u64::try_from(samples).unwrap_or(u64::MAX)
}

/// Text tags written into `OpusTags`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

/// The Opus track of a WebM file.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct OpusTrack {
    pub head: Vec<u8>,
    pub codec_delay_ns: Option<u64>,
    pub packets: Vec<Vec<u8>>,
    /// Padding at the end, in nanoseconds (from the last `BlockGroup`).
    pub discard_padding_ns: i64,
    /// Segment duration in nanoseconds.
    pub duration_ns: Option<f64>,
}

struct Reader<'a> {
    data: &'a [u8],
}

/// An element header: id, body start, body end (`None` = unknown size).
struct Header {
    id: u32,
    body: usize,
    end: Option<usize>,
}

impl Reader<'_> {
    fn vint(&self, pos: usize, keep_marker: bool) -> Result<(u64, usize, bool), String> {
        let first = *self.data.get(pos).ok_or("unexpected end of data")?;
        if first == 0 {
            return Err(format!("bad EBML number at byte {pos}"));
        }
        let len = first.leading_zeros() as usize + 1;
        let bytes = self
            .data
            .get(pos..pos + len)
            .ok_or("unexpected end of data")?;
        let mut v = if keep_marker {
            u64::from(first)
        } else {
            u64::from(first) & (0xFF >> len)
        };
        for &b in &bytes[1..] {
            v = (v << 8) | u64::from(b);
        }
        let all_ones = !keep_marker && v == (1u64 << (7 * len)) - 1;
        Ok((v, len, all_ones))
    }

    fn header(&self, pos: usize) -> Result<Header, String> {
        let (id, id_len, _) = self.vint(pos, true)?;
        let (size, size_len, unknown) = self.vint(pos + id_len, false)?;
        let body = pos + id_len + size_len;
        let end = if unknown {
            None
        } else {
            let end = body
                .checked_add(usize::try_from(size).map_err(|_| "element too large")?)
                .ok_or("element too large")?;
            Some(end.min(self.data.len()))
        };
        Ok(Header {
            id: id as u32,
            body,
            end,
        })
    }

    fn uint(&self, h: &Header) -> Result<u64, String> {
        let bytes = &self.data[h.body..h.end.unwrap_or(h.body)];
        if bytes.len() > 8 {
            return Err("EBML unsigned integer wider than 8 bytes".into());
        }
        Ok(bytes.iter().fold(0, |v, &b| (v << 8) | u64::from(b)))
    }

    fn sint(&self, h: &Header) -> Result<i64, String> {
        let bytes = &self.data[h.body..h.end.unwrap_or(h.body)];
        if bytes.is_empty() {
            return Ok(0);
        }
        if bytes.len() > 8 {
            return Err("EBML signed integer wider than 8 bytes".into());
        }
        let v = bytes.iter().fold(0u64, |v, &b| (v << 8) | u64::from(b));
        let shift = 64 - 8 * bytes.len() as u32;
        Ok(((v << shift) as i64) >> shift)
    }

    fn float(&self, h: &Header) -> Option<f64> {
        let bytes = &self.data[h.body..h.end.unwrap_or(h.body)];
        match bytes.len() {
            4 => Some(f64::from(f32::from_be_bytes(bytes.try_into().ok()?))),
            8 => Some(f64::from_be_bytes(bytes.try_into().ok()?)),
            _ => None,
        }
    }

    fn bytes(&self, h: &Header) -> &[u8] {
        &self.data[h.body..h.end.unwrap_or(h.body)]
    }
}

fn is_cluster_child(id: u32) -> bool {
    matches!(
        id,
        id::TIMECODE
            | id::POSITION
            | id::PREV_SIZE
            | id::SIMPLE_BLOCK
            | id::BLOCK_GROUP
            | id::VOID
            | id::CRC32
    )
}

/// Pulls the first Opus track out of a WebM file.
#[cfg(test)]
pub(crate) fn demux_opus(data: &[u8]) -> Result<OpusTrack, String> {
    let r = Reader { data };
    let ebml = r.header(0)?;
    if ebml.id != id::EBML {
        return Err("not a WebM/Matroska file".into());
    }
    let mut pos = ebml.end.ok_or("bad EBML header")?;
    let seg = loop {
        if pos >= data.len() {
            return Err("no Segment".into());
        }
        let h = r.header(pos)?;
        if h.id == id::SEGMENT {
            break h;
        }
        pos = h.end.ok_or("bad top-level element")?;
    };
    let seg_end = seg.end.unwrap_or(data.len());
    let mut out = OpusTrack::default();
    let mut timecode_scale = 1_000_000u64;
    let mut duration = None;
    let mut track_no = None;
    pos = seg.body;
    while pos < seg_end {
        let h = r.header(pos)?;
        match h.id {
            id::INFO => {
                for c in children(&r, &h)? {
                    match c.id {
                        id::TIMECODE_SCALE => timecode_scale = r.uint(&c)?,
                        id::DURATION => duration = r.float(&c),
                        _ => {}
                    }
                }
            }
            id::TRACKS if track_no.is_none() => {
                for entry in children(&r, &h)?
                    .into_iter()
                    .filter(|c| c.id == id::TRACK_ENTRY)
                {
                    let mut number = None;
                    let mut opus = false;
                    let mut head = Vec::new();
                    let mut delay = None;
                    for c in children(&r, &entry)? {
                        match c.id {
                            id::TRACK_NUMBER => number = Some(r.uint(&c)?),
                            id::CODEC_ID => opus = r.bytes(&c) == b"A_OPUS",
                            id::CODEC_PRIVATE => head = r.bytes(&c).to_vec(),
                            id::CODEC_DELAY => delay = Some(r.uint(&c)?),
                            _ => {}
                        }
                    }
                    if opus {
                        track_no = number;
                        out.head = head;
                        out.codec_delay_ns = delay;
                        break;
                    }
                }
                if track_no.is_none() {
                    return Err("no Opus track".into());
                }
            }
            id::CLUSTER => {
                let track = track_no.ok_or("cluster before the track list")?;
                let end = cluster(&r, &h, track, &mut out)?;
                pos = end;
                continue;
            }
            _ => {}
        }
        pos = h.end.ok_or("unknown-size element in segment")?;
    }
    if track_no.is_none() {
        return Err("no Opus track".into());
    }
    out.duration_ns = duration.map(|d| d * timecode_scale as f64);
    Ok(out)
}

/// The children of a known-size master element.
fn children(r: &Reader<'_>, parent: &Header) -> Result<Vec<Header>, String> {
    let end = parent.end.ok_or("unknown-size element")?;
    let mut pos = parent.body;
    let mut out = Vec::new();
    while pos < end {
        let h = r.header(pos)?;
        pos = h.end.ok_or("unknown-size element")?;
        out.push(h);
    }
    Ok(out)
}

/// Collects the blocks of one cluster; returns where the cluster ends
/// (an unknown-size cluster ends at the first element that is not its child).
#[cfg(test)]
fn cluster(r: &Reader<'_>, h: &Header, track: u64, out: &mut OpusTrack) -> Result<usize, String> {
    let end = h.end.unwrap_or(r.data.len());
    let mut pos = h.body;
    while pos < end {
        let c = r.header(pos)?;
        if h.end.is_none() && !is_cluster_child(c.id) {
            return Ok(pos);
        }
        let c_end = c.end.ok_or("unknown-size element in cluster")?;
        match c.id {
            id::SIMPLE_BLOCK => block(r, &c, track, out)?,
            id::BLOCK_GROUP => {
                let mut padding = 0;
                let mut got = false;
                for g in children(r, &c)? {
                    match g.id {
                        id::BLOCK => got = block(r, &g, track, out).map(|()| true)?,
                        id::DISCARD_PADDING => padding = r.sint(&g)?,
                        id::BLOCK_DURATION | id::REFERENCE_BLOCK => {}
                        _ => {}
                    }
                }
                if got && padding > 0 {
                    out.discard_padding_ns = padding;
                }
            }
            _ => {}
        }
        pos = c_end;
    }
    Ok(end)
}

/// One (Simple)Block: track number, 16-bit timecode, flags, frame.
#[cfg(test)]
fn block(r: &Reader<'_>, h: &Header, track: u64, out: &mut OpusTrack) -> Result<(), String> {
    let body = r.bytes(h);
    let rd = Reader { data: body };
    let (number, len, _) = rd.vint(0, false)?;
    if number != track {
        return Ok(());
    }
    let flags = *body.get(len + 2).ok_or("short block")?;
    if flags & 0x06 != 0 {
        return Err("laced blocks are not supported".into());
    }
    out.packets.push(body[len + 3..].to_vec());
    Ok(())
}

/// Samples (at 48 kHz) in one Opus packet, from its TOC byte (RFC 6716 §3.1).
pub(crate) fn packet_samples(packet: &[u8]) -> u64 {
    let Some(&toc) = packet.first() else {
        return 0;
    };
    let config = toc >> 3;
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][usize::from(config % 4)],
        12..=15 => [480, 960][usize::from(config % 2)],
        _ => [120, 240, 480, 960][usize::from(config % 4)],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => packet.get(1).map_or(0, |b| u64::from(b & 0x3F)),
    };
    frame * frames
}

fn opus_tags(tags: &Tags) -> Vec<u8> {
    let vendor = concat!("nikgob ", env!("CARGO_PKG_VERSION"));
    let comments: Vec<String> = [
        ("TITLE", &tags.title),
        ("ARTIST", &tags.artist),
        ("ALBUM", &tags.album),
    ]
    .into_iter()
    .filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}={v}")))
    .collect();
    let mut out = b"OpusTags".to_vec();
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor.as_bytes());
    out.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        out.extend_from_slice(&(c.len() as u32).to_le_bytes());
        out.extend_from_slice(c.as_bytes());
    }
    out
}

/// An element header on a seekable stream.
struct StreamHeader {
    id: u32,
    body: u64,
    end: Option<u64>,
}

struct StreamReader<'a, R> {
    src: &'a mut R,
    pos: u64,
    len: u64,
}

impl<'a, R: Read + Seek> StreamReader<'a, R> {
    fn new(src: &'a mut R) -> Result<Self, String> {
        let len = src.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        src.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        Ok(Self { src, pos: 0, len })
    }

    fn seek_to(&mut self, pos: u64) -> Result<(), String> {
        let target = pos.min(self.len);
        self.src
            .seek(SeekFrom::Start(target))
            .map_err(|e| e.to_string())?;
        self.pos = target;
        Ok(())
    }

    fn read_exact_into(&mut self, buf: &mut [u8]) -> Result<(), String> {
        self.src.read_exact(buf).map_err(|_| "unexpected end of data".to_owned())?;
        self.pos = self.pos.saturating_add(buf.len() as u64);
        Ok(())
    }

    fn read_vint(&mut self, keep_marker: bool) -> Result<(u64, u64, bool), String> {
        if self.pos >= self.len {
            return Err("unexpected end of data".into());
        }
        let mut first_buf = [0u8; 1];
        self.read_exact_into(&mut first_buf)?;
        let first = first_buf[0];
        if first == 0 {
            return Err(format!("bad EBML number at byte {}", self.pos.saturating_sub(1)));
        }
        let len = first.leading_zeros() as usize + 1;
        let mut rest = [0u8; 7];
        if len > 1 {
            self.read_exact_into(&mut rest[..len - 1])?;
        }
        let mut v = if keep_marker {
            u64::from(first)
        } else {
            u64::from(first) & (0xFF >> len)
        };
        for &b in &rest[..len - 1] {
            v = (v << 8) | u64::from(b);
        }
        let all_ones = !keep_marker && v == (1u64 << (7 * len)) - 1;
        Ok((v, len as u64, all_ones))
    }

    fn read_header(&mut self) -> Result<StreamHeader, String> {
        let (id, _, _) = self.read_vint(true)?;
        let (size, _, unknown) = self.read_vint(false)?;
        let body = self.pos;
        let end = if unknown {
            None
        } else {
            let end = body.checked_add(size).ok_or("element too large")?;
            Some(end.min(self.len))
        };
        Ok(StreamHeader { id: id as u32, body, end })
    }

    fn read_body(&mut self, h: &StreamHeader, max_bytes: usize) -> Result<Vec<u8>, String> {
        let end = h.end.ok_or("unknown-size element")?;
        let size = usize::try_from(end.saturating_sub(h.body)).map_err(|_| "element too large")?;
        if size > max_bytes {
            return Err("EBML element exceeds size limit".into());
        }
        let mut buf = vec![0u8; size];
        self.read_exact_into(&mut buf)?;
        Ok(buf)
    }
}

fn prepare_opus_head(mut head: Vec<u8>, codec_delay_ns: Option<u64>) -> Result<(Vec<u8>, u64), String> {
    if head.len() < 19 || &head[..8] != b"OpusHead" {
        return Err("the Opus track has no valid OpusHead".into());
    }
    if head[9] > 2 {
        return Err("multichannel Opus is not supported".into());
    }
    if let Some(ns) = codec_delay_ns {
        let pre_skip = u16::try_from(ns_to_samples(ns)).map_err(|_| "codec delay too large")?;
        head[10..12].copy_from_slice(&pre_skip.to_le_bytes());
    }
    let pre_skip = u64::from(u16::from_le_bytes([head[10], head[11]]));
    Ok((head, pre_skip))
}

fn final_padding(
    discard_padding_ns: i64,
    duration_ns: Option<f64>,
    pre_skip: u64,
    total_samples: u64,
    last_samples: u64,
) -> u64 {
    if discard_padding_ns > 0 {
        ns_to_samples(discard_padding_ns as u64)
    } else if let Some(d) = duration_ns.filter(|d| d.is_finite() && *d >= 0.0) {
        let scaled = (d * OPUS_RATE as f64 / 1e9).round();
        let dur_samples = if scaled.is_finite() && scaled >= 0.0 {
            scaled.min(u64::MAX as f64) as u64
        } else {
            return 0;
        };
        let exact = pre_skip.saturating_add(dur_samples);
        total_samples.checked_sub(exact).filter(|&p| p < last_samples).unwrap_or(0)
    } else {
        0
    }
}

/// Extracts one Opus packet payload from a raw (Simple)Block body if it belongs
/// to `track`.
fn extract_block_packet(body: &[u8], track: u64) -> Result<Option<Vec<u8>>, String> {
    let rd = Reader { data: body };
    let (number, len, _) = rd.vint(0, false)?;
    if number != track {
        return Ok(None);
    }
    let flags = *body.get(len + 2).ok_or("short block")?;
    if flags & 0x06 != 0 {
        return Err("laced blocks are not supported".into());
    }
    Ok(Some(body[len + 3..].to_vec()))
}

/// Streaming WebM Opus → Ogg Opus remuxer over a seekable reader (`File` or
/// `Cursor`): keeps only a single packet lookahead in memory instead of
/// buffering the entire container and packet vector. Checks `cancel` between
/// blocks/clusters.
pub(crate) fn webm_reader_to_ogg<R: Read + Seek>(
    src: &mut R,
    tags: &Tags,
    serial: u32,
    out: impl Write,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut sr = StreamReader::new(src)?;
    let ebml = sr.read_header()?;
    if ebml.id != id::EBML {
        return Err("not a WebM/Matroska file".into());
    }
    let mut pos = ebml.end.ok_or("bad EBML header")?;
    sr.seek_to(pos)?;
    let seg = loop {
        if sr.pos >= sr.len {
            return Err("no Segment".into());
        }
        let h = sr.read_header()?;
        if h.id == id::SEGMENT {
            break h;
        }
        pos = h.end.ok_or("bad top-level element")?;
        sr.seek_to(pos)?;
    };
    let seg_end = seg.end.unwrap_or(sr.len);
    let mut timecode_scale = 1_000_000u64;
    let mut duration: Option<f64> = None;
    let mut track_no: Option<u64> = None;
    let mut head_raw: Option<Vec<u8>> = None;
    let mut codec_delay_ns: Option<u64> = None;

    let mut w = PacketWriter::new(out);
    let io = |e: std::io::Error| e.to_string();
    let mut headers_written = false;
    let mut pre_skip = 0u64;
    let mut pending: Option<(Vec<u8>, u64)> = None;
    let mut written_packets = 0usize;
    let mut total_samples = 0u64;
    let mut granule = 0u64;
    let mut last_discard_ns = 0i64;

    let mut flush_pending = |w: &mut PacketWriter<'_, _>,
                             pending: &mut Option<(Vec<u8>, u64)>,
                             next: Vec<u8>,
                             written_packets: &mut usize,
                             granule: &mut u64|
     -> Result<(), String> {
        let next_samples = packet_samples(&next);
        total_samples = total_samples.saturating_add(next_samples);
        if let Some((prev, prev_samples)) = pending.replace((next, next_samples)) {
            *written_packets += 1;
            *granule = granule.saturating_add(prev_samples);
            let info = if (*written_packets).is_multiple_of(PACKETS_PER_PAGE) {
                PacketWriteEndInfo::EndPage
            } else {
                PacketWriteEndInfo::NormalPacket
            };
            w.write_packet(prev, serial, info, *granule).map_err(io)?;
        }
        Ok(())
    };

    while sr.pos < seg_end {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::CANCELLED.into());
        }
        let h = sr.read_header()?;
        match h.id {
            id::INFO => {
                let buf = sr.read_body(&h, MAX_META_ELEMENT)?;
                let r = Reader { data: &buf };
                let parent = Header { id: id::INFO, body: 0, end: Some(buf.len()) };
                for c in children(&r, &parent)? {
                    match c.id {
                        id::TIMECODE_SCALE => timecode_scale = r.uint(&c)?,
                        id::DURATION => duration = r.float(&c),
                        _ => {}
                    }
                }
            }
            id::TRACKS if track_no.is_none() => {
                let buf = sr.read_body(&h, MAX_META_ELEMENT)?;
                let r = Reader { data: &buf };
                let parent = Header { id: id::TRACKS, body: 0, end: Some(buf.len()) };
                for entry in children(&r, &parent)?
                    .into_iter()
                    .filter(|c| c.id == id::TRACK_ENTRY)
                {
                    let mut number = None;
                    let mut opus = false;
                    let mut head = Vec::new();
                    let mut delay = None;
                    for c in children(&r, &entry)? {
                        match c.id {
                            id::TRACK_NUMBER => number = Some(r.uint(&c)?),
                            id::CODEC_ID => opus = r.bytes(&c) == b"A_OPUS",
                            id::CODEC_PRIVATE => head = r.bytes(&c).to_vec(),
                            id::CODEC_DELAY => delay = Some(r.uint(&c)?),
                            _ => {}
                        }
                    }
                    if opus {
                        track_no = number;
                        head_raw = Some(head);
                        codec_delay_ns = delay;
                        break;
                    }
                }
                if track_no.is_none() {
                    return Err("no Opus track".into());
                }
            }
            id::CLUSTER => {
                let track = track_no.ok_or("cluster before the track list")?;
                if !headers_written {
                    let (head, ps) =
                        prepare_opus_head(head_raw.take().unwrap_or_default(), codec_delay_ns)?;
                    pre_skip = ps;
                    w.write_packet(head, serial, PacketWriteEndInfo::EndPage, 0)
                        .map_err(io)?;
                    w.write_packet(opus_tags(tags), serial, PacketWriteEndInfo::EndPage, 0)
                        .map_err(io)?;
                    headers_written = true;
                }
                let cluster_end = h.end.unwrap_or(seg_end);
                while sr.pos < cluster_end {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(crate::CANCELLED.into());
                    }
                    let child_start = sr.pos;
                    let c = sr.read_header()?;
                    if h.end.is_none() && !is_cluster_child(c.id) {
                        sr.seek_to(child_start)?;
                        break;
                    }
                    let c_end = c.end.ok_or("unknown-size element in cluster")?;
                    match c.id {
                        id::SIMPLE_BLOCK => {
                            let body = sr.read_body(&c, MAX_BLOCK_BYTES)?;
                            if let Some(pkt) = extract_block_packet(&body, track)? {
                                flush_pending(
                                    &mut w,
                                    &mut pending,
                                    pkt,
                                    &mut written_packets,
                                    &mut granule,
                                )?;
                            }
                        }
                        id::BLOCK_GROUP => {
                            let body = sr.read_body(&c, MAX_BLOCK_BYTES)?;
                            let r = Reader { data: &body };
                            let parent = Header { id: id::BLOCK_GROUP, body: 0, end: Some(body.len()) };
                            let mut padding = 0i64;
                            let mut pkt = None;
                            for g in children(&r, &parent)? {
                                match g.id {
                                    id::BLOCK => {
                                        pkt = extract_block_packet(r.bytes(&g), track)?;
                                    }
                                    id::DISCARD_PADDING => padding = r.sint(&g)?,
                                    id::BLOCK_DURATION | id::REFERENCE_BLOCK => {}
                                    _ => {}
                                }
                            }
                            if let Some(pkt) = pkt {
                                flush_pending(
                                    &mut w,
                                    &mut pending,
                                    pkt,
                                    &mut written_packets,
                                    &mut granule,
                                )?;
                                if padding > 0 {
                                    last_discard_ns = padding;
                                }
                            }
                        }
                        _ => sr.seek_to(c_end)?,
                    }
                }
                continue;
            }
            _ => {
                let end = h.end.ok_or("unknown-size element in segment")?;
                sr.seek_to(end)?;
            }
        }
    }

    if track_no.is_none() {
        return Err("no Opus track".into());
    }
    let Some((last_pkt, last_samples)) = pending else {
        return Err("the Opus track has no audio".into());
    };
    let duration_ns = duration.map(|d| d * timecode_scale as f64);
    let padding = final_padding(last_discard_ns, duration_ns, pre_skip, total_samples, last_samples);
    granule = granule
        .saturating_add(last_samples)
        .saturating_sub(padding)
        .max(pre_skip);
    w.write_packet(last_pkt, serial, PacketWriteEndInfo::EndStream, granule)
        .map_err(io)?;
    w.into_inner().flush().map_err(io)
}

/// Remuxes a WebM Opus slice into Ogg Opus; `serial` names the logical stream.
#[cfg(test)]
pub(crate) fn webm_to_ogg(
    webm: &[u8],
    tags: &Tags,
    serial: u32,
    out: impl Write,
) -> Result<(), String> {
    let cancel = AtomicBool::new(false);
    webm_reader_to_ogg(&mut std::io::Cursor::new(webm), tags, serial, out, &cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toc_sample_counts() {
        // CELT 20 ms, one frame.
        assert_eq!(packet_samples(&[0xF8, 0]), 960);
        // SILK 60 ms, two frames.
        assert_eq!(packet_samples(&[(3 << 3) | 1]), 5760);
        // Hybrid 10 ms, code 3 with 3 frames.
        assert_eq!(packet_samples(&[(12 << 3) | 3, 3]), 1440);
        // CELT 2.5 ms.
        assert_eq!(packet_samples(&[16 << 3]), 120);
        assert_eq!(packet_samples(&[]), 0);
    }

    #[test]
    fn tags_packet_layout() {
        let t = opus_tags(&Tags {
            title: Some("Группа крови".into()),
            artist: Some("Кино".into()),
            album: None,
        });
        assert_eq!(&t[..8], b"OpusTags");
        let vlen = u32::from_le_bytes(t[8..12].try_into().unwrap()) as usize;
        let count = u32::from_le_bytes(t[12 + vlen..16 + vlen].try_into().unwrap());
        assert_eq!(count, 2);
        let first = 16 + vlen;
        let clen = u32::from_le_bytes(t[first..first + 4].try_into().unwrap()) as usize;
        assert_eq!(
            std::str::from_utf8(&t[first + 4..first + 4 + clen]).unwrap(),
            "TITLE=Группа крови"
        );
    }

    /// Frames nikgob-audio decodes from a file (48 kHz stereo).
    fn decoded_frames(path: &std::path::Path) -> usize {
        let (player, _events, mut device) =
            nikgob_audio::Player::offline(nikgob_audio::OfflineOptions::default()).unwrap();
        player.play(nikgob_audio::PlayItem::file(1, path));
        device.drain(48_000 * 20).len() / 2
    }

    #[test]
    fn remuxes_the_webm_fixture_into_ogg_opus() {
        let webm_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../audio/tests/fixtures/tone.webm");
        let webm = std::fs::read(&webm_path).unwrap();
        let tags = Tags {
            title: Some("Tone".into()),
            artist: Some("Кино".into()),
            album: None,
        };
        let mut ogg_bytes = Vec::new();
        webm_to_ogg(&webm, &tags, 7, &mut ogg_bytes).unwrap();

        // Structure: OpusHead (BOS) on its own page, OpusTags, then audio
        // with growing granules, the last packet ending the stream.
        let demuxed = demux_opus(&webm).unwrap();
        let mut r = ogg::PacketReader::new(std::io::Cursor::new(&ogg_bytes));
        let head = r.read_packet().unwrap().unwrap();
        assert!(head.first_in_stream());
        assert_eq!(&head.data[..8], b"OpusHead");
        assert_eq!(head.absgp_page(), 0);
        assert_eq!(head.stream_serial(), 7);
        let tags_pkt = r.read_packet().unwrap().unwrap();
        assert_eq!(&tags_pkt.data[..8], b"OpusTags");
        assert!(tags_pkt.data.windows(9).any(|w| w == b"TITLE=Ton"));
        let mut audio = Vec::new();
        while let Some(p) = r.read_packet().unwrap() {
            audio.push(p);
        }
        assert_eq!(audio.len(), demuxed.packets.len());
        assert!(
            audio
                .iter()
                .zip(&demuxed.packets)
                .all(|(a, b)| &a.data == b)
        );
        let last = audio.last().unwrap();
        assert!(last.last_in_stream());
        let granules: Vec<u64> = audio.iter().map(|p| p.absgp_page()).collect();
        assert!(granules.windows(2).all(|w| w[0] <= w[1]));
        let pre_skip = u64::from(u16::from_le_bytes([head.data[10], head.data[11]]));
        if let Some(ns) = demuxed.codec_delay_ns {
            assert_eq!(pre_skip, (ns * 48_000).div_ceil(1_000_000_000));
        }
        let total: u64 = demuxed.packets.iter().map(|p| packet_samples(p)).sum();
        assert!(last.absgp_page() <= total && last.absgp_page() + 960 > total - 960);

        // nikgob-audio decodes both to the same length (within a frame).
        let dir = tempfile::tempdir().unwrap();
        let ogg_path = dir.path().join("tone.opus");
        std::fs::write(&ogg_path, &ogg_bytes).unwrap();
        let from_webm = decoded_frames(&webm_path);
        let from_ogg = decoded_frames(&ogg_path);
        assert!(from_webm > 40_000, "{from_webm} frames from the WebM");
        assert!(
            from_webm.abs_diff(from_ogg) <= 960,
            "WebM {from_webm} frames, Ogg {from_ogg} frames"
        );
        assert_eq!(
            last.absgp_page() - pre_skip,
            from_ogg as u64,
            "the Ogg length is what its last granule says"
        );
    }

    #[test]
    fn rejects_non_webm() {
        assert!(demux_opus(b"OggS\0\0\0\0").is_err());
        assert!(demux_opus(&[]).is_err());
    }

    #[test]
    fn malformed_ebml_integers_and_huge_timestamps_do_not_panic() {
        // 9-byte signed/unsigned EBML integers must return Err, never underflow.
        let wide = [0x01u8; 9];
        let r = Reader { data: &wide };
        let h = Header { id: id::DISCARD_PADDING, body: 0, end: Some(wide.len()) };
        assert!(r.sint(&h).is_err());
        assert!(r.uint(&h).is_err());

        // Huge codec_delay_ns / discard_padding_ns must not overflow u64 multiplication.
        let expected = u64::try_from(
            u128::from(u64::MAX)
                .saturating_mul(u128::from(OPUS_RATE))
                .div_ceil(1_000_000_000),
        )
        .unwrap();
        assert_eq!(ns_to_samples(u64::MAX), expected);
        let mut head = vec![0u8; 19];
        head[..8].copy_from_slice(b"OpusHead");
        head[9] = 2;
        assert!(prepare_opus_head(head, Some(u64::MAX)).is_err());
        let pad = final_padding(i64::MAX, None, 312, 960, 960);
        assert!(pad > 0);
        assert_eq!(final_padding(0, Some(f64::INFINITY), 312, 960, 960), 0);
        assert_eq!(final_padding(0, Some(f64::NAN), 312, 960, 960), 0);
    }

    #[test]
    fn streaming_remux_stops_when_cancelled() {
        let webm_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../audio/tests/fixtures/tone.webm");
        let mut file = std::fs::File::open(&webm_path).unwrap();
        let cancel = AtomicBool::new(true);
        let mut out = Vec::new();
        let err = webm_reader_to_ogg(&mut file, &Tags::default(), 1, &mut out, &cancel).unwrap_err();
        assert_eq!(err, crate::CANCELLED);
    }
}
