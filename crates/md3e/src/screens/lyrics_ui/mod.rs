//! The control under the lyrics and what opens behind it. The control
//! always opens its small menu ([`menu`]): the sources are picked there in
//! every look. Where the text is managed (seen by words or lines, timed)
//! comes in three looks to choose from
//! (`NIKGOB_LYRICS_UI=menu|dialog|page`, the window by default): `menu` does
//! it all from the menu itself, [`dialog`] grows a modal window out of the
//! control, [`page`] opens the «Текст песни» page; their menu only picks
//! the source and opens them. Settings → «Текст песен» →
//! «Вид» picks the look (`Prefs::lyrics_ui`); `NIKGOB_LYRICS_UI` overrides
//! it for screenshot runs. Each look lives in its own
//! module; this one has what they share: the words, the control itself and
//! the progress of timing being made.
//!
//! The control is one tonal button: where the text comes from and how it
//! is timed («Genius · по словам»). While timing is made it shows its
//! progress and stage; a failure says why until it is opened.
//!
//! «Изменить текст…» in the playing track's menu opens the lyrics editor
//! ([`editor`], the lines in [`edit`]): the user's own text, kept as theirs
//! and shown first; «Вернуть найденный» in the control's menu goes back to
//! the found ones.

use std::sync::OnceLock;

use egui::{Align, Context, Id, Layout, Pos2, Rect, Response, Sense, Stroke, Ui, pos2, vec2};
use nikgob_motion::Spring;
use nikgob_view::{AlignStage, Command, LyricsAvail, LyricsCraft, LyricsSource, LyricsSync, LyricsView, ViewState};

use crate::components::{LoadingIndicator, anim, paint, paint::Radii};
use crate::tokens::{shape, state};
use crate::{Icon, Theme, TypeRole};

mod dialog;
mod edit;
mod editor;
mod menu;
pub(crate) mod page;

pub use editor::open_any as open_editor;
pub(crate) use editor::takes_keys;

/// The windows the looks open over everything: the «Окно» look's and the
/// editor's.
pub(crate) fn overlays(ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
    dialog::show(ctx, state, out);
    editor::show(ctx, state, out);
}

/// Closes the «Текст песни» dialog (it shrinks back): Settings opening
/// must not show it over its page. The editor stays (it may hold edits).
pub(crate) fn close_dialog(ctx: &Context) {
    dialog::close(ctx);
}

/// «Изменить текст…» is offered: the shown track has a text, and no
/// timing is being made for it.
pub(crate) fn can_edit(state: &ViewState) -> bool {
    editor::editable(state) && busy(state).is_none()
}

/// The user's own text is there: «Вернуть найденный» goes back to the
/// found ones.
pub(crate) fn has_own(l: &LyricsView) -> bool {
    l.sources.iter().any(|o| o.source == LyricsSource::Own)
}

/// Which look the control opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Menu,
    Dialog,
    Page,
}

impl Variant {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "menu" => Some(Self::Menu),
            "dialog" => Some(Self::Dialog),
            "page" => Some(Self::Page),
            _ => None,
        }
    }

    /// The look `Prefs::lyrics_ui` names (the menu for anything else).
    pub fn of(pref: u8) -> Self {
        match pref {
            1 => Self::Dialog,
            2 => Self::Page,
            _ => Self::Menu,
        }
    }
}

/// The look in use: `NIKGOB_LYRICS_UI` (read once) when it names one, else
/// the setting, which switches at once.
pub fn variant(prefs: &nikgob_view::Prefs) -> Variant {
    static ENV: OnceLock<Option<Variant>> = OnceLock::new();
    variant_or(*ENV.get_or_init(|| std::env::var("NIKGOB_LYRICS_UI").ok().as_deref().and_then(Variant::parse)), prefs)
}

fn variant_or(over: Option<Variant>, prefs: &nikgob_view::Prefs) -> Variant {
    over.unwrap_or_else(|| Variant::of(prefs.lyrics_ui))
}

/// The look the control was last drawn with (for [`open`]).
const SHOWN: &str = "lyrics-ui-variant";

/// What a look asks of the window (taken by `Md3eUi::frame`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    /// Settings at the «Текст песен» rows.
    Settings,
    /// Settings at the «Поиск текстов» group (e.g. clicking a paused source).
    SourcesSettings,
    /// The «Текст песни» page.
    Page,
}

const REQUEST: &str = "lyrics-ui-request";
/// The control drawn last: its id and rect (the dialog grows out of it).
const LAST: &str = "lyrics-ui-control";

pub(crate) fn request(ctx: &Context, r: Request) {
    ctx.data_mut(|d| d.insert_temp(Id::new(REQUEST), r));
}

pub(crate) fn take_request(ctx: &Context) -> Option<Request> {
    ctx.data_mut(|d| {
        let r = d.get_temp::<Request>(Id::new(REQUEST));
        d.remove::<Request>(Id::new(REQUEST));
        r
    })
}

/// The settings row «Настройки текста…» leads to.
pub(crate) const SETTINGS: super::pages::SettingId = super::pages::SettingId::LyricsUi;
/// The settings group for lyrics sources («Поиск текстов»), opened when
/// clicking a paused source across the menu, dialog or lyrics page.
pub(crate) const SOURCES_SETTINGS: super::pages::SettingId = super::pages::SettingId::LyricsGenius;

/// What clicking a lyrics source row or chip does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceAction {
    Pick,
    OpenSettings,
}

/// Interactive action for a source in `state`, or `None` when it is not clickable.
pub(crate) fn source_action(state: LyricsAvail) -> Option<SourceAction> {
    match state {
        LyricsAvail::Ready(_) => Some(SourceAction::Pick),
        LyricsAvail::Paused => Some(SourceAction::OpenSettings),
        LyricsAvail::Loading | LyricsAvail::Missing | LyricsAvail::Failed => None,
    }
}

/// Hover hint for a source in `state`, when it needs extra explanation.
pub(crate) fn source_tooltip(state: LyricsAvail) -> Option<&'static str> {
    (state == LyricsAvail::Paused).then(|| nikgob_core::i18n::lyrics().state_paused_hint)
}

/// Opens the lyrics sources settings group from any lyrics surface (closing
/// the modal lyrics dialog if it was open).
pub(crate) fn open_sources_settings(ctx: &Context) {
    dialog::close(ctx);
    request(ctx, Request::SourcesSettings);
}

/// Opens where the text is managed: the menu, the window or the page
/// (screenshot runs).
pub fn open(ctx: &Context) {
    let last = ctx.data(|d| d.get_temp::<(Id, Rect)>(Id::new(LAST)));
    match ctx.data(|d| d.get_temp::<Variant>(Id::new(SHOWN))).unwrap_or(Variant::Menu) {
        Variant::Menu => open_menu(ctx),
        Variant::Dialog => dialog::open(ctx, last.map_or(Rect::NOTHING, |(_, r)| r)),
        Variant::Page => request(ctx, Request::Page),
    }
}

/// Shuts what [`open`] opened: the control's menu and the dialog (the
/// screenshot runs, between entries; the page is left by navigating).
pub fn close(ctx: &Context) {
    if let Some((id, _)) = ctx.data(|d| d.get_temp::<(Id, Rect)>(Id::new(LAST))) {
        ctx.data_mut(|d| d.insert_temp(id.with("md3e-menu-open"), false));
    }
    dialog::close(ctx);
}

/// Opens the control's own menu, in any look (screenshot runs).
pub fn open_menu(ctx: &Context) {
    if let Some((id, _)) = ctx.data(|d| d.get_temp::<(Id, Rect)>(Id::new(LAST))) {
        ctx.data_mut(|d| d.insert_temp(id.with("md3e-menu-open"), true));
    }
}

/// The control with its menu: centred in the width it is given, or with
/// its left edge at `left` (in line with the text). True when «Настройки
/// текста…» was picked.
pub fn control(ui: &mut Ui, state: &ViewState, left: Option<f32>, out: &mut Vec<Command>) -> bool {
    let v = variant(&state.prefs);
    ui.ctx().data_mut(|d| d.insert_temp(Id::new(SHOWN), v));
    menu::control(ui, state, v, left, out)
}

/// How a source's text is timed, for someone who never heard of timing
/// kinds: by its own times («синхронизирован по строкам») or by the
/// player's («плеер синхронизировал по словам»). Worded apart from how the
/// lyrics light up (by letters, by words), so the two are not confused.
pub(crate) fn timed(sync: LyricsSync, by_player: bool) -> String {
    let loc = nikgob_core::i18n::locale();
    if sync == LyricsSync::Plain {
        return sync.label_in(loc).to_owned();
    }
    nikgob_core::i18n::lyrics::fmt_timed_in(loc, sync.label_in(loc), by_player)
}

/// A source's name where texts are listed.
pub(crate) fn name(source: LyricsSource) -> &'static str {
    let t = nikgob_core::i18n::lyrics();
    match source {
        LyricsSource::File => t.name_file,
        LyricsSource::Recognized => t.name_recognized,
        s => s.label(),
    }
}


/// [`name`] for the shown track.
pub(crate) fn source_name(l: &LyricsView, source: LyricsSource) -> &'static str {
    if source == LyricsSource::File && l.stream { nikgob_core::i18n::lyrics().kept } else { name(source) }
}

/// Short label for one YouTube caption language option (`"English"` or `"English (авто)"`).
pub(crate) fn caption_lang_label(info: &nikgob_view::CaptionTrackInfo) -> String {
    let base = if info.name.trim().is_empty() {
        info.lang.as_str()
    } else {
        info.name.trim()
    };
    if info.auto_generated {
        format!("{base} ({})", nikgob_core::i18n::lyrics().caption_auto)
    } else {
        base.to_owned()
    }
}

/// «Текст с Genius»: where the shown text came from, in plain words. How
/// it lights up is said only when it does not (a still text makes one
/// wonder); a text the player heard itself says so, so it is taken as a
/// guess.
pub(crate) fn chip_label(l: &LyricsView) -> String {
    let loc = nikgob_core::i18n::locale();
    let t = nikgob_core::i18n::lyrics_in(loc);
    let from = match l.source {
        Some(LyricsSource::Own) => LyricsSource::Own.label_in(loc).to_owned(),
        Some(LyricsSource::Recognized) => t.from_recognized.to_owned(),
        Some(LyricsSource::File) if l.stream => t.kept.to_owned(),
        Some(LyricsSource::File) => t.from_file.to_owned(),
        Some(LyricsSource::YoutubeCaptions) => {
            let label = LyricsSource::YoutubeCaptions.label_in(loc);
            match l.caption_lang.as_deref().filter(|_| l.caption_langs.len() > 1) {
                Some(lang) => format!("{label} · {}", lang.to_uppercase()),
                None => label.to_owned(),
            }
        }
        Some(src) => nikgob_core::i18n::lyrics::fmt_from_source_in(loc, src.label_in(loc)),
        None if l.loading || l.sources.iter().any(|o| o.state == LyricsAvail::Loading) => return t.searching.to_owned(),
        None => return t.no_text.to_owned(),
    };
    if l.lines.is_empty() { format!("{from} · {}", t.without_highlight) } else { from }
}

/// How `source`'s text lights up as shown: the player's own timing when
/// it made one, else the source's.
fn kind(l: &LyricsView, source: LyricsSource) -> Option<LyricsSync> {
    let o = l.sources.iter().find(|o| o.source == source)?;
    let LyricsAvail::Ready(sync) = o.state else { return None };
    if o.fits == Some(false) {
        return None;
    }
    let made = l.texts.iter().find(|t| t.source == Some(source)).and_then(|t| t.made.as_deref()).filter(|_| o.made);
    Some(made.and_then(LyricsSync::of).unwrap_or(sync))
}

/// What a source's row says, where the sources are listed: whether it has
/// a text at all; how it is timed only where that differs between the
/// texts there are, and then also when the player timed it to the voice
/// itself.
pub(crate) fn source_state(l: &LyricsView, source: LyricsSource) -> String {
    let Some(o) = l.sources.iter().find(|o| o.source == source) else { return String::new() };
    let t = nikgob_core::i18n::lyrics();
    match o.state {
        LyricsAvail::Loading => return t.state_loading.to_owned(),
        LyricsAvail::Missing => return t.state_missing.to_owned(),
        LyricsAvail::Failed => return t.state_failed.to_owned(),
        LyricsAvail::Paused => return t.state_paused.to_owned(),
        LyricsAvail::Ready(_) if o.fits == Some(false) => return t.state_mismatch.to_owned(),
        LyricsAvail::Ready(_) => {}
    }
    let kinds: Vec<LyricsSync> = l.sources.iter().filter_map(|o| kind(l, o.source)).collect();
    let differ = kinds.windows(2).any(|w| w[0] != w[1]);
    let Some(k) = kind(l, source).filter(|_| differ) else { return String::new() };
    timed(k, o.made && source != LyricsSource::Recognized)
}

/// `text` with a capital first letter (list rows).
pub(crate) fn capital(text: &str) -> String {
    let mut c = text.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// One timing that can be made for the shown text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Action {
    pub target: LyricsSync,
    /// Its row in the control's menu.
    pub label: &'static str,
    /// Its button under «Подсветка» (the window and the page), where the
    /// heading says what it is about.
    pub button: &'static str,
    /// Word timing can also be made deep, for this song only: that row in the control's menu,
    /// right after this one. Under «Подсветка» it is the split button's
    /// menu (the deep label).
    pub deep: Option<&'static str>,
}

/// The timing that can be made for the shown text, coarsest first: lines
/// for a plain text, words for a text without them, and the words again
/// for a text that has them (a bad result is made anew). The action makes
/// it the normal way whatever the deep setting says; word timing has its
/// deep variant.
pub(crate) fn actions(state: &ViewState) -> Vec<Action> {
    let l = &state.lyrics;
    if l.craft != LyricsCraft::Ready || l.source.is_none_or(|s| s == LyricsSource::Recognized) {
        return Vec::new();
    }
    let t = nikgob_core::i18n::lyrics();
    let lines = Action { target: LyricsSync::Line, label: t.action_line, button: t.action_line, deep: None };
    let words = Action { target: LyricsSync::Word, label: t.action_word, button: t.action_word, deep: Some(t.action_word_deep) };
    let again = Action { target: LyricsSync::Word, label: t.action_again, button: t.action_again_button, deep: Some(t.action_deep) };
    // The finest timing the text has, however it is seen now.
    match l.shows.first().copied().or_else(|| LyricsSync::of(&l.lines)).unwrap_or(LyricsSync::Plain) {
        LyricsSync::Plain => vec![lines, words],
        LyricsSync::Line => vec![words],
        _ => vec![again],
    }
}

const MAKE_GAP: f32 = 8.0;

/// The width [`make_row`] wants in one row.
pub(crate) fn make_width(ui: &Ui, actions: &[Action]) -> f32 {
    let w = |a: &Action| match a.deep {
        Some(_) => crate::components::SplitButton::new("w", a.button).size(crate::components::Size::S).natural_width(ui),
        None => crate::components::Button::new(a.button).size(crate::components::Size::S).natural_width(ui),
    };
    actions.iter().map(w).sum::<f32>() + MAKE_GAP * actions.len().saturating_sub(1) as f32
}

/// The timing to make under «Подсветка» (the window and the page), from
/// the left, the finest first: word timing as a split button whose menu
/// holds its deep variant, lines as a plain button beside it, or under it
/// (`stacked`, 12 apart) where [`make_width`] is more than the row has.
/// The first is filled as the primary action.
pub(crate) fn make_row(ui: &mut Ui, state: &ViewState, salt: &str, stacked: bool, out: &mut Vec<Command>) {
    use crate::components::{Button, MenuItem, Size, SplitButton, Style};
    let all = actions(state);
    let row = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing = vec2(MAKE_GAP, 12.0);
        for (i, a) in all.iter().rev().enumerate() {
            let style = if i == 0 { Style::Filled } else { Style::Tonal };
            let (normal, deep) = match a.deep {
                Some(_) => {
                    let o = SplitButton::new((salt, "make", a.button), a.button).size(Size::S).style(style).item(MenuItem::new(nikgob_core::i18n::lyrics().deep)).show(ui);
                    (o.main.clicked(), o.picked == Some(0))
                }
                None => (ui.add(Button::new(a.button).style(style).size(Size::S).id_salt((salt, "make", a.button))).clicked(), false),
            };
            if normal || deep {
                if failed(state).is_some() {
                    out.push(Command::ClearCraft);
                }
                make(state, a.target, deep, out);
            }
        }
    };
    if stacked {
        ui.vertical(row);
    } else {
        // Exactly one button tall, in the parent's direction: `horizontal`
        // starts from a shorter row and pushes the buttons off the centre
        // line of a row they share (the choice's in the window).
        let dir = if ui.layout().prefer_right_to_left() { Layout::right_to_left(Align::Center) } else { Layout::left_to_right(Align::Center) };
        ui.allocate_ui_with_layout(vec2(ui.available_width(), Size::S.height()), dir, row);
    }
}

/// Why timing cannot be made for the shown text (a clip whose song is
/// unclear), where the action would be.
pub(crate) fn no_craft(state: &ViewState) -> Option<&str> {
    match &state.lyrics.craft {
        LyricsCraft::No(why) => Some(why),
        _ => None,
    }
}

/// How the shown text can be seen, with what the choice says: offered
/// only where there is a choice (a text with timing).
pub(crate) fn shows(state: &ViewState) -> Vec<(LyricsSync, &'static str)> {
    let l = &state.lyrics;
    if l.track.is_none() || l.shows.len() < 2 {
        return Vec::new();
    }
    l.shows.iter().map(|s| (*s, show_label(*s))).collect()
}

fn show_label(sync: LyricsSync) -> &'static str {
    let t = nikgob_core::i18n::lyrics();
    match sync {
        LyricsSync::Word | LyricsSync::Syllable => t.show_word,
        LyricsSync::Line => t.show_line,
        LyricsSync::Plain => t.show_plain,
    }
}

/// Every way of seeing a text, finest first, with whether the shown one
/// has it (the window and the page show them all).
pub(crate) fn all_shows(state: &ViewState) -> [(LyricsSync, &'static str, bool); 3] {
    [LyricsSync::Word, LyricsSync::Line, LyricsSync::Plain].map(|s| (s, show_label(s), state.lyrics.shows.contains(&s)))
}

/// How the shown text is seen now.
pub(crate) fn seen(l: &LyricsView) -> LyricsSync {
    match LyricsSync::of(&l.lines) {
        Some(LyricsSync::Syllable | LyricsSync::Word) => LyricsSync::Word,
        Some(LyricsSync::Line) => LyricsSync::Line,
        _ => LyricsSync::Plain,
    }
}

/// Sees the shown text as `sync` from now on.
pub(crate) fn show_as(state: &ViewState, sync: LyricsSync, out: &mut Vec<Command>) {
    if let Some(track) = state.lyrics.track.filter(|_| seen(&state.lyrics) != sync) {
        out.push(Command::ShowLyricsAs(track, sync));
    }
}

/// What keeping the shown text says: a song without a file is saved with
/// it when the settings say so («Что сохранять») and its song is clear
/// (a clip keeps only its text).
pub(crate) fn save_label(state: &ViewState) -> &'static str {
    let l = &state.lyrics;
    let t = nikgob_core::i18n::lyrics();
    if l.stream && l.craft == LyricsCraft::Ready && state.prefs.lyrics_stream_keep == 1 { t.save_song_text } else { t.save_text }
}

/// Keeps the shown text on the computer.
pub(crate) fn save(state: &ViewState, out: &mut Vec<Command>) {
    if let (Some(track), Some(source), true) = (state.lyrics.track, state.lyrics.source, state.lyrics.savable) {
        out.push(Command::SaveLyrics { track, source });
    }
}

/// Asks for `target` timing of the shown text, `deep` or the normal way
/// (for this timing only, whatever the setting says).
pub(crate) fn make(state: &ViewState, target: LyricsSync, deep: bool, out: &mut Vec<Command>) {
    if let (Some(track), Some(source)) = (state.lyrics.track, state.lyrics.source) {
        out.push(Command::CraftLyrics { track, source, target, deep });
    }
}

/// Timing being made for the shown track: its stage and how far along.
pub(crate) struct Busy {
    pub label: String,
    pub fraction: f32,
    pub stage: AlignStage,
}

pub(crate) fn busy(state: &ViewState) -> Option<Busy> {
    let track = state.lyrics.track?;
    state.align.craft.as_ref().filter(|c| c.track == track && c.failed.is_none() && c.lines.is_none())?;
    let job = state.align.job.as_ref().filter(|j| j.asked);
    let (stage, f, bytes) = job.map_or((AlignStage::Decode, 0.0, None), |j| (j.stage, j.progress, j.bytes));
    Some(Busy { label: stage_label(stage, bytes), fraction: overall(stage, f), stage })
}

/// Why the timing asked for could not be made.
pub(crate) fn failed(state: &ViewState) -> Option<&str> {
    let track = state.lyrics.track?;
    state.align.craft.as_ref().filter(|c| c.track == track).and_then(|c| c.failed.as_deref())
}

/// The overall share done of a job, from its stage.
fn overall(stage: AlignStage, f: f32) -> f32 {
    let f = f.clamp(0.0, 1.0);
    match stage {
        AlignStage::Download | AlignStage::Recognise => f,
        AlignStage::Decode => 0.03,
        AlignStage::Separate => 0.05 + 0.55 * f,
        AlignStage::Listen => 0.6 + 0.35 * f,
        AlignStage::Align => 0.97,
    }
}

fn stage_label(stage: AlignStage, bytes: Option<(u64, u64)>) -> String {
    let loc = nikgob_core::i18n::locale();
    let t = nikgob_core::i18n::lyrics_in(loc);
    match (stage, bytes) {
        (AlignStage::Download, Some((done, total))) => {
            nikgob_core::i18n::lyrics::fmt_stage_download_in(loc, Some(nikgob_core::i18n::lyrics::fmt_amount_in(loc, done, total)))
        }
        (AlignStage::Download, None) => nikgob_core::i18n::lyrics::fmt_stage_download_in(loc, None),
        (AlignStage::Decode, _) => t.stage_decode.to_owned(),
        (AlignStage::Separate, _) => t.stage_separate.to_owned(),
        (AlignStage::Listen, _) => t.stage_listen.to_owned(),
        (AlignStage::Align, _) => t.stage_align.to_owned(),
        (AlignStage::Recognise, _) => t.stage_recognise.to_owned(),
    }
}

const HEIGHT: f32 = 32.0;
const ICON: f32 = 18.0;
const SLOT: f32 = ICON + 8.0;
const KARAOKE_GAP: f32 = 10.0;
const STACK_GAP: f32 = 8.0;

/// What sits before the label.
#[derive(Clone, Copy, PartialEq)]
enum Lead {
    None,
    Progress(f32),
    Error,
}

fn chip_target_width(ui: &Ui, control_id: Id, state: &ViewState) -> f32 {
    let ctx = ui.ctx();
    let s = Theme::get(ctx).scheme;
    let (label, lead) = match (busy(state), failed(state)) {
        (Some(b), _) => (b.label, Lead::Progress(b.fraction)),
        (None, Some(e)) => (e.to_owned(), Lead::Error),
        _ => (chip_label(&state.lyrics), Lead::None),
    };
    let content = if lead == Lead::Error {
        s.error
    } else {
        s.on_secondary_container
    };
    let galley = crate::typography::layout(
        ui.painter(),
        TypeRole::LabelLarge.style().job(label, content),
    );
    let slot = anim::peek_f32(ctx, control_id.with("slot"))
        .unwrap_or(if lead == Lead::None { 0.0 } else { SLOT })
        .max(0.0);
    let slot_k = (slot / SLOT).clamp(0.0, 1.0);
    let left = 12.0 - 4.0 * slot_k;
    left + slot + galley.size().x + 4.0 + ICON + 10.0
}

/// Height reserved for the lyrics control row (`32 dp` normally, `40 dp` with
/// an inline wide karaoke pill, or two stacked rows when an active karaoke pill
/// needs its own line on a narrow view).
pub(crate) fn control_height(ui: &Ui, avail_w: f32, state: &ViewState) -> f32 {
    if !state.karaoke.available {
        return HEIGHT;
    }
    let child_id = ui.id().with("lyrics-control-edge");
    let prev_kw = super::karaoke_ui::lyrics_control_peek_width(ui.ctx(), child_id);
    let karaoke_h = super::karaoke_ui::lyrics_pill_height(avail_w, state, prev_kw);
    let lyrics_w = chip_target_width(ui, child_id.with("lyrics-control"), state);
    if super::karaoke_ui::lyrics_control_stacked(avail_w, lyrics_w, KARAOKE_GAP, state, prev_kw) {
        HEIGHT + STACK_GAP + karaoke_h
    } else {
        HEIGHT.max(karaoke_h)
    }
}

/// The control: a tonal extra-small button in a row as wide as `ui`, on its
/// centre line or from `at` (following it on a spring, kept inside the
/// row). `open` (0..1) turns its chevron over while what it opens is open.
/// A click on a failure clears it (it was seen).
pub(crate) fn chip(ui: &mut Ui, state: &ViewState, open: f32, at: Option<f32>, out: &mut Vec<Command>) -> Response {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let (s, motion) = (theme.scheme, theme.motion);
    let id = ui.id().with("lyrics-control");
    let (label, lead) = match (busy(state), failed(state)) {
        (Some(b), _) => (b.label, Lead::Progress(b.fraction)),
        (None, Some(e)) => (e.to_owned(), Lead::Error),
        _ => (chip_label(&state.lyrics), Lead::None),
    };
    let content = if lead == Lead::Error { s.error } else { s.on_secondary_container };
    let galley = crate::typography::layout(ui.painter(), TypeRole::LabelLarge.style().job(label.clone(), content));

    // The leading slot opens and closes, the width follows the label.
    let slot = anim::f32(&ctx, id.with("slot"), if lead == Lead::None { 0.0 } else { SLOT }, motion.fast_spatial).max(0.0);
    let slot_k = (slot / SLOT).clamp(0.0, 1.0);
    let left = 12.0 - 4.0 * slot_k;
    let target_w = left + slot + galley.size().x + 4.0 + ICON + 10.0;
    let w = anim::f32(&ctx, id.with("w"), target_w, motion.fast_spatial).max(HEIGHT);
    let avail_w = ui.available_width().max(HEIGHT);
    let prev_kw = super::karaoke_ui::lyrics_control_peek_width(&ctx, ui.id());
    let karaoke_h = super::karaoke_ui::lyrics_pill_height(avail_w, state, prev_kw);
    let stacked =
        super::karaoke_ui::lyrics_control_stacked(avail_w, target_w, KARAOKE_GAP, state, prev_kw);
    let max_kw = if stacked {
        avail_w
    } else {
        (avail_w - w - KARAOKE_GAP).max(0.0)
    };
    let karaoke_w = super::karaoke_ui::lyrics_control_width(ui, state, avail_w, max_kw);
    let inline_karaoke = !stacked && karaoke_w > 0.0;
    let chip_w = w.min(avail_w);
    let total_w = if inline_karaoke {
        (chip_w + KARAOKE_GAP + karaoke_w).min(avail_w)
    } else {
        chip_w
    };
    let stacked_now = stacked && karaoke_w > 0.0;
    let top_h = if inline_karaoke {
        HEIGHT.max(karaoke_h)
    } else {
        HEIGHT
    };
    let row_h = if stacked_now {
        HEIGHT + STACK_GAP + karaoke_h
    } else {
        top_h
    };
    let (row, _) = ui.allocate_exact_size(vec2(avail_w, row_h), Sense::hover());
    let top_row = Rect::from_min_size(row.min, vec2(row.width(), top_h));
    let visual = match at {
        Some(x) => {
            let x = anim::f32(&ctx, id.with("x"), x, motion.default_spatial);
            let x = x.min(top_row.right() - total_w).max(top_row.left());
            Rect::from_min_size(
                pos2(x, top_row.center().y - HEIGHT * 0.5),
                vec2(chip_w, HEIGHT),
            )
        }
        None => {
            let x = (top_row.center().x - total_w * 0.5).max(top_row.left());
            Rect::from_min_size(
                pos2(x, top_row.center().y - HEIGHT * 0.5),
                vec2(chip_w, HEIGHT),
            )
        }
    };
    let hit = Rect::from_min_max(
        pos2(visual.left(), visual.top() - 8.0),
        pos2(
            visual.right(),
            visual.bottom() + if stacked_now { 2.0 } else { 8.0 },
        ),
    );
    let response = ui
        .interact(hit, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    ctx.data_mut(|d| d.insert_temp(Id::new(LAST), (id, visual)));
    if response.clicked() && lead == Lead::Error {
        out.push(Command::ClearCraft);
    }

    // A new label fades in.
    let shown_key = id.with("label");
    let before: Option<String> = ctx.data(|d| d.get_temp(shown_key));
    if before.as_deref() != Some(label.as_str()) {
        ctx.data_mut(|d| d.insert_temp(shown_key, label.clone()));
        if before.is_some() {
            anim::fraction(&ctx, id.with("fade"), 0.0, motion.default_effects);
            anim::snap_f32(&ctx, id.with("fade"), 0.0);
        }
    }
    let fade = anim::fraction(&ctx, id.with("fade"), 1.0, motion.default_effects).clamp(0.0, 1.0);

    if ui.is_rect_visible(visual) {
        // Round at rest, squarer while pressed (Expressive buttons).
        let pressed = response.is_pointer_button_down_on();
        let radius = anim::f32(&ctx, id.with("radius"), if pressed { shape::SMALL } else { HEIGHT * 0.5 }, motion.fast_spatial);
        let radii = Radii::all(radius).clamped(visual);
        let painter = ui.painter();
        paint::container(painter, visual, radii, s.secondary_container, Stroke::NONE);
        let layer_target = if pressed {
            state::PRESSED
        } else if !crate::suppress_hover(&ctx) && response.hovered() {
            state::HOVER
        } else {
            0.0
        };
        let layer = anim::fraction(&ctx, id.with("layer"), layer_target, motion.fast_effects);
        paint::state_layer(painter, visual, radii, s.on_secondary_container, layer);

        let mut x = visual.left() + left;
        let cy = visual.center().y;
        let lead_rect = Rect::from_center_size(pos2(x + ICON * 0.5, cy), vec2(ICON, ICON));
        match lead {
            Lead::Progress(f) => {
                // The ring follows the job's share on its spring, which asks
                // for its own frames; the runtime wakes the window when the
                // share changes. Between those nothing moves.
                let f = anim::f32(&ctx, id.with("progress"), f, Spring::new(1.0, 120.0)).clamp(0.0, 1.0);
                ring(painter, lead_rect.center(), ICON * 0.5 - 1.5, f, s.on_secondary_container, slot_k);
            }
            Lead::Error => {
                Icon::Error.widget(false, s.error.gamma_multiply(slot_k), ICON).paint_at(ui, lead_rect);
            }
            Lead::None => {}
        }
        x += slot;
        let painter = ui.painter();
        painter.galley(pos2(x, cy - galley.size().y * 0.5), galley.clone(), content.gamma_multiply(fade));
        let chevron = Rect::from_center_size(pos2(visual.right() - 10.0 - ICON * 0.5, cy), vec2(ICON, ICON));
        Icon::ExpandMore
            .widget(false, s.on_secondary_container, ICON)
            .rotate(std::f32::consts::PI * open.clamp(0.0, 1.0), vec2(0.5, 0.5))
            .paint_at(ui, chevron);
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label));
    if karaoke_w > 0.0 {
        let karaoke_rect = if stacked {
            let bottom_y = top_row.bottom() + STACK_GAP;
            let kx = match at {
                Some(_) => visual.left().min(row.right() - karaoke_w).max(row.left()),
                None => (row.center().x - karaoke_w * 0.5).max(row.left()),
            };
            Rect::from_min_size(pos2(kx, bottom_y), vec2(karaoke_w, karaoke_h))
        } else {
            let kx = (visual.right() + KARAOKE_GAP)
                .min(top_row.right() - karaoke_w)
                .max(top_row.left());
            Rect::from_min_size(
                pos2(kx, top_row.center().y - karaoke_h * 0.5),
                vec2(karaoke_w, karaoke_h),
            )
        };
        super::karaoke_ui::show_lyrics_control(ui, karaoke_rect, state, out);
    }
    response
}

/// A small determinate circular indicator: the active arc in `color`, the
/// rest of the track faint, a gap between them (M3 circular progress).
fn ring(painter: &egui::Painter, c: Pos2, r: f32, f: f32, color: egui::Color32, alpha: f32) {
    use std::f32::consts::{FRAC_PI_2, TAU};
    let stroke = 2.5;
    let gap = 0.5;
    let arc = |from: f32, to: f32, col: egui::Color32| {
        if to - from < 0.01 {
            return;
        }
        let n = ((to - from) / TAU * 48.0).ceil().max(2.0) as usize;
        let pts: Vec<Pos2> = (0..=n)
            .map(|i| {
                let a = from + (to - from) * i as f32 / n as f32 - FRAC_PI_2;
                c + vec2(a.cos(), a.sin()) * r
            })
            .collect();
        painter.add(egui::Shape::line(pts, Stroke::new(stroke, col)));
    };
    let sweep = (f.max(0.03)) * TAU;
    arc(0.0, sweep, color.gamma_multiply(alpha));
    if sweep + 2.0 * gap < TAU {
        arc(sweep + gap, TAU - gap, color.gamma_multiply(0.24 * alpha));
    }
}

/// The work under way, for the dialog and the page: the Expressive loading
/// shape in its container, the stage (cross-fading when it changes) and a
/// wavy bar on a spring. Allocates an exact 48 dp tall block so parent
/// `Layout::left_to_right(Align::Center)` rows centre it accurately beside
/// buttons (unlike a nested `ui.horizontal`, which anchors at `interact_size.y`).
pub(crate) fn progress(ui: &mut Ui, b: &Busy, width: f32) {
    const SPINNER: f32 = 48.0;
    const GAP_X: f32 = 16.0;
    const LABEL_WAVE_GAP: f32 = 8.0;
    const WAVE_H: f32 = 10.0;

    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let shown = anim::f32(&ctx, ui.id().with("lyrics-ui-progress"), b.fraction, Spring::new(1.0, 120.0)).clamp(0.0, 1.0);
    let wave_w = (width - SPINNER - GAP_X).max(80.0);
    let total_w = SPINNER + GAP_X + wave_w;
    let (rect, _) = ui.allocate_exact_size(vec2(total_w, SPINNER), Sense::hover());

    let spinner_rect = Rect::from_min_size(rect.min, vec2(SPINNER, SPINNER));
    ui.place(spinner_rect, LoadingIndicator::new().contained(true).size(SPINNER));

    let label_h = TypeRole::TitleSmall.style().line_height;
    let stack_h = label_h + LABEL_WAVE_GAP + WAVE_H;
    let stack_top = rect.center().y - stack_h * 0.5;
    let stack_rect = Rect::from_min_size(pos2(rect.left() + SPINNER + GAP_X, stack_top), vec2(wave_w, stack_h));
    let mut col = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(stack_rect)
            .layout(egui::Layout::top_down(egui::Align::Min))
            .id_salt("lyrics-ui-progress-col"),
    );
    col.spacing_mut().item_spacing.y = 0.0;
    let fade = anim::fraction(&ctx, col.id().with(("stage", b.stage as u8)), 1.0, theme.motion.default_effects).clamp(0.0, 1.0);
    col.scope(|ui| {
        ui.multiply_opacity(fade);
        ui.add(egui::Label::new(TypeRole::TitleSmall.style().rich(&b.label, s.on_surface)).truncate());
    });
    col.add_space(LABEL_WAVE_GAP);
    crate::components::wavy_progress(&mut col, "lyrics-ui-wave", shown, wave_w);
    ctx.request_repaint();
}

/// The shown text in full in a card of `size`: following the song when it
/// is timed (a click seeks), else as plain text that scrolls.
pub(crate) fn text_card(ui: &mut Ui, size: egui::Vec2, state: &ViewState, out: &mut Vec<Command>) {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, shape::LARGE, s.surface_container);
    let l = &state.lyrics;
    // Another text cross-fades in and rises a little.
    let key = (l.source.map(LyricsSource::key), LyricsSync::of(&l.lines));
    let id = ui.id().with("lyrics-ui-text");
    let before: Option<(Option<&'static str>, Option<LyricsSync>)> = ctx.data(|d| d.get_temp(id.with("key")));
    if before != Some(key) {
        ctx.data_mut(|d| d.insert_temp(id.with("key"), key));
        if before.is_some() {
            anim::fraction(&ctx, id.with("k"), 0.0, theme.motion.default_spatial);
            anim::snap_f32(&ctx, id.with("k"), 0.0);
        }
    }
    let k = anim::fraction(&ctx, id.with("k"), 1.0, theme.motion.default_spatial);
    let inner = rect.shrink2(vec2(24.0, 16.0)).translate(vec2(0.0, (1.0 - k.clamp(0.0, 1.2)) * 16.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).id_salt("lyrics-ui-text-body"));
    child.set_clip_rect(rect.shrink(1.0).intersect(ui.clip_rect()));
    child.multiply_opacity(k.clamp(0.0, 1.0));
    if !l.lines.is_empty() {
        super::lyrics::made_preview(&mut child, inner.size(), state, &l.lines, out);
    } else if let Some(text) = l.plain.as_deref() {
        egui::ScrollArea::vertical().id_salt("lyrics-ui-plain").auto_shrink([false, false]).show(&mut child, |ui| {
            crate::typography::paint_bidi_paragraph(
                ui,
                text.trim(),
                TypeRole::BodyLarge.style(),
                s.on_surface,
                state.prefs.lyrics_align_center,
            );
        });
    } else {
        let text = if l.loading { nikgob_core::i18n::lyrics().searching } else { nikgob_core::i18n::lyrics().no_text };
        child.label(TypeRole::BodyLarge.style().rich(text, s.on_surface_variant));
    }
}

/// «15 Step · Radiohead»: what is playing.
pub(crate) fn playing(state: &ViewState) -> Option<String> {
    state.player.current.as_ref().map(|t| format!("{} · {}", t.title, t.artist))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_view::{LyricsOption, LyricsText};

    #[test]
    fn the_look_follows_the_setting_and_names_parse() {
        assert_eq!(Variant::of(0), Variant::Menu);
        assert_eq!(Variant::of(1), Variant::Dialog);
        assert_eq!(Variant::of(2), Variant::Page);
        assert_eq!(Variant::of(9), Variant::Menu);
        assert_eq!(Variant::parse("page"), Some(Variant::Page));
        assert_eq!(Variant::parse(""), None);
        // The default is the window; the setting picks the others.
        let mut p = nikgob_view::Prefs::default();
        assert_eq!(variant_or(None, &p), Variant::Dialog);
        p.lyrics_ui = 2;
        assert_eq!(variant_or(None, &p), Variant::Page);
        // The screenshot override wins.
        assert_eq!(variant_or(Some(Variant::Dialog), &p), Variant::Dialog);
    }

    #[test]
    fn progress_only_moves_on_through_the_stages() {
        let order = [
            overall(AlignStage::Decode, 0.0),
            overall(AlignStage::Separate, 0.0),
            overall(AlignStage::Separate, 1.0),
            overall(AlignStage::Listen, 0.5),
            overall(AlignStage::Align, 1.0),
        ];
        assert!(order.windows(2).all(|w| w[0] <= w[1]), "{order:?}");
        assert!(order.iter().all(|f| (0.0..=1.0).contains(f)));
    }

    #[test]
    fn downloads_say_how_much_in_the_unit_of_the_whole() {
        assert_eq!(stage_label(AlignStage::Download, Some((310_378_496, 743_440_384))), "Скачиваю модели · 296 из 709 МБ");
        assert_eq!(nikgob_core::i18n::lyrics::fmt_amount(429_496_730, 1_932_735_283), "0,4 из 1,8 ГБ");
        assert_eq!(stage_label(AlignStage::Listen, None), "Слушаю голос");
    }

    #[test]
    fn labels_say_the_source_and_how_it_goes_and_who_timed_it_only_in_the_list() {
        use std::time::Duration;
        let mut line = nikgob_view::LyricLine::new(Duration::from_secs(1), "Тёплое место");
        let lines = vec![line.clone()];
        let o = |source, sync, fits, made| LyricsOption { source, state: LyricsAvail::Ready(sync), fits, made };
        let mut l = LyricsView {
            source: Some(LyricsSource::Genius),
            lines: lines.clone(),
            made: true,
            sources: vec![
                o(LyricsSource::Genius, LyricsSync::Plain, Some(true), true),
                o(LyricsSource::Lrclib, LyricsSync::Line, Some(false), false),
                LyricsOption { source: LyricsSource::LyricsPlus, state: LyricsAvail::Missing, fits: None, made: false },
            ],
            texts: vec![LyricsText { source: Some(LyricsSource::Genius), made: Some(lines.clone()), ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(chip_label(&l), "Текст с Genius");
        // The only text there is: how it lights up goes without saying.
        assert_eq!(source_state(&l, LyricsSource::Genius), "");
        assert_eq!(source_state(&l, LyricsSource::Lrclib), "текст другой песни или версии");
        assert_eq!(source_state(&l, LyricsSource::LyricsPlus), "нет текста");
        // Another text that lights up otherwise: now each row says how.
        l.sources.push(o(LyricsSource::LrcRed, LyricsSync::Syllable, Some(true), false));
        assert_eq!(source_state(&l, LyricsSource::Genius), "плеер синхронизировал по строкам");
        assert_eq!(source_state(&l, LyricsSource::LrcRed), "синхронизирован по слогам");
        assert_eq!(capital("по строкам"), "По строкам");
        line.words.push(nikgob_view::LyricWord { start: Duration::from_secs(1), end: Duration::from_secs(2), text: "Тёплое ".into() });
        l.lines = vec![line];
        assert_eq!(chip_label(&l), "Текст с Genius");
        l.lines.clear();
        assert_eq!(chip_label(&l), "Текст с Genius · без подсветки");
        l.source = Some(LyricsSource::Own);
        assert_eq!(chip_label(&l), "Свой текст · без подсветки");
        assert_eq!(name(LyricsSource::Own), "Свой текст");
        l.source = Some(LyricsSource::Recognized);
        l.lines = lines.clone();
        assert_eq!(chip_label(&l), "Текст расслышан плеером");
        l.source = None;
        l.lines.clear();
        assert_eq!(chip_label(&l), "Текста нет");
        // Failed and paused sources render their localized state labels.
        l.sources.push(LyricsOption { source: LyricsSource::BetterLyrics, state: LyricsAvail::Paused, fits: None, made: false });
        l.sources.push(LyricsOption { source: LyricsSource::File, state: LyricsAvail::Failed, fits: None, made: false });
        assert_eq!(source_state(&l, LyricsSource::BetterLyrics), "на паузе");
        assert_eq!(source_state(&l, LyricsSource::File), "не отвечает");
        // No internal words anywhere, and nothing that reads like how the
        // lyrics light up.
        for w in [timed(LyricsSync::Line, false), timed(LyricsSync::Word, true), name(LyricsSource::Recognized).to_owned()] {
            assert!(!w.contains("распознан") && !w.contains("сделал") && !w.contains("подсвет") && !w.contains("целиком"), "{w}");
        }
        assert_eq!(timed(LyricsSync::Plain, true), "без синхронизации");
    }

    #[test]
    fn actions_make_what_the_shown_text_lacks() {
        use std::time::Duration;
        let made = |state: &ViewState| actions(state).iter().map(|a| (a.target, a.label, a.button, a.deep)).collect::<Vec<_>>();
        let mut state = ViewState::default();
        state.lyrics.source = Some(LyricsSource::Genius);
        state.lyrics.plain = Some("a".into());
        assert!(actions(&state).is_empty(), "nothing to listen to");
        state.lyrics.craft = LyricsCraft::Ready;
        // A plain text: lines (no deep variant), and words with theirs.
        let words = (LyricsSync::Word, "Подсветить по словам", "Подсветить по словам", Some("Подсветить по словам глубоко"));
        assert_eq!(made(&state), [(LyricsSync::Line, "Подсветить по строкам", "Подсветить по строкам", None), words]);
        let mut line = nikgob_view::LyricLine::new(Duration::from_secs(1), "a");
        state.lyrics.lines = vec![line.clone()];
        assert_eq!(made(&state), [words]);
        // Word timing there already: it can be made again, either way; the
        // button under «Подсветка» says it short.
        let again = [(LyricsSync::Word, "Сделать подсветку заново", "Сделать заново", Some("Сделать глубокую подсветку"))];
        line.words.push(nikgob_view::LyricWord { start: Duration::from_secs(1), end: Duration::from_secs(2), text: "a".into() });
        state.lyrics.lines = vec![line];
        assert_eq!(made(&state), again);
        // Seen by lines, the words are still there: made anew, not again.
        state.lyrics.shows = vec![LyricsSync::Word, LyricsSync::Line, LyricsSync::Plain];
        state.lyrics.lines.iter_mut().for_each(|l| l.words.clear());
        assert_eq!(made(&state), again);
        state.lyrics.source = Some(LyricsSource::Recognized);
        assert!(actions(&state).is_empty());
        // A clip whose song is unclear: why, instead of the action.
        state.lyrics.source = Some(LyricsSource::Genius);
        state.lyrics.craft = LyricsCraft::No("Нельзя: это клип".into());
        assert!(actions(&state).is_empty());
        assert_eq!(no_craft(&state), Some("Нельзя: это клип"));
    }

    /// The command carries the mode asked for.
    #[test]
    fn timing_asked_for_carries_its_mode() {
        let mut state = ViewState::default();
        let mut out = Vec::new();
        make(&state, LyricsSync::Word, true, &mut out);
        assert!(out.is_empty(), "no text: nothing asked");
        state.lyrics.track = Some(nikgob_view::TrackId::new());
        state.lyrics.source = Some(LyricsSource::Genius);
        make(&state, LyricsSync::Word, true, &mut out);
        make(&state, LyricsSync::Word, false, &mut out);
        make(&state, LyricsSync::Line, false, &mut out);
        let asked: Vec<_> = out
            .iter()
            .map(|c| match c {
                Command::CraftLyrics { source: LyricsSource::Genius, target, deep, .. } => (*target, *deep),
                c => panic!("{c:?}"),
            })
            .collect();
        assert_eq!(asked, [(LyricsSync::Word, true), (LyricsSync::Word, false), (LyricsSync::Line, false)]);
    }

    #[test]
    fn a_text_with_timing_offers_how_to_see_it() {
        use std::time::Duration;
        let mut state = ViewState::default();
        state.lyrics.track = Some(nikgob_view::TrackId::new());
        state.lyrics.shows = vec![LyricsSync::Plain];
        assert!(shows(&state).is_empty(), "a plain text: no choice");
        state.lyrics.shows = vec![LyricsSync::Word, LyricsSync::Line, LyricsSync::Plain];
        assert_eq!(shows(&state).iter().map(|s| s.1).collect::<Vec<_>>(), ["По словам", "По строкам", "Без подсветки"]);
        state.lyrics.shows = vec![LyricsSync::Line, LyricsSync::Plain];
        assert_eq!(all_shows(&state).map(|s| s.2), [false, true, true]);
        // Seen as it is now; picking that again asks for nothing.
        assert_eq!(seen(&state.lyrics), LyricsSync::Plain);
        state.lyrics.lines = vec![nikgob_view::LyricLine::new(Duration::from_secs(1), "a")];
        assert_eq!(seen(&state.lyrics), LyricsSync::Line);
        let mut out = Vec::new();
        show_as(&state, LyricsSync::Line, &mut out);
        assert!(out.is_empty());
        show_as(&state, LyricsSync::Plain, &mut out);
        assert!(matches!(out[..], [Command::ShowLyricsAs(_, LyricsSync::Plain)]));
    }

    #[test]
    fn only_a_savable_text_is_saved() {
        let mut l = LyricsView::default();
        l.source = Some(LyricsSource::Lrclib);
        let mut state = ViewState::default();
        state.lyrics = l;
        state.lyrics.track = Some(nikgob_view::TrackId::new());
        let mut out = Vec::new();
        save(&state, &mut out);
        assert!(out.is_empty(), "not savable");
        state.lyrics.savable = true;
        save(&state, &mut out);
        assert!(matches!(out[..], [Command::SaveLyrics { source: LyricsSource::Lrclib, .. }]));
    }

    /// A song without a file says when keeping its text saves the song too.
    #[test]
    fn keeping_a_stream_s_text_says_whether_the_song_goes_too() {
        let mut state = ViewState::default();
        assert_eq!(save_label(&state), "Сохранить текст");
        state.prefs.lyrics_stream_keep = 1;
        assert_eq!(save_label(&state), "Сохранить текст", "a file's text");
        state.lyrics.stream = true;
        assert_eq!(save_label(&state), "Сохранить текст", "a clip: only its text");
        state.lyrics.craft = LyricsCraft::Ready;
        assert_eq!(save_label(&state), "Сохранить песню и текст");
        state.prefs.lyrics_stream_keep = 0;
        assert_eq!(save_label(&state), "Сохранить текст");
        // Its kept text is no file's.
        state.lyrics.source = Some(LyricsSource::File);
        assert_eq!(source_name(&state.lyrics, LyricsSource::File), "Сохранённый текст");
        assert_eq!(source_name(&state.lyrics, LyricsSource::Genius), "Genius");
        state.lyrics.stream = false;
        assert_eq!(source_name(&state.lyrics, LyricsSource::File), "Файл трека");
    }

    #[test]
    fn stream_sources_and_caption_language_labels() {
        let mut l = LyricsView {
            lines: vec![nikgob_view::LyricLine::new(std::time::Duration::from_secs(1), "Hello")],
            source: Some(LyricsSource::Spotify),
            ..Default::default()
        };
        assert_eq!(chip_label(&l), "Текст с Spotify");
        l.source = Some(LyricsSource::YoutubeMusic);
        assert_eq!(chip_label(&l), "Текст с YouTube Music");
        l.source = Some(LyricsSource::YoutubeCaptions);
        assert_eq!(chip_label(&l), "Субтитры YouTube");
        l.caption_lang = Some("en".into());
        l.caption_langs = vec![
            nikgob_view::CaptionTrackInfo { lang: "en".into(), name: "English".into(), auto_generated: false },
            nikgob_view::CaptionTrackInfo { lang: "ru".into(), name: "Russian".into(), auto_generated: true },
        ];
        assert_eq!(chip_label(&l), "Субтитры YouTube · EN");
        assert_eq!(caption_lang_label(&l.caption_langs[0]), "English");
        assert_eq!(caption_lang_label(&l.caption_langs[1]), "Russian (авто)");
    }

    #[test]
    fn paused_sources_offer_settings_navigation_and_tooltip() {
        assert_eq!(source_action(LyricsAvail::Ready(LyricsSync::Word)), Some(SourceAction::Pick));
        assert_eq!(source_action(LyricsAvail::Paused), Some(SourceAction::OpenSettings));
        for state in [LyricsAvail::Loading, LyricsAvail::Missing, LyricsAvail::Failed] {
            assert_eq!(source_action(state), None, "{state:?}");
            assert_eq!(source_tooltip(state), None, "{state:?}");
        }
        assert_eq!(source_tooltip(LyricsAvail::Ready(LyricsSync::Line)), None);
        assert!(source_tooltip(LyricsAvail::Paused).is_some_and(|t| !t.is_empty()));

        let ctx = Context::default();
        open_sources_settings(&ctx);
        assert_eq!(take_request(&ctx), Some(Request::SourcesSettings));
        assert_eq!(take_request(&ctx), None);
    }
}
