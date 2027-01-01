//! The local REST API's settings (`[api]` of settings.toml), kept and
//! applied by the loop and never by the API's own thread, and what the
//! API server reports back: where it listens, the tokens it saw used.
//!
//! A revoked token is refused at once (the server follows
//! [`nikgob_view::ApiView`]) and stays in the file, marked, while its
//! snackbar's «Отменить» is up; then it goes for good. The last use of a
//! token is shown at once and written rarely.
//!
//! The requests of the API that wait for work of the loop's own (a share
//! link, the tags in files, a search of the download sources) answer
//! through their [`ApiReply`]; a download too large to start by itself
//! waits in «Подтверди» as a card of its own ([`API_CONFIRM_ID`]).

use std::time::{Duration, Instant};

use nikgob_core::i18n::activity_in;
use nikgob_core::i18n::activity::fmt_quoted_in;
use nikgob_core::i18n::Locale;
use nikgob_core::model::{ReleaseId, TrackId, WishlistItem, WishlistScope, WishlistStatus};
use nikgob_core::settings::{ApiSettings, ApiTokenRecord, Settings};
use nikgob_core::source::SourceError;
use nikgob_view::{
    ApiActor, ApiConfirmLine, ApiReply, ApiTokenView, ApiView, Command, Confirm, ConfirmOption, McpApprovalAsk, McpPairAsk, McpScope,
    PendingMcpApproval, PendingMcpClient,
};

use crate::{PlaybackEvent, Worker};

/// Bit of the «Подтверди» ids of downloads the API asked for (the other
/// parts of the runtime use bits 44–48).
pub(crate) const API_CONFIRM_ID: u64 = 1 << 50;
/// Cards of the API in «Подтверди» at most; a new one pushes out the oldest.
const API_CONFIRMS: usize = 16;
/// Runs whose skips are kept for the API to read.
const API_SKIPS_KEPT: usize = 32;
/// Offers of a dry search of the sources answered at most.
const OFFERS_ANSWERED: usize = 12;
/// A source's dry search at most (the API waits a little longer).
const SOURCE_SEARCH_TIMEOUT: Duration = Duration::from_secs(60);
/// AI clients waiting for «Разрешить» at once at most (the API caps them
/// too); one more is refused.
const MCP_PAIRS_MAX: usize = 4;
/// Pending destructive MCP actions waiting for in-player user approval at once.
const MCP_APPROVALS_MAX: usize = 8;

/// Whether a destructive MCP approval request may wait for the user.
pub(crate) fn mcp_approval_admit(waiting: &[McpApprovalAsk], ask: &McpApprovalAsk, now_ms: i64) -> Result<(), &'static str> {
    let a = &ask.approval;
    if a.id.trim().is_empty() || a.action.trim().is_empty() || a.summary.trim().is_empty() {
        return Err("malformed");
    }
    if a.expires_unix_ms <= now_ms {
        return Err("expired");
    }
    if waiting.iter().any(|w| w.approval.id == a.id) {
        return Err("duplicate");
    }
    if waiting.len() >= MCP_APPROVALS_MAX {
        return Err("busy");
    }
    Ok(())
}

/// Destructive MCP approval requests lapsed at `now_ms`, taken out of `waiting`.
pub(crate) fn mcp_approval_take_expired(waiting: &mut Vec<McpApprovalAsk>, now_ms: i64) -> Vec<McpApprovalAsk> {
    let (gone, keep): (Vec<_>, Vec<_>) = std::mem::take(waiting).into_iter().partition(|a| a.approval.expires_unix_ms <= now_ms);
    *waiting = keep;
    gone
}

/// Whether an API token id is safe (non-empty ASCII alphanumerics, `-`, `_`;
/// never contains `:` so a peer cannot forge `mesh:`-prefixed token ids).
fn valid_token_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains(':')
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn safe_settings_err(e: &nikgob_core::settings::SettingsError) -> String {
    match e {
        nikgob_core::settings::SettingsError::Parse { path, .. } => {
            format!("invalid settings file {} (TOML parse error)", path.display())
        }
        other => other.to_string(),
    }
}

/// Whether a pairing request from the API may wait for the user: a sane
/// id, name and hash, not lapsed, not a repeat, room left. The reason in
/// words otherwise (the client hears `denied` or `expired`).
pub(crate) fn mcp_admit(waiting: &[McpPairAsk], ask: &McpPairAsk, now_ms: i64) -> Result<(), &'static str> {
    let c = &ask.client;
    if c.id.trim().is_empty() || nikgob_view::sanitize_mcp_client_name(&c.client_name).as_deref() != Some(c.client_name.as_str()) {
        return Err("malformed");
    }
    if !valid_token_id(&ask.token_id) || nikgob_core::api_token::Hashed::parse(&ask.token_hash).is_none() {
        return Err("malformed");
    }
    if c.expires_unix_ms <= now_ms {
        return Err("expired");
    }
    if waiting.iter().any(|w| w.client.id == c.id || w.token_id == ask.token_id) {
        return Err("duplicate");
    }
    if waiting.len() >= MCP_PAIRS_MAX {
        return Err("busy");
    }
    Ok(())
}

/// The requests lapsed at `now_ms`, taken out of `waiting` (the rest stay
/// in order).
pub(crate) fn mcp_take_expired(waiting: &mut Vec<McpPairAsk>, now_ms: i64) -> Vec<McpPairAsk> {
    let (gone, keep): (Vec<_>, Vec<_>) = std::mem::take(waiting).into_iter().partition(|a| a.client.expires_unix_ms <= now_ms);
    *waiting = keep;
    gone
}

/// The token an approval keeps: named `MCP: <client>`, with the preset and
/// actor of the scope the user picked.
pub(crate) fn mcp_token_record(ask: &McpPairAsk, scope: McpScope, now_ms: i64) -> ApiTokenRecord {
    let (preset, actor) = scope.grant();
    ApiTokenRecord {
        id: ask.token_id.clone(),
        name: nikgob_view::mcp_token_name(&ask.client.client_name),
        preset,
        actor,
        hash: ask.token_hash.clone(),
        created_ms: now_ms,
        last_used_ms: None,
        revoked_ms: None,
    }
}

/// A download of the API waiting in «Подтверди»: what it asks for as data,
/// its card made in the UI's language of the moment it is published.
struct ApiConfirm {
    id: u64,
    lines: Vec<ApiConfirmLine>,
    /// Who asked (its token's name).
    caller: String,
    /// What «Скачать» runs.
    commands: Vec<Command>,
}

/// The card of a download the API asked for, in `loc`.
pub(crate) fn confirm_card(id: u64, lines: &[ApiConfirmLine], caller: &str, loc: Locale) -> Confirm {
    let s = activity_in(loc);
    let title = match lines {
        [one] => one.text_in(loc),
        [first, rest @ ..] => nikgob_core::i18n::activity::fmt_and_more_in(loc, &first.text_in(loc), rest.len()),
        [] => nikgob_core::i18n::downloads_in(loc).incoming.to_owned(),
    };
    Confirm {
        id,
        title,
        origin: nikgob_core::i18n::activity::fmt_api_request_from_in(loc, caller),
        question: s.download_q.to_owned(),
        options: lines
            .iter()
            .map(|l| ConfirmOption { label: l.text_in(loc), detail: String::new(), recommended: false })
            .collect(),
        skip_label: s.dont_download.to_owned(),
        accept_label: s.download.to_owned(),
        pick: None,
        yes_no: true,
    }
}

/// The tokens' last uses are written to settings.toml at most this often
/// (and when the player quits).
const USED_SAVE_EVERY: Duration = Duration::from_secs(10 * 60);

/// A revoked token is removed for good no sooner than this after the
/// revoke (its snackbar gone).
const REVOKED_KEPT_MS: i64 = 5_000;

/// What the loop keeps of the API between turns.
#[derive(Default)]
pub(crate) struct ApiKeep {
    /// Uses of the tokens shown but not written yet.
    used_unsaved: bool,
    used_saved_at: Option<Instant>,
    /// The shuffle an API request asked for the next list it makes
    /// ([`Command::ApiShuffle`]); gone at the end of its request.
    pub(crate) next_shuffle: Option<bool>,
    /// A device switch is waiting for its device: a device error now is the
    /// new device's (the one heard plays on).
    pub(crate) switching_device: bool,
    /// The device heard failed and nothing has played since.
    device_failed: bool,
    /// Who the API request being run plays for (its token's actor), while
    /// its commands run: what the history's events are to carry once they
    /// have an actor.
    pub(crate) actor: Option<ApiActor>,
    /// Downloads of the API waiting in «Подтверди», oldest first.
    confirms: Vec<ApiConfirm>,
    next_confirm: u64,
    /// An [`Command::ApiRun`] is being run: what its commands could not do
    /// goes to [`Self::skipped`].
    pub(crate) in_run: bool,
    pub(crate) skipped: Vec<String>,
    /// In-flight TV pairing Guest tokens kept strictly in memory until relay
    /// approval succeeds (never written to `settings.toml` or gossiped over
    /// Mesh while pending, while accepted by the local HTTP API).
    pub(crate) pending_tv_tokens: Vec<ApiTokenView>,
    /// AI clients on this computer waiting for «Разрешить» / «Отклонить»,
    /// oldest first, with the replies their API requests wait on.
    pub(crate) mcp_pairs: Vec<McpPairAsk>,
    /// Destructive MCP actions waiting for explicit in-player user approval,
    /// oldest first, with the replies their API requests wait on.
    pub(crate) mcp_approvals: Vec<McpApprovalAsk>,
    /// Revoked token purge deadlines `(token_id, purge_at_ms)` mirrored from
    /// `settings.toml` whenever tokens are loaded or saved, so `api_tick()`
    /// skips synchronous disk I/O until a revoked token actually becomes due.
    revoked_deadlines: Vec<(String, i64)>,
}

/// What a device event says of the sound: `Some(true)` it comes out,
/// `Some(false)` the device heard failed, None nothing new. `switching`:
/// a device switch waits for its device.
pub(crate) fn audio_news(ev: &PlaybackEvent, switching: bool) -> Option<bool> {
    match ev {
        PlaybackEvent::DeviceError { .. } => (!switching).then_some(false),
        PlaybackEvent::Started { .. }
        | PlaybackEvent::TrackChanged { .. }
        | PlaybackEvent::Resumed
        | PlaybackEvent::Position { .. }
        | PlaybackEvent::PositionAt { .. }
        | PlaybackEvent::DeviceReady { .. } => Some(true),
        _ => None,
    }
}

fn token_view(t: &ApiTokenRecord) -> ApiTokenView {
    ApiTokenView {
        id: t.id.clone(),
        name: t.name.clone(),
        preset: t.preset,
        actor: t.actor,
        created_ms: t.created_ms,
        last_used_ms: t.last_used_ms,
        revoked: t.revoked_ms.is_some(),
        hash: t.hash.clone(),
    }
}

/// `api` of settings.toml plus any in-flight `pending` TV pairing tokens into
/// the view; where the server listens (its own report) and the sync point stay.
fn apply(view: &mut ApiView, api: &ApiSettings, pending: &[ApiTokenView], configurable: bool) {
    view.enabled = api.enabled;
    view.access = api.access;
    view.address = api.address.trim().to_owned();
    view.port = api.port;
    let mut tokens: Vec<ApiTokenView> = api.tokens.iter().map(token_view).collect();
    let mut pending_ids: Vec<String> = Vec::new();
    for p in pending {
        if !tokens.iter().any(|t| t.id == p.id) {
            tokens.push(p.clone());
            pending_ids.push(p.id.clone());
        }
    }
    view.tokens = tokens;
    view.pending_token_ids = pending_ids;
    view.configurable = configurable;
}

/// A revoked Guest TV token stays tombstoned for 30 days so mesh gossip from
/// offline peers cannot resurrect a disconnected TV.
const GUEST_REVOKED_KEPT_MS: i64 = 30 * 24 * 3600 * 1000;
/// Cap on tombstoned Guest tokens retained in settings.toml to prevent unbounded growth.
const MAX_GUEST_TOMBSTONES: usize = 128;
/// Cap on simultaneously active synced Guest tokens retained in settings.toml.
const MAX_ACTIVE_SYNCED_GUEST_TOKENS: usize = 16;

/// Normalized device-name key for deduplicating Guest TV tokens (trimmed,
/// lowercased).
pub(crate) fn guest_token_name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// True for Guest TV tokens synced across Mesh peers; false for localhost MCP
/// tokens even when approved with `McpScope::Guest`.
pub(crate) fn is_tv_guest_token(t: &ApiTokenRecord) -> bool {
    nikgob_view::is_tv_guest_credentials(t.actor, &t.name)
}

/// Tombstones superseded active [`ApiActor::Guest`] TV tokens that share the same
/// normalized device name, keeping only the single newest token per name
/// (deterministically ordered by `(created_ms, id)` so every owner peer in the
/// Mesh ring converges on the exact same winner). Returns `true` if any token
/// was revoked.
pub(crate) fn dedupe_guest_tokens(tokens: &mut [ApiTokenRecord], now: i64) -> bool {
    let mut winners: std::collections::HashMap<String, (i64, String)> = std::collections::HashMap::new();
    for t in tokens.iter() {
        if !is_tv_guest_token(t) || t.revoked_ms.is_some() {
            continue;
        }
        let key = guest_token_name_key(&t.name);
        if key.is_empty() {
            continue;
        }
        let rank = (t.created_ms, t.id.clone());
        match winners.get(&key) {
            Some(best) if *best >= rank => {}
            _ => {
                winners.insert(key, rank);
            }
        }
    }
    let mut changed = false;
    for t in tokens.iter_mut() {
        if !is_tv_guest_token(t) || t.revoked_ms.is_some() {
            continue;
        }
        let key = guest_token_name_key(&t.name);
        if let Some((_, win_id)) = winners.get(&key)
            && *win_id != t.id
        {
            t.revoked_ms = Some(now);
            changed = true;
        }
    }
    changed
}

/// Merges Guest TV tokens gossiped over Mesh presence into `api`, deduplicating
/// active tokens that share the same normalized device name and tombstoning
/// stale zombie arrivals that are strictly older than an already-known token
/// for the same device. Returns `(changed, added_live)`.
pub(crate) fn merge_synced_guest_tokens(
    api: &mut ApiSettings,
    incoming: Vec<nikgob_view::SyncedGuestToken>,
    now: i64,
) -> (bool, bool) {
    let mut changed = false;
    let mut added_live = false;
    for tok in incoming {
        let name = tok.name.trim();
        if !valid_token_id(&tok.id)
            || name.is_empty()
            || nikgob_view::is_mcp_token(name)
            || nikgob_core::api_token::Hashed::parse(&tok.hash).is_none()
        {
            continue;
        }
        if let Some(existing) = api.tokens.iter_mut().find(|t| t.id == tok.id) {
            if is_tv_guest_token(existing) && tok.revoked && existing.revoked_ms.is_none() {
                existing.revoked_ms = Some(now);
                changed = true;
            }
        } else if tok.revoked {
            // Persist incoming revoked tombstones even for unknown ids so an
            // offline third Owner peer cannot resurrect the revoked TV token later.
            api.tokens.push(ApiTokenRecord {
                id: tok.id,
                name: name.chars().take(48).collect(),
                preset: tok.preset,
                actor: ApiActor::Guest,
                hash: tok.hash,
                created_ms: tok.created_ms,
                last_used_ms: None,
                revoked_ms: Some(now),
            });
            changed = true;
        } else {
            let key = guest_token_name_key(name);
            let superseded = !key.is_empty()
                && api.tokens.iter().any(|t| {
                    is_tv_guest_token(t)
                        && guest_token_name_key(&t.name) == key
                        && (t.created_ms, t.id.as_str()) > (tok.created_ms, tok.id.as_str())
                });
            api.tokens.push(ApiTokenRecord {
                id: tok.id,
                name: name.chars().take(48).collect(),
                preset: tok.preset,
                actor: ApiActor::Guest,
                hash: tok.hash,
                created_ms: tok.created_ms,
                last_used_ms: None,
                revoked_ms: superseded.then_some(now),
            });
            changed = true;
            if !superseded {
                added_live = true;
            }
        }
    }
    if dedupe_guest_tokens(&mut api.tokens, now) {
        changed = true;
    }
    // Cap simultaneously active Guest TV tokens deterministically by newest `(created_ms, id)`
    // so a rogue or misconfigured peer cannot flood `settings.toml` with unlimited guest tokens.
    let active_guests: Vec<(i64, String)> = api
        .tokens
        .iter()
        .filter(|t| is_tv_guest_token(t) && t.revoked_ms.is_none())
        .map(|t| (t.created_ms, t.id.clone()))
        .collect();
    if active_guests.len() > MAX_ACTIVE_SYNCED_GUEST_TOKENS {
        let mut sorted = active_guests;
        sorted.sort();
        let excess = sorted.len() - MAX_ACTIVE_SYNCED_GUEST_TOKENS;
        let revoke_ids: std::collections::HashSet<String> = sorted.into_iter().take(excess).map(|(_, id)| id).collect();
        for t in &mut api.tokens {
            if revoke_ids.contains(&t.id) && t.revoked_ms.is_none() {
                t.revoked_ms = Some(now);
                changed = true;
            }
        }
    }
    // Keep at most `MAX_GUEST_TOMBSTONES` most recently revoked Guest TV tombstones
    // (evicting the oldest `revoked_ms` first so revoking a long-lived older
    // token never immediately drops its fresh tombstone).
    let tombstone_count = api.tokens.iter().filter(|t| is_tv_guest_token(t) && t.revoked_ms.is_some()).count();
    if tombstone_count > MAX_GUEST_TOMBSTONES {
        let mut tombstones: Vec<(i64, i64, String)> = api
            .tokens
            .iter()
            .filter(|t| is_tv_guest_token(t) && t.revoked_ms.is_some())
            .map(|t| (t.revoked_ms.unwrap_or(0), t.created_ms, t.id.clone()))
            .collect();
        tombstones.sort();
        let drop_ids: std::collections::HashSet<String> = tombstones
            .into_iter()
            .take(tombstone_count - MAX_GUEST_TOMBSTONES)
            .map(|(_, _, id)| id)
            .collect();
        api.tokens.retain(|t| !drop_ids.contains(&t.id));
        changed = true;
    }
    (changed, added_live)
}

/// Returns `(token_id, purge_at_ms)` deadlines for every revoked token in `tokens`.
pub(crate) fn token_purge_deadlines(tokens: &[ApiTokenRecord]) -> Vec<(String, i64)> {
    tokens
        .iter()
        .filter_map(|t| {
            let at = t.revoked_ms?;
            let keep = if is_tv_guest_token(t) { GUEST_REVOKED_KEPT_MS } else { REVOKED_KEPT_MS };
            Some((t.id.clone(), at.saturating_add(keep)))
        })
        .collect()
}

/// True when at least one revoked token deadline has elapsed at `now` and its
/// undo toast is no longer visible.
pub(crate) fn has_due_token_purge(
    deadlines: &[(String, i64)],
    now: i64,
    undo_up: impl Fn(&str) -> bool,
) -> bool {
    deadlines
        .iter()
        .any(|(id, purge_at)| now >= *purge_at && !undo_up(id))
}

/// Fast in-memory pre-check for [`Command::ApiSyncGuestTokens`]: returns `true`
/// only when at least one valid incoming synced Guest TV token would actually
/// mutate `settings.toml` (unknown token ID, or revoking an active Guest TV
/// token). Avoids synchronous `Settings::load` disk I/O on no-op Mesh presence
/// heartbeats.
pub(crate) fn guest_tokens_sync_would_change(
    view: &ApiView,
    incoming: &[nikgob_view::SyncedGuestToken],
) -> bool {
    incoming.iter().any(|tok| {
        let name = tok.name.trim();
        if !valid_token_id(&tok.id)
            || name.is_empty()
            || nikgob_view::is_mcp_token(name)
            || nikgob_core::api_token::Hashed::parse(&tok.hash).is_none()
        {
            return false;
        }
        let existing = view
            .tokens
            .iter()
            .find(|t| t.id == tok.id && !view.pending_token_ids.iter().any(|p| p == &t.id));
        match existing {
            Some(t) => nikgob_view::is_tv_guest_credentials(t.actor, &t.name) && tok.revoked && !t.revoked,
            None => true,
        }
    })
}

/// The revoked tokens that may go for good at `now` (unix ms): their
/// snackbar is gone (`undo_up` says whose is up) and they were revoked at
/// least [`REVOKED_KEPT_MS`] ago (or [`GUEST_REVOKED_KEPT_MS`] for synced Guest TVs).
pub(crate) fn purgeable(tokens: &[ApiTokenRecord], now: i64, undo_up: impl Fn(&str) -> bool) -> Vec<String> {
    tokens
        .iter()
        .filter(|t| {
            let keep = if is_tv_guest_token(t) { GUEST_REVOKED_KEPT_MS } else { REVOKED_KEPT_MS };
            t.revoked_ms.is_some_and(|at| now - at >= keep) && !undo_up(&t.id)
        })
        .map(|t| t.id.clone())
        .collect()
}

impl Worker {
    /// `[api]` into the view at start. Tokens revoked in a run that ended
    /// lost their «Отменить» with it: they go now.
    pub(crate) fn api_load(&mut self) {
        self.publish_audio();
        let Some(path) = self.settings_path.clone() else { return };
        let mut settings = match Settings::load(&path) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("api: settings.toml not read: {}", safe_settings_err(&e));
                return;
            }
        };
        let now = nikgob_library::now_ms();
        let before = settings.api.tokens.len();
        settings.api.tokens.retain(|t| {
            t.revoked_ms.is_none_or(|at| is_tv_guest_token(t) && now - at < GUEST_REVOKED_KEPT_MS)
        });
        let deduped = dedupe_guest_tokens(&mut settings.api.tokens, now);
        if (settings.api.tokens.len() != before || deduped)
            && let Err(e) = settings.save(&path)
        {
            log::warn!("api: revoked tokens not removed: {e}");
        }
        let api = settings.api;
        self.api.revoked_deadlines = token_purge_deadlines(&api.tokens);
        let pending = self.api.pending_tv_tokens.clone();
        self.publish(move |s| apply(&mut s.api, &api, &pending, true));
    }

    /// Adds an in-flight TV pairing token to memory and publishes it into
    /// `ViewState.api` (`tokens` + `pending_token_ids`) without persisting it
    /// to `settings.toml` or exposing it to Mesh gossip.
    pub(crate) fn add_pending_tv_token(&mut self, token: ApiTokenView) {
        self.api.pending_tv_tokens.retain(|t| t.id != token.id);
        self.api.pending_tv_tokens.push(token.clone());
        let pending_id = token.id.clone();
        self.publish(move |s| {
            s.api.tokens.retain(|t| t.id != pending_id);
            s.api.tokens.push(token);
            if !s.api.pending_token_ids.iter().any(|p| p == &pending_id) {
                s.api.pending_token_ids.push(pending_id);
            }
        });
    }

    /// Drops an in-flight TV pairing token from memory and `ViewState.api`.
    pub(crate) fn remove_pending_tv_token(&mut self, token_id: &str) {
        let before = self.api.pending_tv_tokens.len();
        self.api.pending_tv_tokens.retain(|t| t.id != token_id);
        let target = token_id.to_owned();
        let in_view = { self.state.read().api.pending_token_ids.iter().any(|p| p == &target) };
        if self.api.pending_tv_tokens.len() != before || in_view {
            self.publish(move |s| {
                if s.api.pending_token_ids.iter().any(|p| p == &target) {
                    s.api.pending_token_ids.retain(|p| p != &target);
                    s.api.tokens.retain(|t| t.id != target);
                }
            });
        }
    }

    /// Drops all in-flight TV pairing tokens from memory and `ViewState.api`.
    pub(crate) fn clear_pending_tv_tokens(&mut self) {
        let in_view = { !self.state.read().api.pending_token_ids.is_empty() };
        if self.api.pending_tv_tokens.is_empty() && !in_view {
            return;
        }
        self.api.pending_tv_tokens.clear();
        self.publish(|s| {
            if !s.api.pending_token_ids.is_empty() {
                let ids = std::mem::take(&mut s.api.pending_token_ids);
                s.api.tokens.retain(|t| !ids.iter().any(|id| id == &t.id));
            }
        });
    }

    /// Whether sound can come out, into the view: the engine started, and
    /// the device heard did not fail since something last played.
    pub(crate) fn publish_audio(&mut self) {
        let no_audio = !self.playback.available() || self.api.device_failed;
        if self.state.read().no_audio != no_audio {
            self.publish(move |s| s.no_audio = no_audio);
        }
    }

    /// A playback event, for [`nikgob_view::ViewState::no_audio`].
    pub(crate) fn api_audio_event(&mut self, ev: &PlaybackEvent) {
        if matches!(ev, PlaybackEvent::DeviceError { .. } | PlaybackEvent::DeviceReady { .. }) {
            // The switch got its answer either way.
            let switching = std::mem::take(&mut self.api.switching_device);
            if let Some(ok) = audio_news(ev, switching) {
                self.api.device_failed = !ok;
            }
        } else if audio_news(ev, false) == Some(true) {
            if !self.api.device_failed {
                return;
            }
            self.api.device_failed = false;
        } else {
            return;
        }
        self.publish_audio();
    }

    /// Changes `[api]` in settings.toml (`edit` says whether it changed
    /// anything) with the tokens' last uses as shown, and shows the result.
    /// False when nothing was saved; a failure is a toast.
    fn api_edit(&mut self, edit: impl FnOnce(&mut ApiSettings) -> bool) -> bool {
        match self.api_save(edit) {
            Ok(saved) => saved,
            Err(why) => {
                self.toast_err(why, None);
                false
            }
        }
    }

    /// [`Self::api_edit`] with the failure in words instead of a toast.
    pub(crate) fn api_save(&mut self, edit: impl FnOnce(&mut ApiSettings) -> bool) -> Result<bool, &'static str> {
        let s = activity_in(self.locale());
        let Some(path) = self.settings_path.clone() else {
            return Err(s.no_settings_place);
        };
        // A file that cannot be read is not replaced by defaults: that would
        // drop every other secret in it.
        let mut settings = match Settings::load(&path) {
            Ok(s) => s,
            Err(e) => {
                log::error!("loading settings: {}", safe_settings_err(&e));
                return Err(s.settings_unreadable);
            }
        };
        {
            let st = self.state.read();
            for t in &mut settings.api.tokens {
                if let Some(v) = st.api.tokens.iter().find(|v| v.id == t.id) {
                    t.last_used_ms = t.last_used_ms.max(v.last_used_ms);
                }
            }
        }
        if !edit(&mut settings.api) {
            self.api.revoked_deadlines = token_purge_deadlines(&settings.api.tokens);
            return Ok(false);
        }
        if let Err(e) = settings.save(&path) {
            log::error!("saving settings: {e}");
            return Err(nikgob_core::i18n::errors_in(self.locale()).failed_save_prefs);
        }
        self.api.used_unsaved = false;
        self.api.used_saved_at = Some(Instant::now());
        let api = settings.api;
        self.api.revoked_deadlines = token_purge_deadlines(&api.tokens);
        let pending = self.api.pending_tv_tokens.clone();
        self.publish(move |s| apply(&mut s.api, &api, &pending, true));
        Ok(true)
    }

    pub(crate) fn api_command(&mut self, c: Command) {
        let loc = self.locale();
        match c {
            Command::SetApiEnabled(on) => {
                if !on {
                    self.mcp_pair_deny_all();
                    self.mcp_approval_deny_all();
                }
                self.api_edit(|a| {
                    a.enabled = on;
                    true
                });
            }
            Command::SetApiAccess(access) => {
                self.api_edit(|a| {
                    // An explicit address of the file stands for «Домашняя
                    // сеть»; «Этот компьютер» takes it away.
                    if access == nikgob_view::ApiAccess::Local {
                        a.address.clear();
                    }
                    a.access = access;
                    true
                });
            }
            Command::SetApiPort(port) => {
                if port < 1024 {
                    log::warn!("api: port {port} refused");
                    return;
                }
                self.api_edit(|a| {
                    a.port = port;
                    true
                });
            }
            Command::ApiCreateToken(t) => {
                let id = t.id.clone();
                if !valid_token_id(&t.id) || t.name.trim().is_empty() || nikgob_core::api_token::Hashed::parse(&t.hash).is_none() {
                    log::warn!("api: a token without a valid id, name or hash refused");
                    let text = activity_in(loc).token_unnamed;
                    self.publish(move |s| s.api.token_failed = Some((id, text.to_owned())));
                    return;
                }
                let record = ApiTokenRecord {
                    id: t.id,
                    name: t.name.trim().to_owned(),
                    preset: t.preset,
                    actor: t.actor,
                    hash: t.hash,
                    created_ms: nikgob_library::now_ms(),
                    last_used_ms: None,
                    revoked_ms: None,
                };
                // The dialog shows the secret once the token is in the view
                // (kept in the file), or this failure.
                let failed = match self.api_save(move |a| {
                    if a.tokens.iter().any(|x| x.id == record.id) {
                        return false;
                    }
                    a.tokens.push(record);
                    true
                }) {
                    Ok(true) => None,
                    Ok(false) => Some(activity_in(loc).token_exists),
                    Err(why) => Some(why),
                };
                if let Some(why) = failed {
                    self.publish(move |s| s.api.token_failed = Some((id, why.to_owned())));
                }
            }
            Command::ApiRevokeToken(id) => {
                let name = self.state.read().api.tokens.iter().find(|t| t.id == id).map(|t| t.name.clone());
                let Some(name) = name else { return };
                let at = nikgob_library::now_ms();
                let which = id.clone();
                let revoked = self.api_edit(move |a| match a.tokens.iter_mut().find(|t| t.id == which && t.revoked_ms.is_none()) {
                    Some(t) => {
                        t.revoked_ms = Some(at);
                        true
                    }
                    None => false,
                });
                if revoked {
                    let undo = self.undo_action(Command::ApiRestoreToken(id));
                    let s = activity_in(loc);
                    let text = format!("{} {} {}", s.token, fmt_quoted_in(loc, &name), s.revoked);
                    self.toast_info(text, Some(undo));
                }
            }
            Command::ApiRestoreToken(id) => {
                self.api_edit(move |a| match a.tokens.iter_mut().find(|t| t.id == id && t.revoked_ms.is_some()) {
                    Some(t) => {
                        t.revoked_ms = None;
                        true
                    }
                    None => false,
                });
            }
            Command::ApiSyncGuestTokens(incoming) => {
                if self.is_guest() || incoming.is_empty() {
                    return;
                }
                let would_change = {
                    let st = self.state.read();
                    guest_tokens_sync_would_change(&st.api, &incoming)
                };
                if !would_change {
                    return;
                }
                let at = nikgob_library::now_ms();
                // Only merge guest token records: never silently flip `enabled` or
                // upgrade `ApiAccess::Local` to `ApiAccess::Network`, which would
                // expose loopback-only Owner tokens on the LAN without consent.
                let _ = self.api_save(move |a| merge_synced_guest_tokens(a, incoming, at).0);
            }
            Command::ApiStatus { listening, error } => {
                self.publish(move |s| {
                    s.api.listening = listening;
                    s.api.error = error;
                });
            }
            Command::ApiTokensUsed(used) => {
                self.publish(move |s| {
                    for (id, at) in &used {
                        if let Some(t) = s.api.tokens.iter_mut().find(|t| &t.id == id) {
                            t.last_used_ms = t.last_used_ms.max(Some(*at));
                        }
                    }
                });
                self.api.used_unsaved = true;
            }
            Command::ApiRun { commands, ack, actor } => {
                self.api.actor = actor;
                self.api.in_run = true;
                self.api.skipped.clear();
                // As the window's: while the target is another device, the
                // player's commands go there.
                for c in commands {
                    self.user_command(c);
                }
                self.api.in_run = false;
                let skipped = std::mem::take(&mut self.api.skipped);
                if !skipped.is_empty() {
                    self.publish(move |s| {
                        s.api.skipped.push((ack, skipped));
                        let over = s.api.skipped.len().saturating_sub(API_SKIPS_KEPT);
                        s.api.skipped.drain(..over);
                    });
                }
                // A shuffle asked for a list the request did not make (it had
                // nothing to play) does not reach a later one.
                self.api.next_shuffle = None;
                self.api.actor = None;
                self.publish(move |s| s.api.synced = s.api.synced.max(ack));
            }
            Command::ApiShuffle(on) => self.api.next_shuffle = Some(on),
            Command::ApiShare { target, reply } => self.share_for_api(target, reply),
            Command::ApiReadTags { tracks, reply } => self.api_read_tags(tracks, reply),
            Command::ApiRetag { tracks, reply } => self.api_retag(tracks, reply),
            Command::ApiTrash { tracks, what } => {
                // Never for good: with the Trash off nothing is deleted (the
                // API refuses such a request before it gets here).
                if !self.state.read().prefs.use_trash {
                    log::warn!("api: {} tracks not deleted, the Trash is off", tracks.len());
                    self.api_skip("the Trash is off".to_owned());
                    return;
                }
                self.delete_tracks(tracks, &what);
            }
            Command::ApiSourceSearch { track, release, reply } => self.api_source_search(track, release, reply),
            Command::ApiConfirmDownload { lines, caller, commands } => {
                self.api.next_confirm += 1;
                let id = API_CONFIRM_ID | self.api.next_confirm;
                if self.api.confirms.len() >= API_CONFIRMS {
                    let old = self.api.confirms.remove(0);
                    let first = old.lines.first().map(|l| l.text_in(self.locale())).unwrap_or_default();
                    log::info!("api: the download «{first}» waited too long in «Подтверди», dropped");
                }
                self.api.confirms.push(ApiConfirm { id, lines, caller, commands });
                self.publish_api_confirms();
            }
            Command::ApiKnow(tracks) => self.streaming.learn(&tracks),
            Command::ApiCreatePlaylist { id, name, tracks } => self.api_create_playlist(id, &name, &tracks),
            Command::McpPairRequest(ask) => self.mcp_pair_request(ask),
            Command::ApproveMcpPair { id, scope } => self.mcp_pair_answer(&id, Some(scope)),
            Command::DenyMcpPair { id } => self.mcp_pair_answer(&id, None),
            Command::McpApprovalRequest(ask) => self.mcp_approval_request(ask),
            Command::ApproveMcpAction { id } => self.mcp_approval_answer(&id, true),
            Command::DenyMcpAction { id } => self.mcp_approval_answer(&id, false),
            other => log::warn!("api: not an API command {other:?}"),
        }
    }

    /// The AI clients waiting into the view (their dialog).
    fn publish_mcp_pairs(&mut self) {
        let list: Vec<PendingMcpClient> = self.api.mcp_pairs.iter().map(|a| a.client.clone()).collect();
        self.publish(move |s| s.mcp_pair = list);
    }

    /// The requests lapsed by `now_ms` answer `expired` and leave the dialog.
    fn mcp_pair_expire(&mut self, now_ms: i64) {
        let gone = mcp_take_expired(&mut self.api.mcp_pairs, now_ms);
        if gone.is_empty() {
            return;
        }
        for a in gone {
            log::info!("api: the MCP client «{}» was not answered in time", a.client.client_name);
            a.reply.send(Err("expired".to_owned()));
        }
        self.publish_mcp_pairs();
    }

    /// Denies and clears all waiting MCP pairing requests (e.g. when the API
    /// is turned off or the runtime shuts down).
    fn mcp_pair_deny_all(&mut self) {
        if self.api.mcp_pairs.is_empty() {
            return;
        }
        for a in std::mem::take(&mut self.api.mcp_pairs) {
            a.reply.send(Err("denied".to_owned()));
        }
        self.publish_mcp_pairs();
    }

    fn publish_mcp_approvals(&mut self) {
        let list: Vec<PendingMcpApproval> = self.api.mcp_approvals.iter().map(|a| a.approval.clone()).collect();
        self.publish(move |s| s.mcp_approvals = list);
    }

    fn mcp_approval_expire(&mut self, now_ms: i64) {
        let gone = mcp_approval_take_expired(&mut self.api.mcp_approvals, now_ms);
        if gone.is_empty() {
            return;
        }
        for a in gone {
            log::info!("api: destructive MCP action {} ({}) expired", a.approval.id, a.approval.action);
            a.reply.send(Err("expired".to_owned()));
        }
        self.publish_mcp_approvals();
    }

    fn mcp_approval_deny_all(&mut self) {
        if self.api.mcp_approvals.is_empty() {
            return;
        }
        for a in std::mem::take(&mut self.api.mcp_approvals) {
            a.reply.send(Err("denied".to_owned()));
        }
        self.publish_mcp_approvals();
    }

    fn mcp_approval_request(&mut self, ask: McpApprovalAsk) {
        let now = nikgob_library::now_ms();
        self.mcp_approval_expire(now);
        if self.is_guest() {
            ask.reply.send(Err("denied".to_owned()));
            return;
        }
        if let Err(why) = mcp_approval_admit(&self.api.mcp_approvals, &ask, now) {
            log::warn!("api: destructive MCP approval request refused: {why}");
            ask.reply.send(Err(if why == "expired" { "expired" } else { why }.to_owned()));
            return;
        }
        log::info!(
            "api: MCP client «{}» asks approval {} for {} ({} affected)",
            ask.approval.client_name,
            ask.approval.id,
            ask.approval.action,
            ask.approval.affected
        );
        self.api.mcp_approvals.push(ask);
        self.publish_mcp_approvals();
    }

    fn mcp_approval_answer(&mut self, id: &str, approved: bool) {
        let now = nikgob_library::now_ms();
        self.mcp_approval_expire(now);
        let Some(at) = self.api.mcp_approvals.iter().position(|a| a.approval.id == id) else { return };
        let ask = self.api.mcp_approvals.remove(at);
        self.publish_mcp_approvals();
        if approved {
            log::info!("api: destructive MCP action {} ({}) approved by user", ask.approval.id, ask.approval.action);
            ask.reply.send(Ok(serde_json::json!({ "approved": true, "id": ask.approval.id })));
        } else {
            log::info!("api: destructive MCP action {} ({}) denied by user", ask.approval.id, ask.approval.action);
            ask.reply.send(Err("denied".to_owned()));
        }
    }

    /// [`Command::McpPairRequest`]: the request waits for the user, or is
    /// refused at once.
    fn mcp_pair_request(&mut self, ask: McpPairAsk) {
        let now = nikgob_library::now_ms();
        self.mcp_pair_expire(now);
        if self.is_guest() {
            ask.reply.send(Err("denied".to_owned()));
            return;
        }
        if let Err(why) = mcp_admit(&self.api.mcp_pairs, &ask, now) {
            log::warn!("api: an MCP pairing request refused: {why}");
            ask.reply.send(Err(if why == "expired" { "expired" } else { "denied" }.to_owned()));
            return;
        }
        log::info!("api: the MCP client «{}» asks to connect", ask.client.client_name);
        self.api.mcp_pairs.push(ask);
        self.publish_mcp_pairs();
    }

    /// «Разрешить» (`Some(scope)`) or «Отклонить» (`None`) of request `id`:
    /// an approval keeps the token in settings.toml (it shows in «API и
    /// MCP», revocable there) and only then tells the waiting client.
    fn mcp_pair_answer(&mut self, id: &str, scope: Option<McpScope>) {
        let now = nikgob_library::now_ms();
        self.mcp_pair_expire(now);
        let Some(at) = self.api.mcp_pairs.iter().position(|a| a.client.id == id) else { return };
        let ask = self.api.mcp_pairs.remove(at);
        self.publish_mcp_pairs();
        let Some(scope) = scope else {
            log::info!("api: the MCP client «{}» denied", ask.client.client_name);
            ask.reply.send(Err("denied".to_owned()));
            return;
        };
        let loc = self.locale();
        let record = mcp_token_record(&ask, scope, now);
        let failed = match self.api_save(move |a| {
            if a.tokens.iter().any(|t| t.id == record.id || t.hash == record.hash) {
                return false;
            }
            a.tokens.push(record);
            true
        }) {
            Ok(true) => None,
            Ok(false) => Some(activity_in(loc).token_exists),
            Err(why) => Some(why),
        };
        match failed {
            None => {
                log::info!("api: the MCP client «{}» connected as {}", ask.client.client_name, scope.key());
                ask.reply.send(Ok(serde_json::json!({"scope": scope.key()})));
                let text = nikgob_core::i18n::screens::fmt_mcp_pair_connected_in(loc, &ask.client.client_name);
                self.toast_ok(text, None);
            }
            Some(why) => {
                ask.reply.send(Err(why.to_owned()));
                self.toast_err(why, None);
            }
        }
    }

    /// The API's cards into «Подтверди» (the other cards stay), in the UI's
    /// language of now.
    pub(crate) fn publish_api_confirms(&mut self) {
        let loc = self.locale();
        let cards: Vec<Confirm> = self.api.confirms.iter().map(|c| confirm_card(c.id, &c.lines, &c.caller, loc)).collect();
        self.publish(move |s| {
            s.downloads.confirm.retain(|c| c.id & API_CONFIRM_ID == 0);
            s.downloads.confirm.extend(cards);
        });
    }

    /// Something a command of an [`Command::ApiRun`] could not do: the API
    /// answers it instead of «done». Outside a run (the window's own
    /// commands) nothing is kept.
    pub(crate) fn api_skip(&mut self, why: String) {
        if self.api.in_run && self.api.skipped.len() < 50 {
            self.api.skipped.push(why);
        }
    }

    /// [`Command::ApiCreatePlaylist`]: the playlist under the API's id, as
    /// «Сохранить как плейлист» makes one.
    fn api_create_playlist(&mut self, id: nikgob_core::model::PlaylistId, name: &str, tracks: &[TrackId]) {
        let loc = self.locale();
        let before = self.library_tracks();
        let what = activity_in(loc).playlist_err;
        let Some(p) = self.log_err(what, self.lib.create_playlist_with_id(id, name)) else {
            self.api_skip(format!("playlist «{name}» not created"));
            return;
        };
        if !tracks.is_empty() {
            let _ = self.log_err(what, self.lib.playlist_add_many(p.id, tracks));
        }
        let s = activity_in(loc);
        let text = format!("{} {} {}", s.playlist, fmt_quoted_in(loc, name), s.saved);
        self.toast_ok(text, None);
        self.library_edited(before, Vec::new());
    }

    /// «Скачать» (`Some`) or «Не скачивать» (`None`) of an API card.
    pub(crate) fn api_confirm(&mut self, id: u64, option: Option<usize>) {
        let Some(at) = self.api.confirms.iter().position(|c| c.id == id) else { return };
        let c = self.api.confirms.remove(at);
        self.publish_api_confirms();
        if option.is_some() {
            log::info!("api: a download from «{}» goes, as confirmed", c.caller);
            for command in c.commands {
                self.command(command);
            }
        }
    }

    /// The download sources searched for a track or an album, nothing
    /// downloaded: the offers that match it, best first, to `reply`.
    fn api_source_search(&mut self, track: Option<TrackId>, release: Option<ReleaseId>, reply: ApiReply) {
        let mut item = WishlistItem::new(WishlistStatus::New, nikgob_library::now_ms());
        item.track_id = track;
        item.release_id = release;
        item.scope = if track.is_some() { WishlistScope::Track } else { WishlistScope::Album };
        let want = self.want_of(&item);
        let s = activity_in(self.locale());
        if want.artists.is_empty() || (want.title.is_none() && want.album.is_none()) {
            reply.send(Err(s.dont_know_what.to_owned()));
            return;
        }
        let sources = self.download_sources();
        if sources.is_empty() {
            reply.send(Err(s.no_download_sources.to_owned()));
            return;
        }
        let order: Vec<_> = self.state.read().prefs.source_order().iter().filter(|s| s.on).map(|s| s.key).collect();
        self.streaming.spawn_reporting(move |_| async move {
            let asks = sources.iter().map(|s| {
                let s = s.clone();
                let want = &want;
                async move {
                    let r = match tokio::time::timeout(SOURCE_SEARCH_TIMEOUT, s.search(want)).await {
                        Ok(r) => r,
                        Err(_) => Err(SourceError::Unreachable("no answer in time".into())),
                    };
                    (s.key(), r)
                }
            });
            let mut offers = Vec::new();
            let mut asked = Vec::new();
            let mut failed = Vec::new();
            for (key, r) in futures_util::future::join_all(asks).await {
                match r {
                    Ok(o) => {
                        asked.push(key.display_name());
                        offers.extend(o);
                    }
                    Err(SourceError::NotConfigured) => {}
                    Err(e) => failed.push(serde_json::json!({"source": key.display_name(), "error": e.to_string()})),
                }
            }
            let found = offers.len();
            let ranked = nikgob_sources::select::rank(offers, &want, &order);
            let list: Vec<serde_json::Value> = ranked
                .iter()
                .take(OFFERS_ANSWERED)
                .map(|r| {
                    let o = &r.offer;
                    serde_json::json!({
                        "source": o.source.display_name(),
                        "provider": o.provider,
                        "title": o.title,
                        "codec": o.format.as_ref().map(|f| f.codec.as_str()),
                        "bitrate_kbps": o.format.as_ref().and_then(|f| f.bitrate_kbps),
                        "lossless": o.lossless(),
                        "size_bytes": o.size_bytes,
                        "seeders": o.seeders,
                        "sure": r.verdict.sure,
                        "score": (r.verdict.score * 100.0).round() / 100.0,
                    })
                })
                .collect();
            reply.send(Ok(serde_json::json!({
                "wanted": {"artists": want.artists, "title": want.title, "album": want.album},
                "asked": asked,
                "failed": failed,
                "found": found,
                "matching": ranked.len(),
                "offers": list,
            })));
        });
    }

    /// The loop's tick: revoked tokens whose «Отменить» is gone go for
    /// good; the tokens' last uses are written now and then.
    pub(crate) fn api_tick(&mut self) {
        let now = nikgob_library::now_ms();
        self.mcp_pair_expire(now);
        self.mcp_approval_expire(now);
        let due_revoked: Option<Vec<(String, bool)>> = if self.api.revoked_deadlines.is_empty() {
            None
        } else {
            let st = self.state.read();
            let undo_up = |id: &str| {
                st.toasts.iter().any(|toast| {
                    matches!(&toast.action, Some((_, Command::ApiRestoreToken(tid))) if tid == id)
                })
            };
            if has_due_token_purge(&self.api.revoked_deadlines, now, undo_up) {
                Some(
                    st.api
                        .tokens
                        .iter()
                        .filter(|t| t.revoked)
                        .map(|t| (t.id.clone(), undo_up(&t.id)))
                        .collect(),
                )
            } else {
                None
            }
        };
        if let Some(revoked) = due_revoked
            && !revoked.is_empty()
        {
            self.api_edit(move |a| {
                let gone = purgeable(&a.tokens, now, |id| revoked.iter().any(|(r, up)| r == id && *up));
                // A token revoked in the file but not in the view (another
                // run) waits for the next start.
                let gone: Vec<String> = gone.into_iter().filter(|id| revoked.iter().any(|(r, _)| r == id)).collect();
                a.tokens.retain(|t| !gone.contains(&t.id));
                !gone.is_empty()
            });
        }
        if self.api.used_unsaved && self.api.used_saved_at.is_none_or(|t| t.elapsed() >= USED_SAVE_EVERY) {
            // Tried once per period, whatever comes of it.
            self.api.used_saved_at = Some(Instant::now());
            self.api_edit(|_| true);
        }
    }

    /// At the end: the tokens' last uses not written yet; the AI clients
    /// still waiting hear `denied`.
    pub(crate) fn api_flush(&mut self) {
        self.mcp_pair_deny_all();
        self.mcp_approval_deny_all();
        if self.api.used_unsaved {
            self.api_edit(|_| true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, revoked_ms: Option<i64>) -> ApiTokenRecord {
        ApiTokenRecord {
            id: id.into(),
            name: id.into(),
            preset: Default::default(),
            actor: Default::default(),
            hash: "00".repeat(32),
            created_ms: 0,
            last_used_ms: None,
            revoked_ms,
        }
    }

    /// A revoked token goes only once its «Отменить» is gone and a few
    /// seconds have passed; a live one never.
    #[test]
    fn a_revoked_token_goes_when_its_undo_is_gone() {
        let tokens = [record("live", None), record("fresh", Some(9_000)), record("old", Some(1_000)), record("undo", Some(1_000))];
        let gone = purgeable(&tokens, 10_000, |id| id == "undo");
        assert_eq!(gone, vec!["old".to_owned()]);
        assert!(purgeable(&tokens, 10_000, |_| true).is_empty());
        assert_eq!(purgeable(&tokens, 20_000, |_| false), vec!["fresh".to_owned(), "old".to_owned(), "undo".to_owned()]);
    }

    /// A device error is the heard device's unless a switch waits; any
    /// sound playing clears it.
    #[test]
    fn the_sound_comes_out_or_not() {
        let err = PlaybackEvent::DeviceError { generation: 1, message: "busy".into() };
        assert_eq!(audio_news(&err, false), Some(false));
        assert_eq!(audio_news(&err, true), None, "the switch's device failed, the heard one plays on");
        assert_eq!(audio_news(&PlaybackEvent::Started { id: 3 }, false), Some(true));
        assert_eq!(audio_news(&PlaybackEvent::Resumed, false), Some(true));
        assert_eq!(audio_news(&PlaybackEvent::DeviceReady { generation: 2 }, true), Some(true));
        assert_eq!(audio_news(&PlaybackEvent::Paused, false), None);
    }

    #[test]
    fn the_view_has_no_secret_and_keeps_the_report() {
        let api = ApiSettings { enabled: true, tokens: vec![record("a", Some(5))], ..ApiSettings::default() };
        let mut view = ApiView { listening: Some("127.0.0.1:47210".into()), synced: 7, ..ApiView::default() };
        apply(&mut view, &api, &[], true);
        assert!(view.enabled && view.configurable);
        assert_eq!(view.listening.as_deref(), Some("127.0.0.1:47210"));
        assert_eq!(view.synced, 7);
        assert!(view.tokens[0].revoked);
        assert!(view.pending_token_ids.is_empty());
        assert_eq!(view.live_tokens().count(), 0);
    }

    #[test]
    fn pending_tv_tokens_expose_local_auth_without_mutating_settings_or_dedupe() {
        let mut api = ApiSettings {
            enabled: true,
            tokens: vec![guest_record("live_tv", "LG webOS TV", 100, None)],
            ..ApiSettings::default()
        };
        let pending = ApiTokenView {
            id: "pending_tv".into(),
            name: "LG webOS TV".into(),
            preset: nikgob_core::settings::ApiPreset::Full,
            actor: ApiActor::Guest,
            created_ms: 500,
            last_used_ms: None,
            revoked: false,
            hash: "bb".repeat(32),
        };
        let mut view = ApiView::default();
        apply(&mut view, &api, std::slice::from_ref(&pending), true);
        assert_eq!(view.pending_token_ids, vec!["pending_tv"]);
        assert_eq!(view.live_tokens().count(), 2, "local HTTP auth accepts both live and in-flight token");
        assert!(!dedupe_guest_tokens(&mut api.tokens, 600), "pending token is not in settings.toml and cannot supersede live_tv");
        assert_eq!(api.tokens.len(), 1);
        assert_eq!(api.tokens[0].id, "live_tv");
        assert!(api.tokens[0].revoked_ms.is_none());

        // On failure or stale tv_pair_gen, clearing pending restores view cleanly.
        apply(&mut view, &api, &[], true);
        assert!(view.pending_token_ids.is_empty());
        assert_eq!(view.tokens.len(), 1);
        assert_eq!(view.tokens[0].id, "live_tv");
        assert!(!view.tokens[0].revoked);
    }

    /// A download of the API waits as a yes-or-no card of its own bit, its
    /// lines shown, «Скачать» and «Не скачивать»; the same data in English
    /// makes the English card.
    #[test]
    fn an_api_download_card() {
        let lines = [ApiConfirmLine::Named("A — B".into()), ApiConfirmLine::Named("C — D".into())];
        let c = confirm_card(API_CONFIRM_ID | 3, &lines, "Claude", Locale::Ru);
        assert_eq!(c.id & API_CONFIRM_ID, API_CONFIRM_ID);
        for other in [1u64 << 44, 1 << 45, 1 << 47, 1 << 48] {
            assert_eq!(c.id & other, 0, "no other part's bit");
        }
        assert!(c.yes_no && c.answerable());
        assert_eq!(c.options.len(), 2);
        assert_eq!((c.accept_label.as_str(), c.skip_label.as_str()), ("Скачать", "Не скачивать"));
        assert_eq!(c.title, "A — B и ещё 1");
        assert_eq!(c.origin, "Запрос «Claude»");
        let en = confirm_card(API_CONFIRM_ID | 3, &lines, "Claude", Locale::En);
        assert_eq!(en.title, "A — B and 1 more");
        assert_eq!(en.origin, "Request from “Claude”");
        assert_eq!((en.accept_label.as_str(), en.skip_label.as_str()), ("Download", "Don't download"));
        assert_eq!(en.options[1].label, "C — D");
    }

    fn guest_record(id: &str, name: &str, created_ms: i64, revoked_ms: Option<i64>) -> ApiTokenRecord {
        ApiTokenRecord {
            id: id.into(),
            name: name.into(),
            preset: nikgob_core::settings::ApiPreset::Full,
            actor: ApiActor::Guest,
            hash: "aa".repeat(32),
            created_ms,
            last_used_ms: None,
            revoked_ms,
        }
    }

    #[test]
    fn dedupe_guest_tokens_keeps_newest_per_device_name_and_preserves_others() {
        let mut tokens = vec![
            guest_record("old1", "LG webOS TV", 100, None),
            guest_record("newest", "lg webos tv ", 300, None),
            guest_record("old2", "LG webOS TV", 200, None),
            guest_record("bed", "Bedroom TV", 150, None),
            record("owner1", None),
            record("owner2", None),
        ];
        tokens[4].name = "LG webOS TV".into();
        tokens[5].name = "LG webOS TV".into();

        assert!(dedupe_guest_tokens(&mut tokens, 999));
        let active_guests: Vec<&str> = tokens
            .iter()
            .filter(|t| t.actor == ApiActor::Guest && t.revoked_ms.is_none())
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(active_guests, vec!["newest", "bed"]);
        assert_eq!(tokens[0].revoked_ms, Some(999));
        assert_eq!(tokens[2].revoked_ms, Some(999));
        assert!(tokens[4].revoked_ms.is_none() && tokens[5].revoked_ms.is_none(), "non-guest tokens untouched");
        assert!(!dedupe_guest_tokens(&mut tokens, 1000), "idempotent on second pass");
    }

    #[test]
    fn synced_guest_tokens_converge_to_single_winner_and_tombstone_zombies() {
        let hash = nikgob_core::api_token::hash("nk_test_secret_123456");
        let make_synced = |id: &str, name: &str, created_ms: i64, revoked: bool| nikgob_view::SyncedGuestToken {
            id: id.into(),
            name: name.into(),
            hash: hash.clone(),
            preset: nikgob_core::settings::ApiPreset::Full,
            created_ms,
            revoked,
        };

        // Peer A starts with older local token, receives newer token from Peer B.
        let mut peer_a = ApiSettings {
            tokens: vec![guest_record("tok_old", "LG webOS TV", 100, None)],
            ..ApiSettings::default()
        };
        let (changed, added_live) = merge_synced_guest_tokens(&mut peer_a, vec![make_synced("tok_new", "LG webOS TV", 200, false)], 500);
        assert!(changed && added_live);
        let live_a: Vec<&str> = peer_a.tokens.iter().filter(|t| t.revoked_ms.is_none()).map(|t| t.id.as_str()).collect();
        assert_eq!(live_a, vec!["tok_new"]);
        assert_eq!(peer_a.tokens.iter().find(|t| t.id == "tok_old").unwrap().revoked_ms, Some(500));

        // Peer B starts with newer token (old one was already purged), then receives
        // a lagging zombie from Peer C: zombie is tombstoned immediately, never activated.
        let mut peer_b = ApiSettings {
            tokens: vec![guest_record("tok_new", "LG webOS TV", 200, None)],
            ..ApiSettings::default()
        };
        let (changed, added_live) = merge_synced_guest_tokens(&mut peer_b, vec![make_synced("tok_zombie", "LG webOS TV", 50, false)], 600);
        assert!(changed);
        assert!(!added_live, "superseded zombie must not count as a new live token");
        let live_b: Vec<&str> = peer_b.tokens.iter().filter(|t| t.revoked_ms.is_none()).map(|t| t.id.as_str()).collect();
        assert_eq!(live_b, vec!["tok_new"]);
        assert_eq!(peer_b.tokens.iter().find(|t| t.id == "tok_zombie").unwrap().revoked_ms, Some(600));

        // Unknown-id revoked tombstone from Peer A must be persisted on Peer C so a
        // later live gossip from a lagging offline Peer D cannot resurrect it.
        let mut peer_c = ApiSettings::default();
        let (changed, added_live) = merge_synced_guest_tokens(&mut peer_c, vec![make_synced("tok_revoked", "LG webOS TV", 300, true)], 700);
        assert!(changed && !added_live);
        assert_eq!(peer_c.tokens.iter().find(|t| t.id == "tok_revoked").unwrap().revoked_ms, Some(700));
        let (changed2, added_live2) = merge_synced_guest_tokens(&mut peer_c, vec![make_synced("tok_revoked", "LG webOS TV", 300, false)], 800);
        assert!(!changed2 && !added_live2);
        assert!(peer_c.tokens.iter().find(|t| t.id == "tok_revoked").unwrap().revoked_ms.is_some());
    }

    #[test]
    fn tombstone_cap_evicts_oldest_revocations_and_retains_freshly_revoked_older_token() {
        let hash = nikgob_core::api_token::hash("nk_tombstone_test_secret");
        let make_synced = |id: &str, name: &str, created_ms: i64, revoked: bool| nikgob_view::SyncedGuestToken {
            id: id.into(),
            name: name.into(),
            hash: hash.clone(),
            preset: nikgob_core::settings::ApiPreset::Full,
            created_ms,
            revoked,
        };

        let mut api = ApiSettings::default();
        for i in 0..MAX_GUEST_TOMBSTONES {
            api.tokens.push(guest_record(
                &format!("tomb_{i:03}"),
                &format!("Old TV {i}"),
                5_000 + i as i64,
                Some(100 + i as i64),
            ));
        }
        // Long-lived older token created at t=1, revoked freshly at t=9999.
        api.tokens.push(guest_record("old_tv", "Living Room TV", 1, None));

        let (changed, added_live) = merge_synced_guest_tokens(
            &mut api,
            vec![make_synced("old_tv", "Living Room TV", 1, true)],
            9_999,
        );
        assert!(changed && !added_live);
        let tomb_count = api.tokens.iter().filter(|t| t.actor == ApiActor::Guest && t.revoked_ms.is_some()).count();
        assert_eq!(tomb_count, MAX_GUEST_TOMBSTONES);
        assert_eq!(
            api.tokens.iter().find(|t| t.id == "old_tv").and_then(|t| t.revoked_ms),
            Some(9_999),
            "freshly revoked older token must not be immediately evicted"
        );
        assert!(
            !api.tokens.iter().any(|t| t.id == "tomb_000"),
            "oldest revocation (revoked_ms=100) must be evicted first"
        );

        // Unknown-id incoming tombstone for another older token at t=10_000 evicts tomb_001.
        let (changed2, added_live2) = merge_synced_guest_tokens(
            &mut api,
            vec![make_synced("older_unknown", "Den TV", 2, true)],
            10_000,
        );
        assert!(changed2 && !added_live2);
        assert_eq!(
            api.tokens.iter().find(|t| t.id == "older_unknown").and_then(|t| t.revoked_ms),
            Some(10_000)
        );
        assert_eq!(
            api.tokens.iter().find(|t| t.id == "old_tv").and_then(|t| t.revoked_ms),
            Some(9_999)
        );
        assert!(!api.tokens.iter().any(|t| t.id == "tomb_001"));
    }

    #[test]
    fn active_synced_guest_tokens_are_capped_deterministically() {
        let hash = nikgob_core::api_token::hash("nk_cap_test_secret_123");
        let incoming: Vec<nikgob_view::SyncedGuestToken> = (0..(MAX_ACTIVE_SYNCED_GUEST_TOKENS + 6))
            .map(|i| nikgob_view::SyncedGuestToken {
                id: format!("tv_{i:02}"),
                name: format!("TV {i:02}"),
                hash: hash.clone(),
                preset: nikgob_core::settings::ApiPreset::Full,
                created_ms: 1_000 + i as i64,
                revoked: false,
            })
            .collect();
        let mut api = ApiSettings::default();
        let (changed, _) = merge_synced_guest_tokens(&mut api, incoming, 50_000);
        assert!(changed);
        let live: Vec<&str> = api
            .tokens
            .iter()
            .filter(|t| t.actor == ApiActor::Guest && t.revoked_ms.is_none())
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(live.len(), MAX_ACTIVE_SYNCED_GUEST_TOKENS);
        assert!(!live.contains(&"tv_00"), "oldest synced guest tokens must be tombstoned past cap");
        assert!(live.contains(&"tv_21"), "newest synced guest tokens must be kept");
    }

    fn mcp_ask(id: &str, name: &str, expires_unix_ms: i64) -> McpPairAsk {
        McpPairAsk {
            client: PendingMcpClient {
                id: id.into(),
                client_name: name.into(),
                requested: McpScope::Owner,
                source: "127.0.0.1".into(),
                expires_unix_ms,
            },
            token_id: format!("tok_{id}"),
            token_hash: nikgob_core::api_token::hash(&format!("nk_{id}")),
            reply: ApiReply::new(|_| {}),
        }
    }

    /// A pairing request waits only when it is well formed, fresh, new and
    /// there is room; the queue holds at most four.
    #[test]
    fn mcp_requests_are_admitted_within_bounds() {
        let now = 1_000;
        let mut waiting = Vec::new();
        for i in 0..MCP_PAIRS_MAX {
            let a = mcp_ask(&format!("r{i}"), "Claude Desktop", now + 60_000);
            assert_eq!(mcp_admit(&waiting, &a, now), Ok(()));
            waiting.push(a);
        }
        assert_eq!(mcp_admit(&waiting, &mcp_ask("r9", "Claude Desktop", now + 60_000), now), Err("busy"));
        waiting.pop();
        assert_eq!(mcp_admit(&waiting, &mcp_ask("r0", "Claude Desktop", now + 60_000), now), Err("duplicate"));
        assert_eq!(mcp_admit(&waiting, &mcp_ask("r8", "Claude Desktop", now), now), Err("expired"));
        assert_eq!(mcp_admit(&waiting, &mcp_ask("r8", "  ", now + 1), now), Err("malformed"));
        assert_eq!(mcp_admit(&waiting, &mcp_ask("r8", "bad\u{202E}name", now + 1), now), Err("malformed"), "unsanitized names never reach the dialog");
        let mut bad_hash = mcp_ask("r8", "Claude", now + 1);
        bad_hash.token_hash = "zz".into();
        assert_eq!(mcp_admit(&waiting, &bad_hash, now), Err("malformed"));
    }

    /// Lapsed requests leave in one go; the rest keep their order.
    #[test]
    fn mcp_requests_expire_in_order() {
        let mut waiting = vec![mcp_ask("a", "A", 100), mcp_ask("b", "B", 300), mcp_ask("c", "C", 200), mcp_ask("d", "D", 400)];
        let gone: Vec<String> = mcp_take_expired(&mut waiting, 200).into_iter().map(|a| a.client.id).collect();
        assert_eq!(gone, ["a", "c"]);
        let left: Vec<&str> = waiting.iter().map(|a| a.client.id.as_str()).collect();
        assert_eq!(left, ["b", "d"]);
        assert!(mcp_take_expired(&mut waiting, 250).is_empty());
    }

    /// The token kept on approval carries the scope the user picked, not
    /// the one the client asked for, under an `MCP:` name.
    #[test]
    fn an_approved_mcp_client_is_a_named_scoped_token() {
        let ask = mcp_ask("r1", "Claude Desktop", 5_000);
        let owner = mcp_token_record(&ask, McpScope::Owner, 42);
        assert_eq!(owner.name, "MCP: Claude Desktop");
        assert_eq!((owner.preset, owner.actor), (nikgob_core::settings::ApiPreset::Full, ApiActor::Agent));
        assert_eq!((owner.id.as_str(), owner.created_ms, owner.revoked_ms), ("tok_r1", 42, None));
        assert!(nikgob_core::api_token::matches("nk_r1", &owner.hash));
        let guest = mcp_token_record(&ask, McpScope::Guest, 42);
        assert_eq!((guest.preset, guest.actor), (nikgob_core::settings::ApiPreset::Control, ApiActor::Guest));
        let mut view = ApiView::default();
        apply(&mut view, &ApiSettings { tokens: vec![owner], ..ApiSettings::default() }, &[], true);
        assert_eq!(view.live_tokens().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["MCP: Claude Desktop"], "listed with the other tokens");
    }

    #[test]
    fn synced_guest_tokens_ignore_and_preserve_localhost_mcp_guest_tokens() {
        let hash = nikgob_core::api_token::hash("nk_mcp_guest_test_123");
        let mut api = ApiSettings {
            tokens: vec![
                guest_record("mcp_local", "MCP: Claude Desktop", 10, None),
                guest_record("tv_old", "Living Room TV", 50, None),
            ],
            ..ApiSettings::default()
        };
        let incoming = vec![
            nikgob_view::SyncedGuestToken {
                id: "mcp_remote".into(),
                name: "MCP: Cursor".into(),
                hash: hash.clone(),
                preset: nikgob_core::settings::ApiPreset::Control,
                created_ms: 200,
                revoked: false,
            },
            nikgob_view::SyncedGuestToken {
                id: "mcp_local".into(),
                name: "MCP: Claude Desktop".into(),
                hash,
                preset: nikgob_core::settings::ApiPreset::Control,
                created_ms: 10,
                revoked: true,
            },
        ];
        let (changed, added_live) = merge_synced_guest_tokens(&mut api, incoming, 500);
        assert!(!changed && !added_live);
        assert!(!api.tokens.iter().any(|t| t.id == "mcp_remote"));
        assert!(api.tokens.iter().find(|t| t.id == "mcp_local").unwrap().revoked_ms.is_none());
    }

    #[test]
    fn api_tick_skips_disk_reads_until_revoked_deadline_and_sync_skips_noops() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.toml");
        let now = nikgob_library::now_ms();
        let hash = nikgob_core::api_token::hash("nk_tv_tombstone_secret");

        let mut settings = Settings::default();
        settings.api.tokens.push(ApiTokenRecord {
            id: "tv_revoked".into(),
            name: "LG webOS TV".into(),
            preset: nikgob_core::settings::ApiPreset::Full,
            actor: ApiActor::Guest,
            hash: hash.clone(),
            created_ms: now - 10_000,
            last_used_ms: None,
            revoked_ms: Some(now - 1_000),
        });
        settings.save(&settings_path).unwrap();

        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut worker = Worker::new(
            crate::RuntimeConfig {
                library: nikgob_library::Library::open_in_memory().unwrap(),
                streams: Vec::new(),
                library_dir: dir.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: Some(settings_path.clone()),
                import: None,
            },
            Box::new(crate::NullPlayback),
            std::sync::Arc::new(parking_lot::RwLock::new(nikgob_view::ViewState::default())),
            std::sync::Arc::new(|| {}),
            tx,
        );
        worker.api_load();
        assert_eq!(worker.api.revoked_deadlines.len(), 1);
        assert!(
            !has_due_token_purge(&worker.api.revoked_deadlines, now, |_| false),
            "30-day Guest TV tombstone is not due yet"
        );

        // Corrupt settings.toml on disk: any unnecessary synchronous Settings::load
        // from `api_tick()` or a no-op `ApiSyncGuestTokens` would log an error and
        // push an error toast into ViewState.
        std::fs::write(&settings_path, b"not = [valid toml").unwrap();

        worker.api_tick();
        assert!(
            worker.state.read().toasts.is_empty(),
            "api_tick must not read settings.toml while tombstones have not reached purge deadline"
        );

        // Same already-known revoked Guest TV token from Mesh gossip: must skip disk I/O.
        let noop_gossip = vec![nikgob_view::SyncedGuestToken {
            id: "tv_revoked".into(),
            name: "LG webOS TV".into(),
            hash: hash.clone(),
            preset: nikgob_core::settings::ApiPreset::Full,
            created_ms: now - 10_000,
            revoked: true,
        }];
        assert!(!guest_tokens_sync_would_change(&worker.state.read().api, &noop_gossip));
        worker.api_command(Command::ApiSyncGuestTokens(noop_gossip));
        assert!(
            worker.state.read().toasts.is_empty(),
            "no-op ApiSyncGuestTokens must not touch settings.toml"
        );

        // Restore valid settings.toml with an active token, revoke it (which
        // pops an undo toast), and verify `api_tick()` skips disk reads while
        // the undo toast is still visible — then purges once the toast closes
        // and the deadline has elapsed.
        let mut settings2 = Settings::default();
        settings2.api.tokens.push(ApiTokenRecord {
            id: "owner_old".into(),
            name: "CLI".into(),
            preset: nikgob_core::settings::ApiPreset::Full,
            actor: ApiActor::Owner,
            hash,
            created_ms: now - REVOKED_KEPT_MS - 20_000,
            last_used_ms: None,
            revoked_ms: None,
        });
        settings2.save(&settings_path).unwrap();
        worker.api_load();
        worker.api_command(Command::ApiRevokeToken("owner_old".into()));
        assert_eq!(worker.state.read().toasts.len(), 1, "undo toast visible");

        // Even with the deadline elapsed, an active undo toast suppresses disk I/O.
        worker.api.revoked_deadlines = vec![("owner_old".into(), now - 1)];
        std::fs::write(&settings_path, b"not = [valid toml").unwrap();
        worker.api_tick();
        assert_eq!(
            worker.state.read().toasts.len(),
            1,
            "api_tick must not touch settings.toml while undo toast is still up"
        );

        // Once the undo toast is dismissed and the token's revoked_ms is past
        // REVOKED_KEPT_MS, api_tick purges it from settings.toml.
        settings2.api.tokens[0].revoked_ms = Some(now - REVOKED_KEPT_MS - 1_000);
        settings2.save(&settings_path).unwrap();
        worker.publish(|s| s.toasts.clear());
        worker.api_tick();
        let reloaded = Settings::load(&settings_path).unwrap();
        assert!(
            !reloaded.api.tokens.iter().any(|t| t.id == "owner_old"),
            "expired revoked token must be purged once undo toast closes and deadline elapses"
        );
        assert!(worker.api.revoked_deadlines.is_empty());
    }
}
