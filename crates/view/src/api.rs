//! The local REST API as the settings show it («Межсеть → API и MCP»):
//! its switch, who may reach it, its port, the tokens, and whether the
//! server really listens.

pub use nikgob_core::settings::{API_PORT, ApiAccess, ApiActor, ApiPreset};

use nikgob_core::i18n::Locale;

/// One line of an API download request's card, as data: the card is drawn
/// in the app's UI language when it is published, so a language change
/// reaches a card that already waits in «Подтверди».
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiConfirmLine {
    /// `artist — title`, no count.
    Named(String),
    /// `artist — title (N tracks)`.
    NamedCount { head: String, tracks: usize },
    /// `N tracks from the services`.
    FromServices(usize),
    /// `Album <id>`.
    Album(String),
}

impl ApiConfirmLine {
    /// The line in `loc`.
    pub fn text_in(&self, loc: Locale) -> String {
        match self {
            Self::Named(head) => head.clone(),
            Self::NamedCount { head, tracks } => {
                format!("{head} ({})", nikgob_core::i18n::tracks_count_in(loc, *tracks as u64))
            }
            Self::FromServices(n) => nikgob_core::i18n::activity::fmt_tracks_from_services_in(loc, *n),
            Self::Album(id) => nikgob_core::i18n::activity::fmt_api_album_in(loc, id),
        }
    }
}

/// `[api]` of settings.toml as the runtime keeps it, and what the server
/// reported.
#[derive(Clone, Debug, PartialEq)]
pub struct ApiView {
    pub enabled: bool,
    pub access: ApiAccess,
    /// The address set in settings.toml (`192.168.0.157`); empty: by
    /// [`Self::access`].
    pub address: String,
    pub port: u16,
    pub tokens: Vec<ApiTokenView>,
    /// The server listens on this `ip:port` (it said so).
    pub listening: Option<String>,
    /// Why it does not listen while on (a port taken, an address the
    /// computer does not have), in words.
    pub error: Option<String>,
    /// The settings can be saved (there is a settings.toml).
    pub configurable: bool,
    /// The last [`crate::Command::ApiRun`] the runtime got through: the
    /// API waits for its own to answer with the state its commands made.
    pub synced: u64,
    /// What the last few [`crate::Command::ApiRun`]s could not do, by their
    /// `ack` (a service track no longer known, a file outside the library):
    /// the API answers an error instead of «done».
    pub skipped: Vec<(u64, Vec<String>)>,
    /// A token the dialog sent that was not kept (its id, why): the dialog
    /// shows the error instead of the secret.
    pub token_failed: Option<(String, String)>,
    /// Newly minted Guest TV token ids whose relay approval is still in flight:
    /// accepted by the local API if the TV connects right away, but withheld
    /// from Mesh gossip until relay approval succeeds.
    pub pending_token_ids: Vec<String>,
}

impl Default for ApiView {
    fn default() -> Self {
        Self {
            enabled: false,
            access: ApiAccess::Local,
            address: String::new(),
            port: API_PORT,
            tokens: Vec::new(),
            listening: None,
            error: None,
            configurable: false,
            synced: 0,
            skipped: Vec::new(),
            token_failed: None,
            pending_token_ids: Vec::new(),
        }
    }
}

impl ApiView {
    /// The address the server listens on: the explicit one, else by
    /// [`Self::access`].
    pub fn bind_ip(&self) -> String {
        let explicit = self.address.trim();
        if !explicit.is_empty() {
            return explicit.to_owned();
        }
        match self.access {
            ApiAccess::Local => "127.0.0.1".to_owned(),
            ApiAccess::Network => "0.0.0.0".to_owned(),
        }
    }

    /// Only this computer can reach it.
    pub fn local_only(&self) -> bool {
        let ip = self.bind_ip();
        ip == "127.0.0.1" || ip == "::1" || ip.eq_ignore_ascii_case("localhost")
    }

    /// The tokens that work (not revoked), oldest first.
    pub fn live_tokens(&self) -> impl Iterator<Item = &ApiTokenView> {
        self.tokens.iter().filter(|t| !t.revoked)
    }
}

/// One token as the settings list it. The hash is there for the API
/// server; the secret is nowhere.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiTokenView {
    pub id: String,
    pub name: String,
    pub preset: ApiPreset,
    pub actor: ApiActor,
    pub created_ms: i64,
    pub last_used_ms: Option<i64>,
    /// Revoked, its «Отменить» still up: every request with it is refused.
    pub revoked: bool,
    /// Hex BLAKE3 of the secret.
    pub hash: String,
}

impl std::fmt::Debug for ApiTokenView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiTokenView")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("preset", &self.preset)
            .field("actor", &self.actor)
            .field("created_ms", &self.created_ms)
            .field("last_used_ms", &self.last_used_ms)
            .field("revoked", &self.revoked)
            .finish_non_exhaustive()
    }
}

/// A paired Guest TV token gossiped across the owner's Mesh ring (hash only —
/// never the plaintext secret) so any device in the ring (Pi, PC, Phone)
/// accepts the same TV token and shows the TV in its Devices list.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SyncedGuestToken {
    pub id: String,
    pub name: String,
    pub hash: String,
    pub preset: ApiPreset,
    pub created_ms: i64,
    #[serde(default)]
    pub revoked: bool,
}

/// A token the settings made: the secret stays with the dialog that shows
/// it once, the runtime keeps this.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiNewToken {
    pub id: String,
    pub name: String,
    pub preset: ApiPreset,
    pub actor: ApiActor,
    /// Hex BLAKE3 of the secret ([`nikgob_core::api_token::hash`]).
    pub hash: String,
}

impl std::fmt::Debug for ApiNewToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiNewToken")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("preset", &self.preset)
            .field("actor", &self.actor)
            .finish_non_exhaustive()
    }
}

impl ApiNewToken {
    /// A new token named `name`: its secret (shown once) and what the
    /// runtime keeps. `None` when the system gives no randomness.
    pub fn make(name: &str, preset: ApiPreset, actor: ApiActor) -> Option<(String, Self)> {
        let secret = nikgob_core::api_token::generate()?;
        let id = nikgob_core::api_token::new_id()?;
        let hash = nikgob_core::api_token::hash(&secret);
        Some((secret, Self { id, name: name.trim().to_owned(), preset, actor, hash }))
    }
}

/// «Управление», «Полный», «Только чтение» in `loc`.
pub const fn preset_label_in(p: ApiPreset, loc: nikgob_core::i18n::Locale) -> &'static str {
    let v = nikgob_core::i18n::view_in(loc);
    match p {
        ApiPreset::Control => v.api_preset_control,
        ApiPreset::Full => v.api_preset_full,
        ApiPreset::Read => v.api_preset_read,
    }
}

/// The preset's name in the active process locale.
pub fn preset_label(p: ApiPreset) -> &'static str {
    preset_label_in(p, nikgob_core::i18n::locale())
}

/// «Я», «Ассистент», «Агент», «Гость» in `loc`.
pub const fn actor_label_in(a: ApiActor, loc: nikgob_core::i18n::Locale) -> &'static str {
    let v = nikgob_core::i18n::view_in(loc);
    match a {
        ApiActor::Owner => v.api_actor_owner,
        ApiActor::Assistant => v.api_actor_assistant,
        ApiActor::Agent => v.api_actor_agent,
        ApiActor::Guest => v.api_actor_guest,
    }
}

/// The actor's name in the active process locale.
pub fn actor_label(a: ApiActor) -> &'static str {
    actor_label_in(a, nikgob_core::i18n::locale())
}

/// Where the runtime answers an API request that waits for work of its
/// own (a lookup on the services, a read of files): called once, from
/// whatever thread the work ends on, with JSON or the error in words.
#[derive(Clone)]
pub struct ApiReply(std::sync::Arc<dyn Fn(Result<serde_json::Value, String>) + Send + Sync>);

impl ApiReply {
    pub fn new(f: impl Fn(Result<serde_json::Value, String>) + Send + Sync + 'static) -> Self {
        Self(std::sync::Arc::new(f))
    }

    pub fn send(&self, answer: Result<serde_json::Value, String>) {
        (self.0)(answer);
    }
}

impl std::fmt::Debug for ApiReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiReply")
    }
}

impl PartialEq for ApiReply {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

/// What an AI client paired from this computer (`POST /v1/mcp/pair`) may
/// do, as the approval dialog offers it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum McpScope {
    /// The whole library and the player: an agent with «Полный» (library edits,
    /// likes, playlists, downloads, and user-approved destructive actions).
    Owner,
    /// Read library, stats, search, and control playback/queue/output as an
    /// Agent, with zero library, playlist, download, or destructive mutations.
    Control,
    /// The catalog and the player only: no stats, likes, downloads or
    /// settings (a guest token).
    #[default]
    Guest,
}

impl McpScope {
    pub const ALL: [Self; 3] = [Self::Owner, Self::Control, Self::Guest];

    /// `owner`, `control`, or `guest`, as the pairing API spells it.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Control => "control",
            Self::Guest => "guest",
        }
    }

    /// The scope of [`Self::key`] (case and spaces aside; `"full"` is an alias
    /// for [`Self::Owner`]).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("full") {
            return Some(Self::Owner);
        }
        Self::ALL.into_iter().find(|v| v.key().eq_ignore_ascii_case(s))
    }

    /// The preset and actor of the token an approval mints.
    pub const fn grant(self) -> (ApiPreset, ApiActor) {
        match self {
            Self::Owner => (ApiPreset::Full, ApiActor::Agent),
            Self::Control => (ApiPreset::Control, ApiActor::Agent),
            Self::Guest => (ApiPreset::Control, ApiActor::Guest),
        }
    }
}

/// The name of a token minted by MCP pairing starts with this, so the
/// settings' token list shows where it came from.
pub const MCP_TOKEN_PREFIX: &str = "MCP: ";

/// The longest client name a pairing request may carry (in characters).
pub const MCP_CLIENT_NAME_MAX: usize = 64;

/// The token name of a paired client (`MCP: Claude Desktop`).
pub fn mcp_token_name(client: &str) -> String {
    format!("{MCP_TOKEN_PREFIX}{}", client.trim())
}

/// Whether `name` begins with the reserved [`MCP_TOKEN_PREFIX`] (ignoring
/// leading whitespace and ASCII case).
pub fn has_reserved_mcp_prefix(name: &str) -> bool {
    let trimmed = name.trim_start();
    trimmed
        .get(..MCP_TOKEN_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(MCP_TOKEN_PREFIX))
}

/// Whether a token was minted by MCP pairing (by its name).
pub fn is_mcp_token(name: &str) -> bool {
    has_reserved_mcp_prefix(name)
}

/// Whether a credential with `(actor, name)` is a Guest TV token (as opposed
/// to an owner/assistant/agent credential or a Guest MCP credential).
pub fn is_tv_guest_credentials(actor: ApiActor, name: &str) -> bool {
    actor == ApiActor::Guest && !is_mcp_token(name)
}

/// Whether `token` is a Guest TV token (eligible for Mesh TV failover
/// topology and TV token management, distinct from Guest MCP tokens).
pub fn is_tv_guest_token(token: &ApiTokenView) -> bool {
    is_tv_guest_credentials(token.actor, &token.name)
}

/// Characters that change how text around them is shown (bidi overrides,
/// zero-width marks): a client name must not hide or reorder what the
/// dialog says.
fn invisible_format(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
}

/// A client name as the approval dialog may show it: control and invisible
/// format characters dropped, runs of whitespace made one space, trimmed,
/// at most [`MCP_CLIENT_NAME_MAX`] characters. `None` when nothing is left.
pub fn sanitize_mcp_client_name(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut space = false;
    for c in raw.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if c.is_control() || invisible_format(c) {
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    let out: String = out.chars().take(MCP_CLIENT_NAME_MAX).collect();
    let out = out.trim_end().to_owned();
    (!out.is_empty()).then_some(out)
}

/// An AI client on this computer asking to connect, as the approval dialog
/// shows it (no secret, no hash).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingMcpClient {
    /// The pairing request's id: what [`crate::Command::ApproveMcpPair`]
    /// and [`crate::Command::DenyMcpPair`] name.
    pub id: String,
    /// What the client calls itself, sanitized ([`sanitize_mcp_client_name`]).
    pub client_name: String,
    /// What it asked for; the dialog starts on it and the user may change it.
    pub requested: McpScope,
    /// Where the request came from (`127.0.0.1`, `::1`).
    pub source: String,
    /// When the request lapses (unix ms).
    pub expires_unix_ms: i64,
}

/// A pairing request as the API hands it to the runtime: what the dialog
/// shows, the id and hash of the token an approval keeps (its secret stays
/// with the API until the client picks it up), and where the answer goes
/// (`Ok({"scope"})` approved, `Err("denied" | "expired" | why)`).
#[derive(Clone, PartialEq)]
pub struct McpPairAsk {
    pub client: PendingMcpClient,
    pub token_id: String,
    /// Hex BLAKE3 of the token's secret.
    pub token_hash: String,
    pub reply: ApiReply,
}

impl std::fmt::Debug for McpPairAsk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpPairAsk").field("client", &self.client).field("token_id", &self.token_id).finish_non_exhaustive()
    }
}

/// A destructive MCP / API action (`trash`, `retag`, `playlist_remove`,
/// `playlist_rename`, `playlist_delete`) waiting for explicit in-player user
/// approval ([`crate::ViewState::mcp_approvals`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingMcpApproval {
    /// Unique approval identifier (`ap_...`), matched by
    /// [`crate::Command::ApproveMcpAction`] and [`crate::Command::DenyMcpAction`].
    pub id: String,
    /// Sanitized caller name shown to the user (e.g. `"MCP: Claude Desktop"`).
    pub client_name: String,
    /// Machine action key (`"trash"`, `"retag"`, `"playlist_remove"`,
    /// `"playlist_rename"`, `"playlist_delete"`).
    pub action: String,
    /// Concise human-readable summary of what will change.
    pub summary: String,
    /// Total number of affected tracks or playlists.
    pub affected: usize,
    /// Preview lines of affected items (track/playlist names or tag diffs).
    pub items_preview: Vec<String>,
    /// Whether the operation can be undone (e.g. moved to Trash).
    pub reversible: bool,
    /// When the approval request lapses (unix ms).
    pub expires_unix_ms: i64,
}

/// A destructive action approval request handed by the HTTP API to the
/// runtime: what the player UI shows, plus where the user's decision goes
/// (`Ok({"approved": true})` approved, `Err("denied" | "expired" | why)`).
#[derive(Clone, PartialEq)]
pub struct McpApprovalAsk {
    pub approval: PendingMcpApproval,
    pub reply: ApiReply,
}

impl std::fmt::Debug for McpApprovalAsk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpApprovalAsk")
            .field("approval", &self.approval)
            .finish_non_exhaustive()
    }
}

/// Tags an API request changes on a song: a field left `None` keeps what
/// the file has.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TagPatch {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub year: Option<String>,
    pub track_no: Option<String>,
    pub disc_no: Option<String>,
    pub genre: Option<String>,
}

impl TagPatch {
    /// Nothing to change.
    pub fn is_empty(&self) -> bool {
        self.fields().iter().all(|(_, v)| v.is_none())
    }

    /// Each field by its name, in the order the API lists them.
    pub fn fields(&self) -> [(&'static str, Option<&str>); 8] {
        [
            ("title", self.title.as_deref()),
            ("artist", self.artist.as_deref()),
            ("album", self.album.as_deref()),
            ("album_artist", self.album_artist.as_deref()),
            ("year", self.year.as_deref()),
            ("track_no", self.track_no.as_deref()),
            ("disc_no", self.disc_no.as_deref()),
            ("genre", self.genre.as_deref()),
        ]
    }

    /// `now` with these changes: what the file is to have.
    pub fn apply(&self, now: &crate::TagEdit) -> crate::TagEdit {
        let pick = |new: &Option<String>, old: &String| new.as_ref().map_or_else(|| old.clone(), |v| v.trim().to_owned());
        crate::TagEdit {
            title: pick(&self.title, &now.title),
            artist: pick(&self.artist, &now.artist),
            album: pick(&self.album, &now.album),
            album_artist: pick(&self.album_artist, &now.album_artist),
            year: pick(&self.year, &now.year),
            track_no: pick(&self.track_no, &now.track_no),
            disc_no: pick(&self.disc_no, &now.disc_no),
            genre: pick(&self.genre, &now.genre),
            recording_mbid: now.recording_mbid.clone(),
            release_mbid: now.release_mbid.clone(),
        }
    }
}

/// The fields of a [`crate::TagEdit`] by the names [`TagPatch::fields`]
/// uses.
pub fn tag_fields(e: &crate::TagEdit) -> [(&'static str, &str); 8] {
    [
        ("title", e.title.as_str()),
        ("artist", e.artist.as_str()),
        ("album", e.album.as_str()),
        ("album_artist", e.album_artist.as_str()),
        ("year", e.year.as_str()),
        ("track_no", e.track_no.as_str()),
        ("disc_no", e.disc_no.as_str()),
        ("genre", e.genre.as_str()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_token_keeps_only_the_hash() {
        let (secret, t) = ApiNewToken::make("  Claude ", ApiPreset::Full, ApiActor::Agent).expect("randomness");
        assert_eq!(t.name, "Claude");
        assert!(nikgob_core::api_token::matches(&secret, &t.hash));
        let dbg = format!("{t:?}");
        assert!(!dbg.contains(&t.hash) && !dbg.contains(&secret), "{dbg}");
    }

    #[test]
    fn where_it_listens() {
        let mut v = ApiView::default();
        assert_eq!(v.port, 47210);
        assert!(v.local_only());
        v.access = ApiAccess::Network;
        assert_eq!(v.bind_ip(), "0.0.0.0");
        assert!(!v.local_only());
        v.address = "192.168.0.157".into();
        assert_eq!(v.bind_ip(), "192.168.0.157");
        v.address = "127.0.0.1".into();
        assert!(v.local_only());
    }

    #[test]
    fn a_tag_patch_keeps_what_it_does_not_name() {
        let now = crate::TagEdit { title: "Old".into(), artist: "A".into(), genre: "Rock".into(), recording_mbid: "m".into(), ..Default::default() };
        let p = TagPatch { title: Some(" New ".into()), ..Default::default() };
        assert!(!p.is_empty() && TagPatch::default().is_empty());
        let after = p.apply(&now);
        assert_eq!((after.title.as_str(), after.artist.as_str(), after.genre.as_str(), after.recording_mbid.as_str()), ("New", "A", "Rock", "m"));
        assert_eq!(tag_fields(&after)[0], ("title", "New"));
    }

    #[test]
    fn mcp_scopes_parse_and_grant() {
        assert_eq!(McpScope::default(), McpScope::Guest, "least-privilege Guest by default");
        assert_eq!(McpScope::parse(" Owner "), Some(McpScope::Owner));
        assert_eq!(McpScope::parse("full"), Some(McpScope::Owner));
        assert_eq!(McpScope::parse("Control"), Some(McpScope::Control));
        assert_eq!(McpScope::parse("guest"), Some(McpScope::Guest));
        assert_eq!(McpScope::parse("admin"), None);
        assert_eq!(McpScope::Owner.grant(), (ApiPreset::Full, ApiActor::Agent));
        assert_eq!(McpScope::Control.grant(), (ApiPreset::Control, ApiActor::Agent));
        assert_eq!(McpScope::Guest.grant(), (ApiPreset::Control, ApiActor::Guest));
        assert_eq!(mcp_token_name(" Claude Desktop "), "MCP: Claude Desktop");
        assert!(is_mcp_token("MCP: Claude Desktop") && is_mcp_token("  mcp: Cursor ") && !is_mcp_token("Claude") && !is_mcp_token("ТВ"));
        let tv = ApiTokenView {
            id: "tv1".into(),
            name: "LG OLED C3".into(),
            preset: ApiPreset::Full,
            actor: ApiActor::Guest,
            created_ms: 0,
            last_used_ms: None,
            revoked: false,
            hash: String::new(),
        };
        assert!(is_tv_guest_token(&tv));
        assert!(!is_tv_guest_token(&ApiTokenView { name: "MCP: Claude Desktop".into(), ..tv.clone() }));
        assert!(!is_tv_guest_token(&ApiTokenView { name: "mcp: Cursor".into(), ..tv.clone() }));
        assert!(!is_tv_guest_token(&ApiTokenView { actor: ApiActor::Agent, ..tv }));
    }

    #[test]
    fn mcp_client_names_are_cleaned_and_bounded() {
        assert_eq!(sanitize_mcp_client_name("  Claude\u{0}\n  Desktop\t").as_deref(), Some("Claude Desktop"));
        assert_eq!(sanitize_mcp_client_name("evil\u{202E}txt.exe\u{200B}").as_deref(), Some("eviltxt.exe"));
        assert_eq!(sanitize_mcp_client_name("\u{7}\u{1b}  \u{feff}"), None);
        let long = "я".repeat(200);
        assert_eq!(sanitize_mcp_client_name(&long).unwrap().chars().count(), MCP_CLIENT_NAME_MAX);
        let edge = format!("{} b", "a".repeat(MCP_CLIENT_NAME_MAX - 1));
        assert_eq!(sanitize_mcp_client_name(&edge).unwrap(), "a".repeat(MCP_CLIENT_NAME_MAX - 1), "no trailing space after the cut");
    }

    #[test]
    fn a_pair_ask_never_prints_its_hash() {
        let ask = McpPairAsk {
            client: PendingMcpClient { id: "r1".into(), client_name: "Claude".into(), requested: McpScope::Owner, source: "127.0.0.1".into(), expires_unix_ms: 1 },
            token_id: "tok".into(),
            token_hash: "ab".repeat(32),
            reply: ApiReply::new(|_| {}),
        };
        let dbg = format!("{ask:?}");
        assert!(!dbg.contains(&"ab".repeat(32)), "{dbg}");
    }

    #[test]
    fn a_reply_is_called_on_each_send() {
        let n = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let m = n.clone();
        let r = ApiReply::new(move |a| {
            assert!(a.is_ok());
            m.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let same = r.clone();
        same.send(Ok(serde_json::json!({})));
        assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(r, same);
        assert_ne!(r, ApiReply::new(|_| {}));
    }
}
