//! Presets of the settings: a few named sets of values for a group of
//! preferences («Экран трека → Строго · Живо · Максимум»).
//!
//! A preset is never stored: which one is chosen is worked out from the
//! fields themselves ([`Area::current`]), and none matching is «Свои». A
//! preset owns only the fields of its table ([`Area::fields`]); the other
//! rows of its group are fine tuning and never make it «Свои». Before a
//! preset is applied over values of the user's own, those values are kept
//! ([`Prefs::custom_presets`]) so «Свои» brings them back ([`Area::custom`]).
//! Every function here is pure: the settings can show what a preset would
//! do before it is applied.

use std::collections::BTreeMap;

use nikgob_core::i18n::{Locale, locale, view_in};

use crate::{Ambient, BgShapes, CoverShape, Prefs, RadioExplore, RadioKind, RadioNewShare, RadioUnheard, SourceKey};

/// What the settings call the values of the user's own, in Russian (callers
/// outside this crate's i18n round still read this; the UI reads
/// `view_in(loc).preset_custom`).
pub static CUSTOM: &str = view_in(Locale::Ru).preset_custom;

/// The presets' names per area and locale, from the i18n table.
static RECS_RU: [&str; 3] = [view_in(Locale::Ru).preset_recs_0, view_in(Locale::Ru).preset_recs_1, view_in(Locale::Ru).preset_recs_2];
static RECS_EN: [&str; 3] = [view_in(Locale::En).preset_recs_0, view_in(Locale::En).preset_recs_1, view_in(Locale::En).preset_recs_2];
static LYRICS_RU: [&str; 6] = [
    view_in(Locale::Ru).preset_lyrics_0,
    view_in(Locale::Ru).preset_lyrics_1,
    view_in(Locale::Ru).preset_lyrics_2,
    view_in(Locale::Ru).preset_lyrics_3,
    view_in(Locale::Ru).preset_lyrics_4,
    view_in(Locale::Ru).preset_lyrics_5,
];
static LYRICS_EN: [&str; 6] = [
    view_in(Locale::En).preset_lyrics_0,
    view_in(Locale::En).preset_lyrics_1,
    view_in(Locale::En).preset_lyrics_2,
    view_in(Locale::En).preset_lyrics_3,
    view_in(Locale::En).preset_lyrics_4,
    view_in(Locale::En).preset_lyrics_5,
];
static TRACK_RU: [&str; 3] = [view_in(Locale::Ru).preset_track_0, view_in(Locale::Ru).preset_track_1, view_in(Locale::Ru).preset_track_2];
static TRACK_EN: [&str; 3] = [view_in(Locale::En).preset_track_0, view_in(Locale::En).preset_track_1, view_in(Locale::En).preset_track_2];
const SOURCE_PRESETS: usize = 3;
static SOURCES_RU: [&str; SOURCE_PRESETS] =
    [view_in(Locale::Ru).preset_sources_0, view_in(Locale::Ru).preset_sources_1, view_in(Locale::Ru).preset_sources_2];
static SOURCES_EN: [&str; SOURCE_PRESETS] =
    [view_in(Locale::En).preset_sources_0, view_in(Locale::En).preset_sources_1, view_in(Locale::En).preset_sources_2];
static SEEDING_RU: [&str; 3] =
    [view_in(Locale::Ru).preset_seeding_0, view_in(Locale::Ru).preset_seeding_1, view_in(Locale::Ru).preset_seeding_2];
static SEEDING_EN: [&str; 3] =
    [view_in(Locale::En).preset_seeding_0, view_in(Locale::En).preset_seeding_1, view_in(Locale::En).preset_seeding_2];
static LOAD_RU: [&str; 3] = [view_in(Locale::Ru).preset_load_0, view_in(Locale::Ru).preset_load_1, view_in(Locale::Ru).preset_load_2];
static LOAD_EN: [&str; 3] = [view_in(Locale::En).preset_load_0, view_in(Locale::En).preset_load_1, view_in(Locale::En).preset_load_2];

/// Which defaults of the settings the prefs were written with: 1 brought
/// the presets (the values of the user's own were kept once, [`upgrade`]).
pub const SETTINGS_REV: u8 = 1;

/// A group of preferences with presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
pub enum Area {
    /// «Музыка → Рекомендации».
    Recs,
    /// «Тексты → Вид текста»: how the line being sung moves and lights,
    /// and how the rest stands around it.
    Lyrics,
    /// «Вид → Экран трека» (tiles).
    Track,
    /// «Загрузки → Откуда качать».
    Sources,
    /// «Загрузки → Раздача».
    Seeding,
    /// «Система → Нагрузка».
    Load,
}

/// A field of [`Prefs`] a preset owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Field {
    // «Экран трека».
    CoverShape,
    CoverSpin,
    CoverPulse,
    Ring,
    /// The ring's old «В такт» and «Вращение», settings no more (the ring
    /// always jumps and turns): kept so a «Свои» saved with them reads;
    /// no preset owns them and they change nothing.
    RingBeat,
    SpinRing,
    Ambient,
    BgShapes,
    ProgressWave,
    // «Рекомендации».
    MixesDownloadedOnly,
    RadioNewShare,
    /// The share of new music by the kind of radio: a preset clears it.
    RadioNewShareBy,
    MixesWithNew,
    RadioExplore,
    RadioUnheard,
    // «Откуда качать»: a source's switch (its place stays).
    Source(SourceKey),
    // «Раздача».
    NoSeed,
    SeedLimitGb,
    SeedDays,
    SeedRatio,
    // «Нагрузка».
    FpsLimit,
    TrayKeepWindow,
    AutoDownloadLimit,
    StreamAnalysis,
    LyricsSeparate,
    LyricsDeep,
    // «Вид текста».
    LyricsStyle,
    LyricsUnit,
    LyricsLightSpeed,
    LyricsSmooth,
    LyricsWaveJump,
    LyricsJumpSpeed,
    LyricsLift,
    LyricsDim,
    LyricsGlow,
    LyricsCascade,
    LyricsSoftEdges,
}

/// The value of a [`Field`].
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum FieldValue {
    Bool(bool),
    U8(u8),
    U32(u32),
    F32(f32),
    Shape(CoverShape),
    Ambient(Ambient),
    BgShapes(BgShapes),
    Share(RadioNewShare),
    ShareBy(BTreeMap<RadioKind, RadioNewShare>),
    Explore(RadioExplore),
    Unheard(RadioUnheard),
}

/// The values of an area's fields kept for «Свои».
pub type Snapshot = Vec<(Field, FieldValue)>;

const TRACK_FIELDS: [Field; 7] = [
    Field::CoverShape,
    Field::CoverSpin,
    Field::CoverPulse,
    Field::Ring,
    Field::Ambient,
    Field::BgShapes,
    Field::ProgressWave,
];

const RECS_FIELDS: [Field; 6] = [
    Field::MixesDownloadedOnly,
    Field::RadioNewShare,
    Field::RadioNewShareBy,
    Field::MixesWithNew,
    Field::RadioExplore,
    Field::RadioUnheard,
];

const SOURCE_FIELDS: [Field; SourceKey::ALL.len()] = [
    Field::Source(SourceKey::Torrents),
    Field::Source(SourceKey::Khinsider),
    Field::Source(SourceKey::Zophar),
    Field::Source(SourceKey::Bandcamp),
    Field::Source(SourceKey::Soulseek),
    Field::Source(SourceKey::Qobuz),
    Field::Source(SourceKey::Tidal),
    Field::Source(SourceKey::Monochrome),
    Field::Source(SourceKey::Squidify),
    Field::Source(SourceKey::Archive),
    Field::Source(SourceKey::Soundcloud),
    Field::Source(SourceKey::Dogmazic),
    Field::Source(SourceKey::JioSaavn),
    Field::Source(SourceKey::Junkyard),
];

const SEED_FIELDS: [Field; 4] = [Field::NoSeed, Field::SeedLimitGb, Field::SeedDays, Field::SeedRatio];

const LOAD_FIELDS: [Field; 6] = [
    Field::FpsLimit,
    Field::TrayKeepWindow,
    Field::AutoDownloadLimit,
    Field::StreamAnalysis,
    Field::LyricsSeparate,
    Field::LyricsDeep,
];

const LYRICS_FIELDS: [Field; 11] = [
    Field::LyricsStyle,
    Field::LyricsUnit,
    Field::LyricsLightSpeed,
    Field::LyricsSmooth,
    Field::LyricsWaveJump,
    Field::LyricsJumpSpeed,
    Field::LyricsLift,
    Field::LyricsDim,
    Field::LyricsGlow,
    Field::LyricsCascade,
    Field::LyricsSoftEdges,
];

/// «Вид текста»: one whole look each, not a pile of values.
struct LyricsRow {
    /// [`Prefs::lyrics_style`]: 0 karaoke, 1 focus, 2 wave.
    style: u8,
    /// [`Prefs::lyrics_unit`].
    unit: u8,
    /// «Скорость подсветки» and «Плавность» (`None`: «—», the line lights
    /// whole and has neither).
    light: Option<(f32, f32)>,
    /// The wave's jump: its height and speed (`None`: not the wave).
    jump: Option<(f32, f32)>,
    /// «Подъём спетого» (`None`: not karaoke).
    lift: Option<f32>,
    dim: f32,
    glow: bool,
    cascade: bool,
    soft_edges: bool,
}

const LYRICS: [LyricsRow; 6] = [
    // «Караоке»: the sung part fills syllable by syllable behind a soft
    // front a letter or so wide and floats up a little; the other lines
    // dimmed, the edges of the text soft. Calm, the default.
    LyricsRow {
        style: 0,
        unit: crate::LYRICS_BY_SYLLABLES,
        light: Some((0.55, 0.6)),
        jump: None,
        lift: Some(1.0),
        dim: 0.7,
        glow: true,
        cascade: true,
        soft_edges: true,
    },
    // «Спокойно»: the line being sung brightens whole, nothing moves in
    // it; for reading along.
    LyricsRow {
        style: 1,
        unit: crate::LYRICS_BY_LETTERS,
        light: None,
        jump: None,
        lift: None,
        dim: 0.8,
        glow: false,
        cascade: true,
        soft_edges: true,
    },
    // «Прыжок»: each syllable springs up as it is sung, a little over the
    // top and back, and its word lands on a soft bounce.
    LyricsRow {
        style: 2,
        unit: crate::LYRICS_BY_SYLLABLES,
        light: Some((0.7, 0.3)),
        jump: Some((1.0, 1.0)),
        lift: None,
        dim: 0.6,
        glow: true,
        cascade: true,
        soft_edges: true,
    },
    // «Чётко»: a sharp front letter by letter on the times exactly,
    // nothing floats or glows, the other lines plainly readable.
    LyricsRow {
        style: 0,
        unit: crate::LYRICS_BY_LETTERS,
        light: Some((0.95, 0.0)),
        jump: None,
        lift: Some(0.0),
        dim: 0.4,
        glow: false,
        cascade: false,
        soft_edges: false,
    },
    // «Фокус»: the line being sung stands forward in an even light and
    // the word being sung flares on it and lets go before the next one
    // comes, so a quick run of words never lights up all at once; the
    // other lines step back and soften with their distance.
    LyricsRow {
        style: 1,
        unit: crate::LYRICS_BY_WORDS,
        light: Some((0.65, 0.25)),
        jump: None,
        lift: None,
        dim: 0.75,
        glow: true,
        cascade: true,
        soft_edges: true,
    },
    // «Волна»: the letters go up one after another on a low, slightly
    // quicker and smoother jump than «Прыжок», a ripple running along
    // the line rather than words bouncing.
    LyricsRow {
        style: 2,
        unit: crate::LYRICS_BY_LETTERS,
        light: Some((0.65, 0.45)),
        jump: Some((0.6, 1.15)),
        lift: None,
        dim: 0.65,
        glow: true,
        cascade: true,
        soft_edges: true,
    },
];

/// «Экран трека»: shape, spin, pulse, ring, glow, background shapes, wave.
type TrackRow = (CoverShape, bool, bool, bool, Ambient, BgShapes, bool);
const TRACK: [TrackRow; 3] = [
    (CoverShape::Original, false, false, false, Ambient::Glow, BgShapes::Off, true),
    (CoverShape::Cookie12, true, true, true, Ambient::Reactive, BgShapes::Off, true),
    (CoverShape::Random, true, true, true, Ambient::Reactive, BgShapes::Morph, true),
];

/// «Рекомендации»: only downloaded, the share of new music, mixes with
/// new music, random songs, unheard songs.
type RecsRow = (bool, RadioNewShare, bool, RadioExplore, RadioUnheard);
const RECS: [RecsRow; 3] = [
    (false, RadioNewShare::None, false, RadioExplore::Never, RadioUnheard::Usual),
    (false, RadioNewShare::Some, true, RadioExplore::Rare, RadioUnheard::Usual),
    (false, RadioNewShare::More, true, RadioExplore::Sometimes, RadioUnheard::More),
];

/// Source switches in the order «Ничего», «Обычно», «Всё».
/// Other combinations, including the old «Законное», are «Свои».
const fn source_row(k: SourceKey) -> [bool; SOURCE_PRESETS] {
    match k {
        SourceKey::Bandcamp
        | SourceKey::Archive
        | SourceKey::Torrents
        | SourceKey::Khinsider
        | SourceKey::Zophar
        | SourceKey::Qobuz
        | SourceKey::Tidal
        | SourceKey::Dogmazic
        | SourceKey::JioSaavn
        | SourceKey::Junkyard => [false, true, true],
        SourceKey::Soulseek | SourceKey::Squidify | SourceKey::Soundcloud | SourceKey::Monochrome => [false, false, true],
    }
}

/// «Раздача»: no seeding, then the limit (GB), the days and the ratio
/// (`None`: «—», nothing is seeded).
type SeedRow = (bool, Option<(u32, u32, f32)>);
const SEED: [SeedRow; 3] = [(true, None), (false, Some((50, 30, 3.5))), (false, Some((200, 90, 0.0)))];

/// «Нагрузка»: frames, quick opening from the tray, downloads at once,
/// stream analysis, voice separation, deep subtitles.
type LoadRow = (u32, bool, u32, bool, bool, bool);
const LOAD: [LoadRow; 3] = [
    (60, false, 1, false, false, false),
    (120, true, 2, true, true, false),
    (142, true, 3, true, true, false),
];

impl Area {
    pub const ALL: [Self; 6] = [Self::Recs, Self::Lyrics, Self::Track, Self::Sources, Self::Seeding, Self::Load];

    /// The presets' names in `loc`, without «Свои»; empty: the area has none
    /// yet.
    pub fn names_in(self, loc: Locale) -> &'static [&'static str] {
        match (self, loc) {
            (Self::Recs, Locale::Ru) => &RECS_RU,
            (Self::Recs, Locale::En) => &RECS_EN,
            (Self::Lyrics, Locale::Ru) => &LYRICS_RU,
            (Self::Lyrics, Locale::En) => &LYRICS_EN,
            (Self::Track, Locale::Ru) => &TRACK_RU,
            (Self::Track, Locale::En) => &TRACK_EN,
            (Self::Sources, Locale::Ru) => &SOURCES_RU,
            (Self::Sources, Locale::En) => &SOURCES_EN,
            (Self::Seeding, Locale::Ru) => &SEEDING_RU,
            (Self::Seeding, Locale::En) => &SEEDING_EN,
            (Self::Load, Locale::Ru) => &LOAD_RU,
            (Self::Load, Locale::En) => &LOAD_EN,
        }
    }

    /// The presets' names in the active process locale, without «Свои";
    /// empty: the area has none yet.
    pub fn names(self) -> &'static [&'static str] {
        self.names_in(locale())
    }

    /// The presets are live tiles (the areas with a stage), not buttons.
    pub const fn tiles(self) -> bool {
        matches!(self, Self::Track | Self::Lyrics)
    }

    /// The fields the presets own, for the rows they change.
    pub fn fields(self) -> &'static [Field] {
        match self {
            Self::Recs => &RECS_FIELDS,
            Self::Lyrics => &LYRICS_FIELDS,
            Self::Track => &TRACK_FIELDS,
            Self::Sources => &SOURCE_FIELDS,
            Self::Seeding => &SEED_FIELDS,
            Self::Load => &LOAD_FIELDS,
        }
    }

    /// The values preset `n` writes; a field it leaves as it is («—» in
    /// its table) is not there. Empty for a preset there is not.
    pub fn values(self, n: usize) -> Snapshot {
        use FieldValue as V;
        let mut out = Vec::new();
        match self {
            Self::Track => {
                let Some(&(shape, spin, pulse, ring, ambient, bg, wave)) = TRACK.get(n) else { return out };
                out.extend([
                    (Field::CoverShape, V::Shape(shape)),
                    (Field::CoverSpin, V::Bool(spin)),
                    (Field::CoverPulse, V::Bool(pulse)),
                    (Field::Ring, V::Bool(ring)),
                    (Field::Ambient, V::Ambient(ambient)),
                    (Field::BgShapes, V::BgShapes(bg)),
                    (Field::ProgressWave, V::Bool(wave)),
                ]);
            }
            Self::Recs => {
                let Some(&(downloaded, share, with_new, explore, unheard)) = RECS.get(n) else { return out };
                out.extend([
                    (Field::MixesDownloadedOnly, V::Bool(downloaded)),
                    (Field::RadioNewShare, V::Share(share)),
                    (Field::RadioNewShareBy, V::ShareBy(BTreeMap::new())),
                    (Field::MixesWithNew, V::Bool(with_new)),
                    (Field::RadioExplore, V::Explore(explore)),
                    (Field::RadioUnheard, V::Unheard(unheard)),
                ]);
            }
            Self::Sources => {
                if n < SOURCE_PRESETS {
                    out.extend(SOURCE_FIELDS.iter().map(|&f| {
                        let Field::Source(k) = f else { unreachable!("only sources here") };
                        (f, V::Bool(source_row(k)[n]))
                    }));
                }
            }
            Self::Seeding => {
                let Some(&(no_seed, limits)) = SEED.get(n) else { return out };
                out.push((Field::NoSeed, V::Bool(no_seed)));
                if let Some((gb, days, ratio)) = limits {
                    out.extend([
                        (Field::SeedLimitGb, V::U32(gb)),
                        (Field::SeedDays, V::U32(days)),
                        (Field::SeedRatio, V::F32(ratio)),
                    ]);
                }
            }
            Self::Load => {
                let Some(&(fps, tray, downloads, analysis, separate, deep)) = LOAD.get(n) else { return out };
                out.extend([
                    (Field::FpsLimit, V::U32(fps)),
                    (Field::TrayKeepWindow, V::Bool(tray)),
                    (Field::AutoDownloadLimit, V::U32(downloads)),
                    (Field::StreamAnalysis, V::Bool(analysis)),
                    (Field::LyricsSeparate, V::Bool(separate)),
                    (Field::LyricsDeep, V::Bool(deep)),
                ]);
            }
            Self::Lyrics => {
                let Some(r) = LYRICS.get(n) else { return out };
                out.extend([(Field::LyricsStyle, V::U8(r.style)), (Field::LyricsUnit, V::U8(r.unit))]);
                if let Some((light, smooth)) = r.light {
                    out.extend([(Field::LyricsLightSpeed, V::F32(light)), (Field::LyricsSmooth, V::F32(smooth))]);
                }
                if let Some((height, speed)) = r.jump {
                    out.extend([(Field::LyricsWaveJump, V::F32(height)), (Field::LyricsJumpSpeed, V::F32(speed))]);
                }
                out.extend(r.lift.map(|l| (Field::LyricsLift, V::F32(l))));
                out.extend([
                    (Field::LyricsDim, V::F32(r.dim)),
                    (Field::LyricsGlow, V::Bool(r.glow)),
                    (Field::LyricsCascade, V::Bool(r.cascade)),
                    (Field::LyricsSoftEdges, V::Bool(r.soft_edges)),
                ]);
            }
        }
        out
    }

    /// The preset `p` is in; `None`: «Свои» (also for an area without
    /// presets). A field whose parent is off is not compared.
    pub fn current(self, p: &Prefs) -> Option<usize> {
        (0..self.names().len()).find(|&n| self.values(n).iter().all(|(f, v)| !f.counts(p) || f.matches(p, v)))
    }

    /// `p` with preset `n`, nothing kept: what the settings show before it
    /// is applied.
    pub fn with(self, p: &Prefs, n: usize) -> Prefs {
        let mut out = p.clone();
        for (f, v) in self.values(n) {
            f.set(&mut out, &v);
        }
        // «Ничего» / «Off» switches downloads to streaming-only mode: stop
        // likes from queuing download wishes while every source is off,
        // without coupling «Обычно» / «Всё» matching to `like_downloads`.
        if self == Self::Sources && n == 0 {
            out.like_downloads = false;
        }
        out
    }

    /// Preset `n` applied to `p` ([`crate::PrefPatch::Preset`]): from
    /// «Свои», the user's values are kept first for [`Self::custom`].
    pub fn apply(self, p: &mut Prefs, n: usize) {
        if n >= self.names().len() {
            return;
        }
        if self.current(p).is_none() {
            p.custom_presets.insert(self, self.snapshot(p));
        }
        *p = self.with(p, n);
    }

    /// The area's fields as `p` has them.
    pub fn snapshot(self, p: &Prefs) -> Snapshot {
        self.fields().iter().map(|&f| (f, f.get(p))).collect()
    }

    /// `p` with the values kept for «Свои» back; `None`: none were kept.
    pub fn custom(self, p: &Prefs) -> Option<Prefs> {
        let kept = p.custom_presets.get(&self)?;
        let mut out = p.clone();
        for (f, v) in kept {
            f.set(&mut out, v);
        }
        Some(out)
    }

    /// «Свои» is offered: values were kept, or the fields match no preset.
    pub fn custom_shown(self, p: &Prefs) -> bool {
        !self.names().is_empty() && (p.custom_presets.contains_key(&self) || self.current(p).is_none())
    }
}

impl Field {
    /// The area whose presets own the field.
    pub const fn area(self) -> Area {
        match self {
            Self::CoverShape
            | Self::CoverSpin
            | Self::CoverPulse
            | Self::Ring
            | Self::RingBeat
            | Self::SpinRing
            | Self::Ambient
            | Self::BgShapes
            | Self::ProgressWave => Area::Track,
            Self::MixesDownloadedOnly
            | Self::RadioNewShare
            | Self::RadioNewShareBy
            | Self::MixesWithNew
            | Self::RadioExplore
            | Self::RadioUnheard => Area::Recs,
            Self::Source(_) => Area::Sources,
            Self::NoSeed | Self::SeedLimitGb | Self::SeedDays | Self::SeedRatio => Area::Seeding,
            Self::FpsLimit
            | Self::TrayKeepWindow
            | Self::AutoDownloadLimit
            | Self::StreamAnalysis
            | Self::LyricsSeparate
            | Self::LyricsDeep => Area::Load,
            Self::LyricsStyle
            | Self::LyricsUnit
            | Self::LyricsLightSpeed
            | Self::LyricsSmooth
            | Self::LyricsWaveJump
            | Self::LyricsJumpSpeed
            | Self::LyricsLift
            | Self::LyricsDim
            | Self::LyricsGlow
            | Self::LyricsCascade
            | Self::LyricsSoftEdges => Area::Lyrics,
        }
    }

    /// The field as `p` has it.
    pub fn get(self, p: &Prefs) -> FieldValue {
        use FieldValue as V;
        match self {
            Self::CoverShape => V::Shape(p.cover_shape),
            Self::CoverSpin => V::Bool(p.cover_spin),
            Self::CoverPulse => V::Bool(p.cover_pulse),
            Self::Ring => V::Bool(p.ring),
            Self::RingBeat | Self::SpinRing => V::Bool(p.ring),
            Self::Ambient => V::Ambient(p.ambient),
            Self::BgShapes => V::BgShapes(p.bg_shapes),
            Self::ProgressWave => V::Bool(p.progress_wave),
            Self::MixesDownloadedOnly => V::Bool(p.mixes_downloaded_only),
            Self::RadioNewShare => V::Share(p.radio_new_share),
            Self::RadioNewShareBy => V::ShareBy(p.radio_new_share_by.clone()),
            Self::MixesWithNew => V::Bool(p.mixes_with_new),
            Self::RadioExplore => V::Explore(p.radio_explore),
            Self::RadioUnheard => V::Unheard(p.radio_unheard),
            Self::Source(k) => V::Bool(p.source_on(k)),
            Self::NoSeed => V::Bool(p.no_seed),
            Self::SeedLimitGb => V::U32(p.seed_limit_gb),
            Self::SeedDays => V::U32(p.seed_days),
            Self::SeedRatio => V::F32(p.seed_ratio),
            Self::FpsLimit => V::U32(p.fps_limit),
            Self::TrayKeepWindow => V::Bool(p.tray_keep_window),
            Self::AutoDownloadLimit => V::U32(p.auto_download_limit),
            Self::StreamAnalysis => V::Bool(p.stream_analysis),
            Self::LyricsSeparate => V::Bool(p.lyrics_separate),
            Self::LyricsDeep => V::Bool(p.lyrics_deep),
            Self::LyricsStyle => V::U8(p.lyrics_style),
            Self::LyricsUnit => V::U8(p.lyrics_unit),
            Self::LyricsLightSpeed => V::F32(p.lyrics_light_speed),
            Self::LyricsSmooth => V::F32(p.lyrics_smooth),
            Self::LyricsWaveJump => V::F32(p.lyrics_wave_jump),
            Self::LyricsJumpSpeed => V::F32(p.lyrics_jump_speed),
            Self::LyricsLift => V::F32(p.lyrics_lift),
            Self::LyricsDim => V::F32(p.lyrics_dim),
            Self::LyricsGlow => V::Bool(p.lyrics_glow),
            Self::LyricsCascade => V::Bool(p.lyrics_cascade),
            Self::LyricsSoftEdges => V::Bool(p.lyrics_soft_edges),
        }
    }

    /// Writes `v` into `p`; a value of another kind changes nothing.
    pub fn set(self, p: &mut Prefs, v: &FieldValue) {
        use FieldValue as V;
        match (self, v) {
            (Self::CoverShape, V::Shape(s)) => p.cover_shape = *s,
            (Self::CoverSpin, V::Bool(b)) => p.cover_spin = *b,
            (Self::CoverPulse, V::Bool(b)) => p.cover_pulse = *b,
            (Self::Ring, V::Bool(b)) => p.ring = *b,
            (Self::Ambient, V::Ambient(a)) => p.ambient = *a,
            (Self::BgShapes, V::BgShapes(b)) => p.bg_shapes = *b,
            (Self::ProgressWave, V::Bool(b)) => p.progress_wave = *b,
            (Self::MixesDownloadedOnly, V::Bool(b)) => p.mixes_downloaded_only = *b,
            (Self::RadioNewShare, V::Share(s)) => p.radio_new_share = *s,
            (Self::RadioNewShareBy, V::ShareBy(m)) => p.radio_new_share_by = m.clone(),
            (Self::MixesWithNew, V::Bool(b)) => p.mixes_with_new = *b,
            (Self::RadioExplore, V::Explore(e)) => p.radio_explore = *e,
            (Self::RadioUnheard, V::Unheard(u)) => p.radio_unheard = *u,
            (Self::Source(k), V::Bool(on)) => {
                if p.source_on(k) != *on {
                    let mut order = p.source_order();
                    if let Some(s) = order.iter_mut().find(|s| s.key == k) {
                        s.on = *on;
                    }
                    p.download_sources = order;
                }
            }
            (Self::NoSeed, V::Bool(b)) => p.no_seed = *b,
            (Self::SeedLimitGb, V::U32(n)) => p.seed_limit_gb = *n,
            (Self::SeedDays, V::U32(n)) => p.seed_days = *n,
            (Self::SeedRatio, V::F32(x)) => p.seed_ratio = *x,
            (Self::FpsLimit, V::U32(n)) => p.fps_limit = *n,
            (Self::TrayKeepWindow, V::Bool(b)) => p.tray_keep_window = *b,
            (Self::AutoDownloadLimit, V::U32(n)) => p.auto_download_limit = *n,
            (Self::StreamAnalysis, V::Bool(b)) => p.stream_analysis = *b,
            (Self::LyricsSeparate, V::Bool(b)) => p.lyrics_separate = *b,
            (Self::LyricsDeep, V::Bool(b)) => p.lyrics_deep = *b,
            (Self::LyricsStyle, V::U8(n)) => p.lyrics_style = *n,
            (Self::LyricsUnit, V::U8(n)) => p.lyrics_unit = *n,
            (Self::LyricsLightSpeed, V::F32(x)) => p.lyrics_light_speed = *x,
            (Self::LyricsSmooth, V::F32(x)) => p.lyrics_smooth = *x,
            (Self::LyricsWaveJump, V::F32(x)) => p.lyrics_wave_jump = *x,
            (Self::LyricsJumpSpeed, V::F32(x)) => p.lyrics_jump_speed = *x,
            (Self::LyricsLift, V::F32(x)) => p.lyrics_lift = *x,
            (Self::LyricsDim, V::F32(x)) => p.lyrics_dim = *x,
            (Self::LyricsGlow, V::Bool(b)) => p.lyrics_glow = *b,
            (Self::LyricsCascade, V::Bool(b)) => p.lyrics_cascade = *b,
            (Self::LyricsSoftEdges, V::Bool(b)) => p.lyrics_soft_edges = *b,
            _ => {}
        }
    }

    /// `p` has the preset's value `v`. The share by the kind of radio
    /// matches when no kind differs from the share everywhere (a preset
    /// clears it).
    pub fn matches(self, p: &Prefs, v: &FieldValue) -> bool {
        match (self, v) {
            (Self::RadioNewShareBy, _) => p.radio_new_share_by.values().all(|s| *s == p.radio_new_share),
            (_, FieldValue::F32(x)) => matches!(self.get(p), FieldValue::F32(y) if (x - y).abs() < 1e-3),
            _ => self.get(p) == *v,
        }
    }

    /// The field counts in `p`: its parent row is on (seeding for its
    /// limits, new music for the random songs); the ring's old rows never.
    /// One that does not count never makes a preset «Свои».
    pub fn counts(self, p: &Prefs) -> bool {
        match self {
            Self::RingBeat | Self::SpinRing => false,
            Self::SeedLimitGb | Self::SeedDays | Self::SeedRatio => !p.no_seed,
            Self::RadioExplore => p.radio_new_share != RadioNewShare::None,
            // A line that lights whole (Focus by letters) has no speed and
            // no smoothing; only the wave jumps; only karaoke floats up.
            Self::LyricsLightSpeed | Self::LyricsSmooth => !(p.lyrics_style == 1 && p.lyrics_unit == crate::LYRICS_BY_LETTERS),
            Self::LyricsWaveJump | Self::LyricsJumpSpeed => p.lyrics_style == 2,
            Self::LyricsLift => p.lyrics_style == 0,
            _ => true,
        }
    }
}

/// Prefs written with the settings of revision `stored` (0: before the
/// presets) take this revision once: an area matching no preset keeps
/// the user's values for «Свои» (nothing else changes), and the settings
/// open in «Подробно» when `deep` (the owner's own build) — a new user's
/// prefs never come here.
pub fn upgrade(p: &mut Prefs, stored: u8, deep: bool) {
    if stored < 1 {
        for area in Area::ALL {
            if !area.names().is_empty() && area.current(p).is_none() && !p.custom_presets.contains_key(&area) {
                p.custom_presets.insert(area, area.snapshot(p));
            }
        }
        p.settings_deep = deep;
    }
    p.settings_rev = SETTINGS_REV;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_presets() -> impl Iterator<Item = Area> {
        Area::ALL.into_iter().filter(|a| !a.names().is_empty())
    }

    #[test]
    fn each_preset_matches_itself_once_applied() {
        for base in [Prefs::default(), Prefs::first_start()] {
            for area in with_presets() {
                for n in 0..area.names().len() {
                    let p = area.with(&base, n);
                    assert_eq!(area.current(&p), Some(n), "{area:?} {n}");
                    let mut q = base.clone();
                    area.apply(&mut q, n);
                    assert_eq!(area.current(&q), Some(n), "{area:?} {n} applied");
                }
            }
        }
    }

    #[test]
    fn presets_of_one_area_differ() {
        for area in with_presets() {
            for a in 0..area.names().len() {
                for b in 0..area.names().len() {
                    let p = area.with(&Prefs::default(), a);
                    assert_eq!(area.current(&area.with(&p, b)) == Some(a), a == b, "{area:?} {a} {b}");
                }
            }
        }
    }

    #[test]
    fn a_first_start_is_in_the_planned_presets() {
        let p = Prefs::first_start();
        assert_eq!(Area::Recs.current(&p), Some(1), "Сбалансировано");
        assert_eq!(Area::Track.current(&p), Some(2), "Максимум");
        assert_eq!(Area::Sources.current(&p), Some(1), "Обычно");
        assert_eq!(Area::Seeding.current(&p), Some(1), "Обычно");
        assert_eq!(Area::Load.current(&p), Some(2), "Быстро");
        assert_eq!(Area::Lyrics.current(&p), Some(0), "Караоке");
        for area in Area::ALL {
            assert!(!area.custom_shown(&p), "{area:?}");
        }
    }

    #[test]
    fn the_old_defaults_are_where_the_plan_says() {
        let p = Prefs::default();
        assert_eq!(Area::Track.current(&p), Some(1), "Живо");
        assert_eq!(Area::Sources.current(&p), Some(1), "Обычно");
        assert_eq!(Area::Recs.current(&p), None, "mixes without new music");
        assert_eq!(Area::Seeding.current(&p), None, "ratio 2.0");
        assert_eq!(Area::Load.current(&p), None, "60 frames");
        assert_eq!(Area::Lyrics.current(&p), None, "the look before the presets");
        assert!(Area::Lyrics.custom_shown(&p));
    }

    #[test]
    fn fields_whose_parent_is_off_do_not_count() {
        let none = Area::Seeding.with(&Prefs::default(), 0);
        let p = Prefs { seed_limit_gb: 7, seed_days: 1, seed_ratio: 9.0, ..none };
        assert_eq!(Area::Seeding.current(&p), Some(0));
        let mine = Area::Recs.with(&Prefs::default(), 0);
        for explore in RadioExplore::ALL {
            assert_eq!(Area::Recs.current(&Prefs { radio_explore: explore, ..mine.clone() }), Some(0));
        }
        // With the parent on they count.
        let shared = Area::Seeding.with(&Prefs::default(), 1);
        assert_eq!(Area::Seeding.current(&Prefs { seed_days: 1, ..shared }), None);
    }

    /// A «Свои» kept with the ring's old rows («В такт», «Вращение») brings
    /// back the rest and changes nothing for them; the presets own them no
    /// more.
    #[test]
    fn the_rings_old_rows_are_no_presets_part() {
        assert!(!Area::Track.fields().contains(&Field::RingBeat) && !Area::Track.fields().contains(&Field::SpinRing));
        let mut p = Prefs::first_start();
        p.custom_presets.insert(
            Area::Track,
            vec![(Field::CoverShape, FieldValue::Shape(CoverShape::Heart)), (Field::RingBeat, FieldValue::Bool(false)), (Field::SpinRing, FieldValue::Bool(false))],
        );
        let back = Area::Track.custom(&p).unwrap();
        assert_eq!(back.cover_shape, CoverShape::Heart);
        assert_eq!(back.ring, p.ring);
    }

    #[test]
    fn the_rest_of_a_group_never_makes_it_custom() {
        let p = Prefs { cover_ccw: false, ring_style: crate::RingStyle::Bars, bg_shapes_count: 30, ambient_strength: 2.0, ..Prefs::first_start() };
        assert_eq!(Area::Track.current(&p), Some(2));
        let p = Prefs { upload_limit_kbps: 100, download_limit_kbps: 5, ..Prefs::first_start() };
        assert_eq!(Area::Seeding.current(&p), Some(1));
    }

    #[test]
    fn custom_brings_back_every_field() {
        let mut p = Prefs {
            cover_shape: CoverShape::Heart,
            cover_spin: false,
            ring_style: crate::RingStyle::Bars,
            ambient: Ambient::Off,
            no_seed: false,
            seed_limit_gb: 10,
            seed_days: 3,
            seed_ratio: 1.25,
            fps_limit: 90,
            auto_download_limit: 5,
            mixes_downloaded_only: true,
            radio_new_share: RadioNewShare::More,
            radio_explore: RadioExplore::Often,
            ..Prefs::default()
        };
        p.radio_new_share_by.insert(RadioKind::Artist, RadioNewShare::None);
        p.download_sources = vec![crate::SourceSwitch { key: SourceKey::Squidify, on: true }, crate::SourceSwitch { key: SourceKey::Torrents, on: false }];
        let mine = p.clone();
        for area in with_presets() {
            let before: Vec<_> = area.snapshot(&p);
            let custom = area.current(&p).is_none();
            area.apply(&mut p, 0);
            assert_eq!(area.current(&p), Some(0));
            assert!(area.custom_shown(&p) == custom, "{area:?}");
            if custom {
                let back = area.custom(&p).unwrap();
                assert_eq!(area.snapshot(&back), before, "{area:?}");
                p = back;
            }
        }
        // Every owned field is back; the source order too.
        for area in with_presets() {
            assert_eq!(area.snapshot(&p), area.snapshot(&mine), "{area:?}");
        }
        assert_eq!(p.source_order(), mine.source_order());
        assert_eq!(p.radio_new_share_by, mine.radio_new_share_by);
    }

    #[test]
    fn a_preset_over_a_preset_keeps_the_snapshot() {
        let mut p = Prefs { fps_limit: 90, ..Prefs::default() };
        Area::Load.apply(&mut p, 0);
        let kept = p.custom_presets.get(&Area::Load).cloned();
        Area::Load.apply(&mut p, 2);
        assert_eq!(p.custom_presets.get(&Area::Load).cloned(), kept, "from a preset: the snapshot stays");
        assert_eq!(Area::Load.custom(&p).unwrap().fps_limit, 90);
        // A preset from a first start keeps nothing: no «Свои».
        let mut f = Prefs::first_start();
        Area::Load.apply(&mut f, 0);
        assert!(!f.custom_presets.contains_key(&Area::Load) && !Area::Load.custom_shown(&f));
    }

    #[test]
    fn the_recs_preset_clears_the_share_by_kind() {
        let mut p = Prefs::first_start();
        p.radio_new_share_by.insert(RadioKind::Mix, RadioNewShare::None);
        assert_eq!(Area::Recs.current(&p), None);
        // The same share by kind as everywhere: still the preset.
        let same = Prefs { radio_new_share_by: [(RadioKind::Mix, RadioNewShare::Some)].into(), ..Prefs::first_start() };
        assert_eq!(Area::Recs.current(&same), Some(1));
        Area::Recs.apply(&mut p, 2);
        assert!(p.radio_new_share_by.is_empty());
        assert_eq!(Area::Recs.custom(&p).unwrap().radio_new_share_by.get(&RadioKind::Mix), Some(&RadioNewShare::None));
    }

    #[test]
    fn sources_keep_their_order() {
        let order = vec![
            crate::SourceSwitch { key: SourceKey::Archive, on: false },
            crate::SourceSwitch { key: SourceKey::Soulseek, on: true },
        ];
        let p = Prefs { download_sources: order, ..Prefs::default() };
        let keys = |p: &Prefs| p.source_order().iter().map(|s| s.key).collect::<Vec<_>>();
        for n in 0..Area::Sources.names().len() {
            let q = Area::Sources.with(&p, n);
            assert_eq!(keys(&q), keys(&p));
        }
    }

    #[test]
    fn source_presets_cover_every_switch() {
        let area = Area::Sources;
        assert_eq!(area.names_in(Locale::Ru), ["Ничего", "Обычно", "Всё"]);
        assert_eq!(area.names_in(Locale::En), ["Off", "Usual", "All"]);
        assert!(area.values(3).is_empty());

        let all = area.with(&Prefs::default(), 2);
        let off = area.with(&all, 0);
        let usual = area.with(&off, 1);
        for key in SourceKey::ALL {
            assert!(all.source_on(key), "{key:?}");
            assert!(!off.source_on(key), "{key:?}");
            let enabled = !matches!(key, SourceKey::Soulseek | SourceKey::Squidify | SourceKey::Soundcloud | SourceKey::Monochrome);
            assert_eq!(usual.source_on(key), enabled, "{key:?}");
        }
    }

    #[test]
    fn sources_off_preset_disables_like_downloads_without_coupling_other_presets() {
        let area = Area::Sources;
        let base = Prefs { like_downloads: true, ..Prefs::first_start() };

        // Preview (`with`) and `apply` of «Ничего» / «Off» both disable `like_downloads`.
        let preview_off = area.with(&base, 0);
        assert!(!preview_off.like_downloads);
        assert_eq!(area.current(&preview_off), Some(0));

        let mut p = base.clone();
        area.apply(&mut p, 0);
        assert!(!p.like_downloads);
        assert!(SourceKey::ALL.iter().all(|&k| !p.source_on(k)));
        assert_eq!(area.current(&p), Some(0));

        // «Обычно» and «Всё» leave `like_downloads` untouched and still match regardless of its value.
        for n in [1, 2] {
            let mut from_false = p.clone();
            area.apply(&mut from_false, n);
            assert!(!from_false.like_downloads, "preset {n} must not force like_downloads on");
            assert_eq!(area.current(&from_false), Some(n));

            let mut from_true = base.clone();
            area.apply(&mut from_true, n);
            assert!(from_true.like_downloads, "preset {n} must keep like_downloads on");
            assert_eq!(area.current(&from_true), Some(n));
        }

        // Changing `like_downloads` never turns «Ничего», «Обычно», or «Всё» into «Свои».
        for n in 0..area.names().len() {
            let preset = area.with(&base, n);
            assert_eq!(area.current(&Prefs { like_downloads: true, ..preset.clone() }), Some(n));
            assert_eq!(area.current(&Prefs { like_downloads: false, ..preset }), Some(n));
        }
    }

    /// The switches of the old «Законное» (Bandcamp and Internet Archive
    /// alone) stay as they are and read as «Свои»; «Обычно» from there
    /// keeps them for «Свои».
    #[test]
    fn the_old_lawful_preset_is_custom() {
        let mut p = Prefs::first_start();
        for k in SourceKey::ALL {
            let on = matches!(k, SourceKey::Bandcamp | SourceKey::Archive);
            Field::Source(k).set(&mut p, &FieldValue::Bool(on));
        }
        assert_eq!(Area::Sources.current(&p), None);
        assert!(Area::Sources.custom_shown(&p));
        let lawful = p.clone();
        Area::Sources.apply(&mut p, 1);
        assert_eq!(Area::Sources.current(&p), Some(1));
        let back = Area::Sources.custom(&p).expect("kept for «Свои»");
        assert_eq!(Area::Sources.snapshot(&back), Area::Sources.snapshot(&lawful));
    }

    #[test]
    fn no_preset_replaces_or_converts_by_itself() {
        for base in [Prefs::default(), Prefs::first_start()] {
            for area in with_presets() {
                for n in 0..area.names().len() {
                    let p = area.with(&base, n);
                    assert_eq!((p.upgrade_auto, p.fake_flac_auto), (base.upgrade_auto, base.fake_flac_auto));
                }
            }
        }
    }

    #[test]
    fn every_field_belongs_to_its_area() {
        for area in Area::ALL {
            for f in area.fields() {
                assert_eq!(f.area(), area, "{f:?}");
            }
            for n in 0..area.names().len() {
                for (f, _) in area.values(n) {
                    assert!(area.fields().contains(&f), "{area:?} {f:?}");
                }
            }
        }
    }

    /// «Фокус» and «Волна» come after the four looks there were, so a
    /// chosen look keeps its place; both locales name the same six.
    #[test]
    fn the_lyrics_looks_keep_their_places_in_both_locales() {
        let (ru, en) = (Area::Lyrics.names_in(Locale::Ru), Area::Lyrics.names_in(Locale::En));
        assert_eq!(ru.len(), LYRICS.len());
        assert_eq!(en.len(), LYRICS.len());
        assert_eq!(ru, ["Караоке", "Спокойно", "Прыжок", "Чётко", "Фокус", "Волна"]);
        assert_eq!(en, ["Karaoke", "Calm", "Bounce", "Crisp", "Focus", "Wave"]);
        for n in 0..LYRICS.len() {
            assert!(!Area::Lyrics.values(n).is_empty(), "{n}");
        }
        assert!(Area::Lyrics.values(LYRICS.len()).is_empty());
    }

    /// «Фокус» is the timed Focus (a word at a time, its light and
    /// smoothness its own), not «Спокойно» again; «Волна» is a lower,
    /// quicker wave by letters, not «Прыжок» again. Every value is inside
    /// what its row allows.
    #[test]
    fn focus_and_wave_are_looks_of_their_own() {
        let (calm, bounce, focus, wave) = (&LYRICS[1], &LYRICS[2], &LYRICS[4], &LYRICS[5]);
        assert_eq!((focus.style, calm.style), (1, 1));
        assert_eq!(focus.unit, crate::LYRICS_BY_WORDS);
        assert!(focus.light.is_some() && calm.light.is_none());
        assert!(focus.jump.is_none() && focus.lift.is_none());
        assert_eq!((wave.style, bounce.style), (2, 2));
        assert_eq!(wave.unit, crate::LYRICS_BY_LETTERS);
        assert_ne!(wave.unit, bounce.unit);
        let ((height, speed), (b_height, b_speed)) = (wave.jump.unwrap(), bounce.jump.unwrap());
        assert!(height < b_height && speed > b_speed, "lower and quicker than «Прыжок»");
        assert!(wave.lift.is_none());
        for (n, r) in LYRICS.iter().enumerate() {
            assert!(r.style <= 2 && r.unit <= crate::LYRICS_BY_WORDS, "{n}");
            assert!((0.0..=1.0).contains(&r.dim), "{n}");
            if let Some((light, smooth)) = r.light {
                assert!((0.0..=1.0).contains(&light) && (0.0..=1.0).contains(&smooth), "{n}");
            }
            if let Some((height, speed)) = r.jump {
                assert!((0.0..=2.0).contains(&height) && (0.5..=2.0).contains(&speed), "{n}");
            }
            if let Some(lift) = r.lift {
                assert!((0.0..=1.0).contains(&lift), "{n}");
            }
        }
        // Each is found as itself and as no other.
        for n in [4, 5] {
            let p = Area::Lyrics.with(&Prefs::first_start(), n);
            assert_eq!(Area::Lyrics.current(&p), Some(n));
            assert_eq!(Area::Lyrics.current(&Area::Lyrics.with(&p, 0)), Some(0));
        }
    }

    /// A look changes its own rows only: the size, the lead, the return,
    /// the soft edges' depth and blur stay; «Фокус» over «Волна» leaves the
    /// wave's jump as it was (it is not Focus's), so «Волна» again finds it.
    #[test]
    fn a_lyrics_look_leaves_the_other_rows() {
        let base = Prefs {
            lyrics_scale: 1.2,
            lyrics_lead: 0.2,
            lyrics_return_s: 2.5,
            lyrics_soft_strength: 0.7,
            lyrics_soft_depth: 0.3,
            lyrics_soft_fade: 0.4,
            ..Prefs::first_start()
        };
        for n in 0..LYRICS.len() {
            let p = Area::Lyrics.with(&base, n);
            assert_eq!(
                (p.lyrics_scale, p.lyrics_lead, p.lyrics_return_s, p.lyrics_soft_strength, p.lyrics_soft_depth, p.lyrics_soft_fade),
                (1.2, 0.2, 2.5, 0.7, 0.3, 0.4),
                "{n}"
            );
        }
        let wave = Area::Lyrics.with(&base, 5);
        let focus = Area::Lyrics.with(&wave, 4);
        assert_eq!((focus.lyrics_wave_jump, focus.lyrics_jump_speed), (wave.lyrics_wave_jump, wave.lyrics_jump_speed));
        assert_eq!(Area::Lyrics.current(&focus), Some(4));
        assert_eq!(Area::Lyrics.current(&Area::Lyrics.with(&focus, 5)), Some(5));
    }

    /// «Свои» survives going through the new looks one after another.
    #[test]
    fn custom_survives_the_new_lyrics_looks() {
        let mut p = Prefs { lyrics_dim: 0.33, lyrics_wave_jump: 1.7, lyrics_style: 2, ..Prefs::first_start() };
        assert_eq!(Area::Lyrics.current(&p), None);
        let mine = Area::Lyrics.snapshot(&p);
        for n in [4, 5, 1, 4, 0, 5] {
            Area::Lyrics.apply(&mut p, n);
            assert_eq!(Area::Lyrics.current(&p), Some(n));
            assert!(Area::Lyrics.custom_shown(&p));
        }
        let back = Area::Lyrics.custom(&p).expect("kept for «Свои»");
        assert_eq!(Area::Lyrics.snapshot(&back), mine);
        assert_eq!(Area::Lyrics.current(&back), None);
    }

    #[test]
    fn the_snapshot_is_kept_once() {
        let mut p = Prefs::default();
        upgrade(&mut p, 0, false);
        assert_eq!(p.settings_rev, SETTINGS_REV);
        let kept: Vec<_> = p.custom_presets.keys().copied().collect();
        assert_eq!(kept, vec![Area::Recs, Area::Lyrics, Area::Seeding, Area::Load]);
        // Read again (revision 1 now) after a change: the snapshot stays.
        p.fps_limit = 30;
        let before = p.custom_presets.clone();
        upgrade(&mut p, SETTINGS_REV, true);
        assert_eq!(p.custom_presets, before);
        assert!(!p.settings_deep, "only old prefs take the mode");
        // Nothing but the snapshots changes.
        let mut q = Prefs::default();
        upgrade(&mut q, 0, true);
        assert!(q.settings_deep);
        assert_eq!(Prefs { custom_presets: BTreeMap::new(), settings_deep: false, ..q }, Prefs::default());
    }
}
