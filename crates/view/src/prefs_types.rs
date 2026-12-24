use super::*;

/// The default of [`Prefs::cover_spin_s`] and its range in the settings.
pub const COVER_SPIN_S: f32 = 48.0;
pub const COVER_SPIN_RANGE: std::ops::RangeInclusive<f32> = 12.0..=90.0;
/// Seconds a turn of the ring around the cover takes ([`Prefs::ring`]).
pub const RING_SPIN_S: f32 = 36.0;
/// The default of [`Prefs::cover_pulse_strength`] and its range.
pub const COVER_PULSE: f32 = 0.08;
pub const COVER_PULSE_RANGE: std::ops::RangeInclusive<f32> = 0.02..=0.15;
/// The range of [`Prefs::ui_scale`] and its step (80–150 % by 10).
pub const UI_SCALE_RANGE: std::ops::RangeInclusive<f32> = 0.8..=1.5;
pub const UI_SCALE_STEP: f32 = 0.1;

/// `scale` on a step of [`UI_SCALE_STEP`] inside [`UI_SCALE_RANGE`] (a
/// value that is not a number: 100 %).
pub fn ui_scale(scale: f32) -> f32 {
    if !scale.is_finite() {
        return 1.0;
    }
    // Divided rather than multiplied: 1.1 comes out as the 1.1 written.
    let per = (1.0 / UI_SCALE_STEP).round();
    ((scale * per).round() / per).clamp(*UI_SCALE_RANGE.start(), *UI_SCALE_RANGE.end())
}

/// The scale `steps` steps of [`UI_SCALE_STEP`] from `scale` (Ctrl+= one
/// up, Ctrl+- one down), inside the range.
pub fn ui_scale_step(scale: f32, steps: i32) -> f32 {
    let per = (1.0 / UI_SCALE_STEP).round();
    ui_scale(((ui_scale(scale) * per).round() + steps as f32) / per)
}

/// An item of a track's menu whose place «Меню трека» chooses. The names
/// are kept in the prefs: an item is never renamed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackMenuItem {
    Radio,
    Album,
    Artist,
    Share,
    /// «Источник и качество».
    Info,
    /// «Скорость и эквалайзер» of the playing track, «Скорость…» of a row.
    Sound,
    Visualizer,
    /// «Редактировать теги…».
    Tags,
    /// «Изменить текст…».
    LyricsEdit,
    /// «Скачать» of a track with no file («Скачать альбом» stays in
    /// «Файл»).
    Download,
    /// «Найти качество лучше» of a track with a file.
    Torrents,
    /// «Выбрать раздачу…» of a track with no file (the indexer's search).
    /// Until it is placed it stands where [`Self::Torrents`] does: the two
    /// were one item before.
    PickRelease,
    /// «В файле другая песня».
    WrongFile,
    Dislike,
    /// «Не рекомендовать исполнителя».
    Ban,
}

impl TrackMenuItem {
    /// Every item, in the order of the menu.
    pub const ALL: [Self; 15] = [
        Self::Radio,
        Self::Album,
        Self::Artist,
        Self::Share,
        Self::Info,
        Self::Sound,
        Self::Visualizer,
        Self::Tags,
        Self::LyricsEdit,
        Self::Torrents,
        Self::WrongFile,
        Self::Download,
        Self::PickRelease,
        Self::Dislike,
        Self::Ban,
    ];

    /// The item's name in the settings in `loc`.
    pub const fn label_in(self, loc: Locale) -> &'static str {
        let v = view_in(loc);
        match self {
            Self::Radio => v.menu_radio,
            Self::Album => v.menu_album,
            Self::Artist => v.menu_artist,
            Self::Share => v.menu_share,
            Self::Info => v.menu_info,
            Self::Sound => v.menu_sound,
            Self::Visualizer => v.menu_visualizer,
            Self::Tags => v.menu_tags,
            Self::LyricsEdit => v.menu_lyrics,
            Self::Download => v.menu_download,
            Self::Torrents => v.menu_torrents,
            Self::PickRelease => v.menu_pick_release,
            Self::WrongFile => v.menu_wrong_file,
            Self::Dislike => v.menu_dislike,
            Self::Ban => v.menu_ban,
        }
    }

    /// The item's name in the settings in the active process locale.
    pub fn label(self) -> &'static str {
        self.label_in(locale())
    }

    /// Where the item stands until the settings say otherwise.
    pub fn default_place(self) -> TrackMenuPlace {
        match self {
            Self::Info | Self::Tags | Self::LyricsEdit | Self::Torrents | Self::PickRelease | Self::WrongFile => {
                TrackMenuPlace::File
            }
            _ => TrackMenuPlace::Menu,
        }
    }
}

/// Where an item of a track's menu stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackMenuPlace {
    /// In the menu itself.
    Menu,
    /// In its «Файл» submenu.
    File,
    Hidden,
}

impl TrackMenuPlace {
    pub const ALL: [Self; 3] = [Self::Menu, Self::File, Self::Hidden];
}

/// One line of [`Prefs::track_menu`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrackMenuSlot {
    pub item: TrackMenuItem,
    pub place: TrackMenuPlace,
}

impl TrackMenuSlot {
    /// Where `item` stands by `slots` (the last line about it counts).
    pub fn place_of(slots: &[Self], item: TrackMenuItem) -> TrackMenuPlace {
        let own = |item: TrackMenuItem| slots.iter().rev().find(|s| s.item == item).map(|s| s.place);
        match (own(item), item) {
            (Some(place), _) => place,
            // Saved while «Выбрать раздачу…» and «Найти качество лучше»
            // were one item: it goes where that one went.
            (None, TrackMenuItem::PickRelease) => own(TrackMenuItem::Torrents).unwrap_or(item.default_place()),
            (None, _) => item.default_place(),
        }
    }
}

impl Prefs {
    pub fn is_low_bandwidth(&self) -> bool {
        self.low_bandwidth
    }

    pub fn allow_bg_recs(&self) -> bool {
        !self.low_bandwidth && self.net_bg_recs
    }

    pub fn allow_bg_enrichment(&self) -> bool {
        !self.low_bandwidth && self.net_bg_enrichment
    }

    pub fn allow_bg_upgrades(&self) -> bool {
        !self.low_bandwidth && self.net_bg_upgrades
    }

    pub fn allow_bg_previews(&self) -> bool {
        !self.low_bandwidth && self.net_bg_previews
    }

    /// Where `item` of a track's menu stands.
    pub fn track_menu_place(&self, item: TrackMenuItem) -> TrackMenuPlace {
        TrackMenuSlot::place_of(&self.track_menu, item)
    }

    /// Puts `item` at `place`; only what differs from the default is kept.
    pub fn set_track_menu_place(&mut self, item: TrackMenuItem, place: TrackMenuPlace) {
        // «Найти качество лучше» placed while «Выбрать раздачу…» has no
        // line of its own: the latter keeps where it stands now (where a
        // layout saved before the split put both, or its default) on a line
        // of its own, so moving one never moves the other. Only a layout
        // saved before the split has a `torrents` line without a
        // `pick_release` one, and only there does [`TrackMenuSlot::place_of`]
        // fall back.
        if item == TrackMenuItem::Torrents && !self.track_menu.iter().any(|s| s.item == TrackMenuItem::PickRelease) {
            let now = self.track_menu_place(TrackMenuItem::PickRelease);
            self.track_menu.push(TrackMenuSlot { item: TrackMenuItem::PickRelease, place: now });
        }
        self.track_menu.retain(|s| s.item != item);
        if place != item.default_place() || (item == TrackMenuItem::PickRelease && self.track_menu.iter().any(|s| s.item == TrackMenuItem::Torrents)) {
            self.track_menu.push(TrackMenuSlot { item, place });
        }
        // With no `torrents` line nothing falls back: a `pick_release` line
        // at its default says nothing.
        if !self.track_menu.iter().any(|s| s.item == TrackMenuItem::Torrents) {
            self.track_menu.retain(|s| !(s.item == TrackMenuItem::PickRelease && s.place == TrackMenuItem::PickRelease.default_place()));
        }
    }
}

/// A row of Главная that gets more cards at its end ([`Command::HomeMore`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum HomeRow {
    /// «Миксы для тебя».
    Mixes,
    /// «Слушать снова».
    ListenAgain,
    /// «Новое для тебя».
    New,
}

/// A section of Главная («Разделы главной»).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum HomeSection {
    /// «Быстрый доступ».
    Shortcuts,
    /// «Миксы дня», a row there no longer is (its mixes stand in «Миксы
    /// для тебя»): kept so that a list saved with it still reads; it is in
    /// no order and no list ([`HomeSectionSwitch::complete`]).
    Daily,
    /// «Миксы для тебя».
    Mixes,
    /// «Слушать снова».
    ListenAgain,
    /// «Плитки дня».
    OfDay,
    /// «Из библиотеки».
    FromLibrary,
    /// «Новое».
    New,
    /// «Релизы».
    Releases,
}

impl HomeSection {
    /// Every section in Главная's default order.
    pub const ALL: [Self; 7] = [
        Self::Shortcuts,
        Self::Mixes,
        Self::ListenAgain,
        Self::OfDay,
        Self::FromLibrary,
        Self::New,
        Self::Releases,
    ];

    pub const fn label_in(self, loc: Locale) -> &'static str {
        let v = view_in(loc);
        match self {
            Self::Shortcuts => v.home_shortcuts,
            Self::Daily => v.home_daily,
            Self::Mixes => v.home_mixes,
            Self::ListenAgain => v.home_listen_again,
            Self::OfDay => v.home_of_day,
            Self::FromLibrary => v.home_from_library,
            Self::New => v.home_new,
            Self::Releases => v.home_releases,
        }
    }

    /// The section's name in the active process locale.
    pub fn label(self) -> &'static str {
        self.label_in(locale())
    }
}

/// One line of [`Prefs::home_sections`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HomeSectionSwitch {
    pub key: HomeSection,
    pub on: bool,
}

impl Prefs {
    /// Every section of Главная in the user's order, the ones not listed
    /// yet in their default places (on).
    pub fn home_order(&self) -> Vec<HomeSectionSwitch> {
        HomeSectionSwitch::complete(&self.home_sections)
    }

    /// Whether Главная shows `section` (when it has anything for it).
    pub fn home_section_on(&self, section: HomeSection) -> bool {
        self.home_sections.iter().find(|s| s.key == section).is_none_or(|s| s.on)
    }
}

impl HomeSectionSwitch {
    /// `list` with each section once and every one there: the missing ones
    /// in their default places, on.
    pub fn complete(list: &[Self]) -> Vec<Self> {
        let mut out: Vec<Self> = Vec::new();
        for s in list {
            if HomeSection::ALL.contains(&s.key) && !out.iter().any(|o| o.key == s.key) {
                out.push(*s);
            }
        }
        for (i, k) in HomeSection::ALL.iter().enumerate() {
            if out.iter().any(|o| o.key == *k) {
                continue;
            }
            // After the default sections that come before it.
            let at = HomeSection::ALL[..i]
                .iter()
                .filter_map(|prev| out.iter().position(|o| o.key == *prev))
                .max()
                .map_or(0, |p| p + 1);
            out.insert(at, Self { key: *k, on: true });
        }
        out
    }
}

/// One line of [`Prefs::download_sources`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceSwitch {
    pub key: SourceKey,
    pub on: bool,
}

impl Prefs {
    /// Every source in the user's order, the ones not listed yet in their
    /// default places (on, Soulseek off).
    pub fn source_order(&self) -> Vec<SourceSwitch> {
        let mut out: Vec<SourceSwitch> = Vec::new();
        for s in &self.download_sources {
            if !out.iter().any(|o| o.key == s.key) {
                out.push(*s);
            }
        }
        for (i, k) in SourceKey::ALL.iter().enumerate() {
            if out.iter().any(|o| o.key == *k) {
                continue;
            }
            // After the default sources that come before it.
            let at = SourceKey::ALL[..i]
                .iter()
                .filter_map(|prev| out.iter().position(|o| o.key == *prev))
                .max()
                .map_or(0, |p| p + 1);
            // Soulseek needs the user's own account, Squidify's owner
            // keeps downloads closed to guests, SoundCloud's originals
            // come through the user's own SoundCloud sign-in, and the
            // public Monochrome instance requires a session for downloads:
            // off until switched on.
            out.insert(at, SourceSwitch {
                key: *k,
                on: !matches!(*k, SourceKey::Soulseek | SourceKey::Squidify | SourceKey::Soundcloud | SourceKey::Monochrome),
            });
        }
        out
    }

    /// Whether `key` is switched on.
    pub fn source_on(&self, key: SourceKey) -> bool {
        self.source_order().iter().find(|s| s.key == key).is_none_or(|s| s.on)
    }

    /// Prefs written with the lyrics defaults of revision `stored` (0: from
    /// before [`Prefs::lyrics_rev`]) take the newer defaults once: those
    /// switches were never on the settings page under their new meaning,
    /// so what they hold is the old default, not a choice.
    pub fn upgrade_lyrics(&mut self, stored: u8) {
        if stored < 1 {
            // Recognition from scratch is experimental: off unless chosen.
            self.lyrics_recognize = false;
            self.lyrics_words_all = false;
            self.lyrics_words_playing = false;
            self.lyrics_lines_auto = true;
        }
        if stored < 2 && self.lyrics_ui == 0 {
            // «Окно» became the default: the old default moves, a chosen
            // window or page stays.
            self.lyrics_ui = 1;
        }
        if stored < 3 {
            // Word highlighting became the default experience: the
            // playing song's texts are shown by words the player made
            // (the switch was off by default, never a choice when off).
            self.lyrics_words_playing = true;
            // The lead moved to what karaoke apps use; one the user set
            // stays.
            if (self.lyrics_lead - OLD_LYRICS_LEAD).abs() < 1e-3 {
                self.lyrics_lead = LYRICS_LEAD;
            }
        }
        if stored < 4 {
            // «По слогам» became the default unit: «По буквам» (the old
            // default) moves to it, «По словам» chosen stays.
            self.lyrics_unit = if self.lyrics_by_words || self.lyrics_style == 3 { LYRICS_BY_WORDS } else { LYRICS_BY_SYLLABLES };
        }
        if stored < 5 {
            // The player's lyrics button is hidden by default now (the key
            // L opens the lyrics): it goes once; shown again since, it stays.
            self.player_buttons.lyrics = false;
        }
        if stored < 6 {
            // The lyrics button is back by default: it shows once; hidden
            // again since, it stays hidden.
            self.player_buttons.lyrics = true;
        }

        self.lyrics_rev = LYRICS_REV;
        self.upgrade_lyrics_style();
    }

    /// «По словам» was a fourth animation (`lyrics_style` 3) before it
    /// became the unit of every animation: it moves to the wave by words,
    /// once (3 is never written again).
    pub fn upgrade_lyrics_style(&mut self) {
        if self.lyrics_style == 3 {
            self.lyrics_style = 2;
            self.lyrics_by_words = true;
            self.lyrics_unit = LYRICS_BY_WORDS;
        }
    }
}

/// A mix of «Миксы для тебя» left out ([`Prefs::home_hidden_mixes`]).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HiddenMix {
    pub key: MixKey,
    pub title: String,
}

/// What the taste profiles are called by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ProfileNames {
    /// «Японские песни», the artists below.
    #[default]
    Kind,
    /// «Eve, Radwimps и другие».
    Artists,
}

impl Prefs {
    /// The share of new music of a radio of `kind`.
    pub fn new_share_of(&self, kind: RadioKind) -> RadioNewShare {
        self.radio_new_share_by.get(&kind).copied().unwrap_or(self.radio_new_share)
    }
}

/// What a radio grows from, for the share of new music it remembers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
pub enum RadioKind {
    #[default]
    Track,
    Artist,
    Mix,
    Autoplay,
}

/// «Новое в радио»: the share of new music in radios and mixes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RadioNewShare {
    /// «Без нового».
    None,
    /// «Немного», about a fifth.
    #[default]
    Some,
    /// «Побольше», about two fifths.
    More,
}

impl RadioNewShare {
    /// The share of a queue that is new music.
    pub const fn fraction(self) -> f32 {
        match self {
            Self::None => 0.0,
            Self::Some => 0.2,
            Self::More => 0.4,
        }
    }
}

/// «Подмешивать случайное»: how often a radio of a track or an artist (and
/// autoplay) plays new music not known to sound like what it grows from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RadioExplore {
    /// «Никогда»: only new music that sounds like it.
    Never,
    /// «Редко», about one in ten.
    #[default]
    Rare,
    /// «Иногда», about one in five (as every radio did before).
    Sometimes,
    /// «Часто», about three in ten.
    Often,
}

impl RadioExplore {
    pub const ALL: [Self; 4] = [Self::Never, Self::Rare, Self::Sometimes, Self::Often];

    /// The share of a radio at most that may be such new music (within
    /// its share of new music).
    pub const fn fraction(self) -> f32 {
        match self {
            Self::Never => 0.0,
            Self::Rare => 0.1,
            Self::Sometimes => 0.2,
            Self::Often => 0.3,
        }
    }
}

/// «Нейросетевой анализ звука»: what the
/// neural sound model hears.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SoundNeural {
    /// «Выключен»: bliss alone, nothing downloaded, nothing loaded.
    #[default]
    Off,
    /// «Только моя библиотека»: the library's tracks in the background.
    Library,
    /// «Библиотека и превью новых песен»: and the previews of new music
    /// before it joins the mixes.
    LibraryAndPreviews,
}

/// «На чём считать анализ звука»: where the neural sound model runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SoundDevice {
    /// «Автоматически»: the CPU while it is free; the GPU while the CPU
    /// is busy and the card has free memory; the CPU again once the card
    /// is busy (decided batch by batch).
    #[default]
    Auto,
    /// «Процессор»: one quiet CPU thread, never the GPU.
    Cpu,
    /// «Видеокарта»: the GPU (DirectML), the CPU where there is none.
    Gpu,
}

impl SoundDevice {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Cpu, Self::Gpu];
}

impl SoundNeural {
    pub const ALL: [Self; 3] = [Self::Off, Self::Library, Self::LibraryAndPreviews];

    /// The library's tracks get the model's vector.
    pub const fn library(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Previews of new music get it too.
    pub const fn previews(self) -> bool {
        matches!(self, Self::LibraryAndPreviews)
    }
}

impl Prefs {
    /// [`Self::sound_neural`], or what it is before the user picks it:
    /// the full mode when the model is on disk already (`model_ready`),
    /// off otherwise.
    pub fn sound_neural_or(&self, model_ready: bool) -> SoundNeural {
        self.sound_neural.unwrap_or(if model_ready { SoundNeural::LibraryAndPreviews } else { SoundNeural::Off })
    }
}

/// The neural sound model as the settings show it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SoundModelView {
    /// Its files are on disk.
    pub ready: bool,
    /// Its download, in percent, while one runs.
    pub downloading: Option<u8>,
    /// Its download or load failed lately.
    pub failed: bool,
    /// Library files with the model's vector, and files in all.
    pub done: u32,
    pub total: u32,
}

/// «Преимущественно новые песни»: how much of a radio of a track or an
/// artist (and autoplay) is music the user has not heard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RadioUnheard {
    /// «Как обычно».
    #[default]
    Usual,
    /// «Больше новых»: half of the library's picks at least.
    More,
    /// «Только новые»: all, while there are.
    Only,
}

impl RadioUnheard {
    pub const ALL: [Self; 3] = [Self::Usual, Self::More, Self::Only];

    /// The share of the library's picks at least that is unheard.
    pub const fn fraction(self) -> f32 {
        match self {
            Self::Usual => 0.0,
            Self::More => 0.5,
            Self::Only => 1.0,
        }
    }
}

/// Material shapes behind the open track.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BgShapes {
    #[default]
    Off,
    /// Lying on the floor and jumping on the beats.
    Bounce,
    /// Drifting and glowing with their band.
    Float,
    /// Drifting and turning into other shapes on the beats.
    Morph,
}

/// The single content slot beside the Now Playing cover.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NpSlot {
    #[default]
    None,
    Lyrics,
    Queue,
    Info,
}

impl NpSlot {
    pub fn toggle(&mut self, slot: Self) {
        *self = if *self == slot { Self::None } else { slot };
    }
}

/// What follows a song started from the search results
/// ([`Prefs::search_play`]). An album, a playlist or an artist found plays
/// as its own list either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchPlay {
    /// «Радио по треку»: the song alone in the queue; autoplay (a radio of
    /// it) fills «Далее».
    #[default]
    Radio,
    /// «Остальные результаты поиска»: the results shown, from the song on.
    Results,
}

/// The ring around the Now Playing cover.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RingStyle {
    /// Dots on a circle.
    Circle,
    /// Dots following the cover's outline at a fixed gap.
    #[default]
    Contour,
    /// Dots around the outline that grow into bars with the spectrum
    /// (caelestia's cover visualiser).
    Bars,
}

/// What the visualizer draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum VizConcept {
    /// The cover in its shape: it swells and changes shape on the beat,
    /// the spectrum stands around its outline.
    #[default]
    Cover,
    /// Mirrored bars of the spectrum with falling peaks.
    Spectrum,
    /// A morphing core with satellites, one per part of the spectrum.
    Shapes,
    /// Slow outlines spreading from a breathing shape, one per beat.
    Calm,
}

impl VizConcept {
    pub const ALL: [Self; 4] = [Self::Cover, Self::Spectrum, Self::Shapes, Self::Calm];
}

/// How much of an album's release date its page shows
/// ([`Prefs::album_date`]); what is not known falls back to what is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AlbumDate {
    /// «2026».
    #[default]
    Year,
    /// «Октябрь 2026».
    MonthYear,
    /// «23 октября 2026».
    Full,
}

/// The Now Playing cover's outline while playing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum CoverShape {
    /// No outline: the square cover as is.
    Original,
    /// A new random shape whenever a track starts.
    Random,
    #[default]
    Cookie12,
    Cookie9,
    Cookie7,
    Cookie6,
    Cookie4,
    Sunny,
    VerySunny,
    Flower,
    Clover4,
    Clover8,
    SoftBurst,
    SoftBoom,
    Puffy,
    PuffyDiamond,
    Circle,
    Pentagon,
    Gem,
    Heart,
}

impl CoverShape {
    pub const ALL: [Self; 20] = [
        Self::Original,
        Self::Random,
        Self::Cookie12,
        Self::Cookie9,
        Self::Cookie7,
        Self::Cookie6,
        Self::Cookie4,
        Self::Sunny,
        Self::VerySunny,
        Self::Flower,
        Self::Clover4,
        Self::Clover8,
        Self::SoftBurst,
        Self::SoftBoom,
        Self::Puffy,
        Self::PuffyDiamond,
        Self::Circle,
        Self::Pentagon,
        Self::Gem,
        Self::Heart,
    ];

    /// The shapes [`CoverShape::Random`] picks from.
    pub fn shapes() -> &'static [Self] {
        &Self::ALL[2..]
    }

    pub const fn label_in(self, loc: Locale) -> &'static str {
        let v = view_in(loc);
        match self {
            Self::Original => v.shape_original,
            Self::Random => v.shape_random,
            Self::Cookie12 => v.shape_cookie12,
            Self::Cookie9 => v.shape_cookie9,
            Self::Cookie7 => v.shape_cookie7,
            Self::Cookie6 => v.shape_cookie6,
            Self::Cookie4 => v.shape_cookie4,
            Self::Sunny => v.shape_sunny,
            Self::VerySunny => v.shape_very_sunny,
            Self::Flower => v.shape_flower,
            Self::Clover4 => v.shape_clover4,
            Self::Clover8 => v.shape_clover8,
            Self::SoftBurst => v.shape_soft_burst,
            Self::SoftBoom => v.shape_soft_boom,
            Self::Puffy => v.shape_puffy,
            Self::PuffyDiamond => v.shape_puffy_diamond,
            Self::Circle => v.shape_circle,
            Self::Pentagon => v.shape_pentagon,
            Self::Gem => v.shape_gem,
            Self::Heart => v.shape_heart,
        }
    }

    /// The shape's name in the active process locale.
    pub fn label(self) -> &'static str {
        self.label_in(locale())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Design {
    #[default]
    Md3e,
    Nothing,
    /// Liquid Glass: Apple's clear, colourless glass over a neutral page,
    /// with its own sidebar, top bar and player. The content stays opaque
    /// and edge to edge; the floating controls are glass that refracts it.
    Glass,
    /// «Морское стекло»: Material's layout and dynamic colour, its
    /// floating controls made of glass tinted by the palette.
    SeaGlass,
}

impl Design {
    /// The styles the settings offer, in their order.
    pub const OFFERED: [Self; 3] = [Self::Md3e, Self::SeaGlass, Self::Glass];

    /// Whether the floating controls are glass.
    pub const fn glass(self) -> bool {
        matches!(self, Self::Glass | Self::SeaGlass)
    }
}

/// The glass of [`Design::Glass`] and [`Design::SeaGlass`] (Apple's
/// variants): balanced, clear over rich media, or tinted for more contrast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum GlassVariant {
    #[default]
    Regular,
    Clear,
    Tinted,
}

impl GlassVariant {
    pub const ALL: [Self; 3] = [Self::Regular, Self::Clear, Self::Tinted];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ThemeMode {
    Light,
    #[default]
    Dark,
    System,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Ambient {
    Off,
    Glow,
    #[default]
    Reactive,
}

/// Loudness normalization mode: album gain when playing an album sequentially
/// (track gain elsewhere), always track gain, or prefer album gain whenever tagged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum NormalizationMode {
    #[default]
    Auto,
    Track,
    Album,
}

impl NormalizationMode {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Track, Self::Album];
}

/// Optional upper limit for the player volume slider (requires user confirmation above 100%).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum VolumeBoost {
    #[default]
    Off,
    Boost150,
    Boost200,
}

impl VolumeBoost {
    pub const ALL: [Self; 3] = [Self::Off, Self::Boost150, Self::Boost200];

    pub const fn max_volume(self) -> f32 {
        match self {
            Self::Off => 1.0,
            Self::Boost150 => 1.5,
            Self::Boost200 => 2.0,
        }
    }

    pub const fn percent(self) -> u16 {
        match self {
            Self::Off => 100,
            Self::Boost150 => 150,
            Self::Boost200 => 200,
        }
    }
}

