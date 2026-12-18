use super::*;

/// One preference changed on its own ([`Command::SetPref`]): the runtime
/// applies it to the preferences as they are when it comes, so a copy the
/// view held from before another change cannot undo that change.
#[derive(Clone, Debug, PartialEq)]
pub enum PrefPatch {
    /// Interface language (`Auto` follows the OS language).
    Language(LangPref),
    /// «Миксы для тебя»: «С новым» (true) or «Только моё».
    MixesWithNew(bool),
    /// «Миксы только из скачанного» («Только скачанное» on Главная).
    MixesDownloadedOnly(bool),
    /// The library lists only tracks with a file.
    LibraryOnlyDownloaded(bool),
    /// «Автовоспроизведение».
    Autoplay(bool),
    /// «Продолжать мир после альбома».
    AutoplayContinueWorld(bool),
    /// Where a radio takes its tracks («Скачанное · Библиотека · С новым»):
    /// both of the fields it sets.
    RadioSource { downloaded_only: bool, new_share: RadioNewShare },
    /// A world of the card at the top of Главная taken off its row.
    HideWorld(String),
    /// The card at the top of Главная shown or hidden.
    HomeCard(bool),
    /// The outline the Now Playing cover takes.
    CoverShape(CoverShape),
    /// «Менять форму на паузе».
    CoverPauseMorph(bool),
    /// «Дата альбома».
    AlbumDate(AlbumDate),
    /// What stands beside the Now Playing cover.
    NpSlot(NpSlot),
    /// The visualizer's picture.
    VizConcept(VizConcept),
    /// The visualizer on the whole screen or in the window.
    VizFullscreen(bool),
    /// Windows starts the app at sign-in (as the system says).
    Autostart(bool),
    /// Desktop `nikgob://` protocol handler registration state.
    ProtocolNikgob(bool),
    /// Desktop `spotify:` protocol handler registration state.
    ProtocolSpotify(bool),
    /// «Как к тебе обращаться» ([`user_name`] keeps it tidy); Главная asks
    /// no more.
    UserName(String),
    /// Главная's question of the name: `false` («Пропустить») asks no more.
    NamePrompt(bool),
    /// The first run is shown (`true`: «Показать первый запуск») or gone
    /// (and no more started).
    FirstRun(bool),
    /// The first run came on screen ([`Prefs::first_run_started`]).
    FirstRunStarted,
    /// The share of new music of one kind of radio (the source buttons
    /// above the queue).
    RadioNewShareBy(RadioKind, RadioNewShare),
    /// The share of new music everywhere: each kind of radio takes it.
    RadioNewShare(RadioNewShare),
    DislikeButton(bool),
    DislikeSkips(bool),
    DislikeSkipEverywhere(bool),
    DislikeInRecs(bool),
    BackgroundCountsLess(bool),
    ProfilesSplit(bool),
    ProfileNames(ProfileNames),
    MixesProfiles(bool),
    MixesEverything(bool),
    MixesMoods(bool),
    MixesOnRepeat(bool),
    BackgroundCards(u8),
    /// «Не предлагать этот микс».
    HideMix(HiddenMix),
    /// A mix left out comes back.
    ShowMix(MixKey),
    GraphUse(bool),
    GraphServices(bool),
    GraphOpenData(bool),
    GraphPersonal(bool),
    LibraryAsTaste(bool),
    RadioNoRepeat(u8),
    RadioExplore(RadioExplore),
    RadioUnheard(RadioUnheard),
    SoundNeural(SoundNeural),
    SoundDevice(SoundDevice),
    /// «Настройки текста…» was picked from the lyrics control's menu.
    LyricsSettingsSeen,
    /// A preset of an area by its number ([`presets::Area::apply`]: the
    /// user's own values are kept first when the area has them).
    Preset(presets::Area, usize),
    /// «Свои»: the values kept before a preset come back.
    PresetCustom(presets::Area),
    /// «Просто» (false) or «Подробно».
    SettingsDeep(bool),
    /// «Разделы главной»: the order and switches of every section.
    HomeSections(Vec<HomeSectionSwitch>),
    /// «Масштаб интерфейса» from the keys (Ctrl+=, Ctrl+-, Ctrl+0); kept
    /// on a step inside the range ([`ui_scale`]).
    UiScale(f32),
    /// The chip «✦ С дополнением» of a playlist on or off.
    Plus { playlist: PlaylistId, on: bool },
    /// Phone Opus-only storage mode (no lossless masters, convert pulled FLAC to Opus).
    PhoneOpusOnly(bool),
    /// Double-tap gestures on the mobile player's cover art (-10s / like / +10s).
    MobileCoverGestures(bool),
    /// Show Search as a tab in the mobile bottom bar (true) or as a top search bar (false).
    MobileSearchInBar(bool),
    /// Replaces persisted recent mobile search history (capped, deduplicated).
    SearchHistory(Vec<String>),
    /// Explicit offline mode (no network requests, downloaded tracks only).
    OfflineMode(bool),
    LowBandwidth(bool),
    NetBgRecs(bool),
    NetBgEnrichment(bool),
    NetBgUpgrades(bool),
    NetBgPreviews(bool),
    /// Center-align lyrics on mobile.
    LyricsAlignCenter(bool),
    /// Pull lyrics and timed captions from YouTube / Spotify streams.
    LyricsFromStreams(bool),
    /// Default sleep timer duration in minutes (5..=120).
    SleepDefaultMins(u16),
    /// Whether non-word-synced tracks fall back to calm focus mode.
    WaveSyllablesOnly(bool),
    /// Lyrics highlight style (0 = Karaoke, 1 = Focus, 2 = Wave).
    LyricsStyle(u8),
    /// Lyrics highlight unit (0 = Letters, 1 = Syllables, 2 = Words).
    LyricsUnit(u8),
    /// Lyrics timing lead/offset in seconds (-0.6..=0.6).
    LyricsLead(f32),
    /// Show background download / import completion toasts.
    DownloadToasts(bool),
    /// Smooth desktop mouse-wheel scrolling on/off.
    SmoothScroll(bool),
    /// Desktop wheel glide softness (0.0..=1.0).
    ScrollSmoothness(f32),
    /// Desktop wheel step multiplier (0.5..=2.0).
    ScrollSpeed(f32),
    /// Rapid consecutive wheel notch flick acceleration.
    ScrollFlick(bool),
    /// What the settings page changed on its copy of the prefs: every
    /// field `after` has unlike `before`, laid over the prefs as they are
    /// when it comes ([`Prefs::merge_edit`]), so a copy older than a change
    /// still on its way never takes that change back.
    Edit { before: Box<Prefs>, after: Box<Prefs> },
}

impl PrefPatch {
    /// The change made to `p`.
    pub fn apply(&self, p: &mut Prefs) {
        match self {
            Self::Language(lang) => p.language = *lang,
            Self::MixesWithNew(on) => p.mixes_with_new = *on,
            Self::MixesDownloadedOnly(on) => p.mixes_downloaded_only = *on,
            Self::LibraryOnlyDownloaded(on) => p.library_only_downloaded = *on,
            Self::Autoplay(on) => p.autoplay = *on,
            Self::AutoplayContinueWorld(on) => p.autoplay_continue_world = *on,
            Self::RadioSource { downloaded_only, new_share } => {
                p.mixes_downloaded_only = *downloaded_only;
                p.radio_new_share = *new_share;
            }
            Self::HideWorld(key) => {
                if !p.home_hidden_worlds.contains(key) {
                    p.home_hidden_worlds.push(key.clone());
                }
            }
            Self::HomeCard(on) => p.home_card = *on,
            Self::CoverShape(s) => p.cover_shape = *s,
            Self::CoverPauseMorph(on) => p.cover_pause_morph = *on,
            Self::AlbumDate(d) => p.album_date = *d,
            Self::NpSlot(s) => p.np_slot = *s,
            Self::VizConcept(c) => p.viz_concept = *c,
            Self::VizFullscreen(on) => p.viz_fullscreen = *on,
            Self::Autostart(on) => p.autostart = *on,
            Self::ProtocolNikgob(on) => p.protocol_nikgob = *on,
            Self::ProtocolSpotify(on) => p.protocol_spotify = *on,
            Self::UserName(name) => {
                p.user_name = user_name(name);
                p.name_prompt = false;
            }
            Self::NamePrompt(on) => p.name_prompt = *on,
            Self::FirstRun(on) => {
                p.first_run = *on;
                p.first_run_started &= *on;
            }
            Self::FirstRunStarted => p.first_run_started = true,
            Self::RadioNewShareBy(kind, share) => {
                p.radio_new_share_by.insert(*kind, *share);
            }
            Self::RadioNewShare(share) => {
                p.radio_new_share = *share;
                p.radio_new_share_by.clear();
            }

            Self::DislikeButton(on) => p.dislike_button = *on,
            Self::DislikeSkips(on) => p.dislike_skips = *on,
            Self::DislikeSkipEverywhere(on) => p.dislike_skip_everywhere = *on,
            Self::DislikeInRecs(on) => p.dislike_in_recs = *on,
            Self::BackgroundCountsLess(on) => p.background_counts_less = *on,
            Self::ProfilesSplit(on) => p.profiles_split = *on,
            Self::ProfileNames(n) => p.profile_names = *n,
            Self::MixesProfiles(on) => p.mixes_profiles = *on,
            Self::MixesEverything(on) => p.mixes_everything = *on,
            Self::MixesMoods(on) => p.mixes_moods = *on,
            Self::MixesOnRepeat(on) => p.mixes_on_repeat = *on,
            Self::BackgroundCards(n) => p.background_cards = (*n).min(3),
            Self::HideMix(m) => {
                if !p.home_hidden_mixes.iter().any(|h| h.key == m.key) {
                    p.home_hidden_mixes.push(m.clone());
                }
            }
            Self::ShowMix(key) => p.home_hidden_mixes.retain(|h| h.key != *key),
            Self::GraphUse(on) => p.graph_use = *on,
            Self::GraphServices(on) => p.graph_services = *on,
            Self::GraphOpenData(on) => p.graph_open_data = *on,
            Self::GraphPersonal(on) => p.graph_personal = *on,
            Self::LibraryAsTaste(on) => p.library_as_taste = *on,
            Self::LyricsSettingsSeen => p.lyrics_settings_seen = true,
            Self::RadioNoRepeat(h) => p.radio_no_repeat_hours = *h,
            Self::RadioExplore(e) => p.radio_explore = *e,
            Self::RadioUnheard(u) => p.radio_unheard = *u,
            Self::SoundNeural(m) => p.sound_neural = Some(*m),
            Self::SoundDevice(d) => p.sound_device = *d,
            Self::Preset(area, n) => area.apply(p, *n),
            Self::PresetCustom(area) => {
                if let Some(back) = area.custom(p) {
                    *p = back;
                }
            }
            Self::SettingsDeep(on) => p.settings_deep = *on,
            Self::HomeSections(list) => {
                // Each section once, every one there, in the order given.
                p.home_sections = HomeSectionSwitch::complete(list);
            }
            Self::UiScale(scale) => p.ui_scale = ui_scale(*scale),
            Self::Plus { playlist, on } => {
                p.plus_playlists.retain(|x| x != playlist);
                if *on {
                    p.plus_playlists.push(*playlist);
                }
            }
            Self::PhoneOpusOnly(on) => p.phone_opus_only = *on,
            Self::MobileCoverGestures(on) => p.mobile_cover_gestures = *on,
            Self::MobileSearchInBar(on) => p.mobile_search_in_bar = *on,
            Self::SearchHistory(list) => p.search_history = list.iter().take(20).cloned().collect(),
            Self::OfflineMode(on) => p.offline_mode = *on,
            Self::LowBandwidth(on) => p.low_bandwidth = *on,
            Self::NetBgRecs(on) => p.net_bg_recs = *on,
            Self::NetBgEnrichment(on) => p.net_bg_enrichment = *on,
            Self::NetBgUpgrades(on) => p.net_bg_upgrades = *on,
            Self::NetBgPreviews(on) => p.net_bg_previews = *on,
            Self::LyricsAlignCenter(on) => p.lyrics_align_center = *on,
            Self::LyricsFromStreams(on) => p.lyrics_from_streams = *on,
            Self::SleepDefaultMins(mins) => p.sleep_default_mins = (*mins).clamp(5, 120),
            Self::WaveSyllablesOnly(on) => p.wave_syllables_only = *on,
            Self::LyricsStyle(style) => p.lyrics_style = (*style).min(2),
            Self::LyricsUnit(unit) => p.lyrics_unit = (*unit).min(2),
            Self::LyricsLead(lead) => {
                if lead.is_finite() {
                    p.lyrics_lead = lead.clamp(-0.6, 0.6);
                }
            }
            Self::DownloadToasts(on) => p.download_toasts = *on,
            Self::SmoothScroll(on) => p.smooth_scroll = *on,
            Self::ScrollSmoothness(v) => {
                if v.is_finite() {
                    p.scroll_smoothness = v.clamp(*SCROLL_SMOOTHNESS_RANGE.start(), *SCROLL_SMOOTHNESS_RANGE.end());
                }
            }
            Self::ScrollSpeed(v) => {
                if v.is_finite() {
                    p.scroll_speed = v.clamp(*SCROLL_SPEED_RANGE.start(), *SCROLL_SPEED_RANGE.end());
                }
            }
            Self::ScrollFlick(on) => p.scroll_flick = *on,
            Self::Edit { before, after } => p.merge_edit(before, after),
        }
    }
}

/// The longest name the greeting takes.
pub const USER_NAME_MAX: usize = 32;

/// A name as the greeting keeps it: trimmed, its spaces single, at most
/// [`USER_NAME_MAX`] characters.
pub fn user_name(text: &str) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    one.chars().take(USER_NAME_MAX).collect::<String>().trim_end().to_owned()
}
