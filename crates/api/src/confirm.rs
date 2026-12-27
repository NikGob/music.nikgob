//! The confirmation of destructive requests (retag, the Trash, removing
//! from, renaming or deleting a playlist): a request without
//! `confirm_token` changes nothing and answers the exact plan with a
//! one-time token, valid [`TTL`] for the same token and exactly the same
//! arguments; the same request with it does the change. A token is gone
//! once presented, whether it fit or not. The token is bound to the plan
//! it was shown with too (the tracks an album expanded to, the tags a
//! retag found): when the confirmed request would now do something else,
//! it does nothing and answers `409 plan_changed` with the new plan.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use nikgob_view::ApiReply;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;
use utoipa::ToSchema;

use crate::error::ApiError;

/// How long a plan's token is good for.
pub const TTL: Duration = Duration::from_secs(300);
/// How long an in-player destructive MCP approval waits for the user.
pub const APPROVAL_TTL: Duration = Duration::from_secs(120);
/// Plans waiting at most (the oldest go first).
const KEPT: usize = 64;

struct Pending {
    token_id: String,
    args: String,
    /// [`plan_hash`] of the plan shown.
    plan: String,
    until: Instant,
}

/// The plans waiting for their confirmation.
#[derive(Default)]
pub struct Store {
    pending: Mutex<HashMap<String, Pending>>,
}

/// Why a confirmation was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Never given, used already, or of another token.
    Unknown,
    Expired,
    /// Given for other arguments.
    Mismatch,
}

impl From<Refused> for ApiError {
    fn from(r: Refused) -> Self {
        match r {
            Refused::Unknown => ApiError::of(StatusCode::CONFLICT, "confirm_unknown", "The confirmation token is not found or already used: request the plan again"),
            Refused::Expired => ApiError::of(StatusCode::CONFLICT, "confirm_expired", "The confirmation token has expired: request the plan again"),
            Refused::Mismatch => ApiError::of(StatusCode::CONFLICT, "confirm_mismatch", "The confirmation token was issued for other arguments: request the plan again"),
        }
    }
}

/// `v` with the keys of every object sorted, whatever order they came in.
fn canonical(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for k in keys {
                out.insert(k.clone(), canonical(&m[k]));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// The hash of a resolved plan: what a confirmation must find again.
pub fn plan_hash(plan: &Value) -> String {
    blake3::hash(serde_json::to_string(&canonical(plan)).unwrap_or_default().as_bytes()).to_hex().to_string()
}

/// What a plan is bound to: the route and its arguments (without the
/// confirmation/approval token itself), as a hash.
pub fn args_hash(route: &str, args: &Value) -> String {
    let mut args = canonical(args);
    if let Some(m) = args.as_object_mut() {
        m.remove("confirm_token");
        m.remove("approval_id");
    }
    let text = format!("{route}\n{}", serde_json::to_string(&args).unwrap_or_default());
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

impl Store {
    /// A new token for the plan (`plan`, a hash) of `token_id` with `args`
    /// (a hash).
    pub fn issue(&self, token_id: &str, args: &str, plan: &str, now: Instant) -> Result<String, ApiError> {
        let secret = nikgob_core::api_token::generate().ok_or_else(|| ApiError::internal("No random numbers"))?;
        let token = format!("ct_{}", secret.trim_start_matches("nk_"));
        let mut p = self.pending.lock();
        p.retain(|_, x| x.until > now);
        while p.len() >= KEPT {
            let Some(oldest) = p.iter().min_by_key(|(_, x)| x.until).map(|(k, _)| k.clone()) else { break };
            p.remove(&oldest);
        }
        p.insert(token.clone(), Pending { token_id: token_id.to_owned(), args: args.to_owned(), plan: plan.to_owned(), until: now + TTL });
        Ok(token)
    }

    /// Takes `token` for `token_id` and `args`: once, when it fits, the
    /// hash of the plan it was shown with.
    pub fn take(&self, token: &str, token_id: &str, args: &str, now: Instant) -> Result<String, Refused> {
        let Some(p) = self.pending.lock().remove(token.trim()) else { return Err(Refused::Unknown) };
        if p.token_id != token_id {
            return Err(Refused::Unknown);
        }
        if p.until <= now {
            return Err(Refused::Expired);
        }
        if p.args != args {
            return Err(Refused::Mismatch);
        }
        Ok(p.plan)
    }
}

/// The answer of a request that needs a confirmation: what it would do.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct PlanAnswer {
    /// `needs_confirmation`.
    pub status: String,
    /// What it is: `retag`, `trash`, `playlist_remove`, `playlist_rename`,
    /// `playlist_delete`.
    pub action: String,
    /// How many things it would change.
    pub affected: usize,
    /// Exactly what it would do (names, before → after).
    #[schema(value_type = Object)]
    pub plan: Value,
    /// Can the app undo it (the Trash, Undo)?
    pub reversible: bool,
    /// Repeat the same request with this to do it.
    pub confirm_token: String,
    pub expires_in_s: u64,
}

impl PlanAnswer {
    pub fn new(action: &str, affected: usize, plan: Value, reversible: bool, confirm_token: String) -> Self {
        Self {
            status: "needs_confirmation".to_owned(),
            action: action.to_owned(),
            affected,
            plan,
            reversible,
            confirm_token,
            expires_in_s: TTL.as_secs(),
        }
    }
}

/// The answer of a destructive request from an interactive MCP agent:
/// waits for explicit user confirmation inside the player UI instead of
/// returning a self-confirmable `confirm_token`.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct ApprovalAnswer {
    /// `awaiting_user_approval` (or `plan_changed` inside a 409 error).
    pub status: String,
    /// What it is: `retag`, `trash`, `playlist_remove`, `playlist_rename`,
    /// `playlist_delete`, `mesh_pin_items`.
    pub action: String,
    /// Human-readable summary shown in the player approval prompt.
    pub summary: String,
    /// How many things it would change.
    pub affected: usize,
    /// Exactly what it would do (names, before → after).
    #[schema(value_type = Object)]
    pub plan: Value,
    /// Can the app undo it (the Trash, Undo)?
    pub reversible: bool,
    /// Repeat the exact same request with this `approval_id` after the user
    /// clicks Approve in the player.
    pub approval_id: String,
    pub expires_in_s: u64,
}

impl ApprovalAnswer {
    pub fn new(
        action: &str,
        summary: String,
        affected: usize,
        plan: Value,
        reversible: bool,
        approval_id: String,
        expires_in_s: u64,
    ) -> Self {
        Self {
            status: "awaiting_user_approval".to_owned(),
            action: action.to_owned(),
            summary,
            affected,
            plan,
            reversible,
            approval_id,
            expires_in_s,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApprovalPhase {
    Pending,
    Approved,
    Denied,
    Expired,
    Busy,
}

/// Maximum concurrent active pending approvals (matches runtime `MCP_APPROVALS_MAX`).
pub const APPROVALS_MAX: usize = 8;

struct ApprovalEntry {
    token_id: String,
    args: String,
    plan: String,
    phase: ApprovalPhase,
    until: Instant,
    keep_until: Instant,
}

/// Grace window after expiry/denial so a polling agent observes `denied`/`expired`.
const APPROVAL_GRACE: Duration = Duration::from_secs(30);

/// Result of checking or consuming an in-player destructive `approval_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalCheck {
    Pending { expires_in_s: u64 },
    Approved { plan_hash: String },
    Denied,
    Expired,
    Busy,
    Mismatch,
    Unknown,
}

/// Tracks in-player destructive MCP approvals keyed by `approval_id` (`ap_...`).
#[derive(Default)]
pub struct ApprovalStore {
    entries: Arc<Mutex<HashMap<String, ApprovalEntry>>>,
}

fn prune_approvals(m: &mut HashMap<String, ApprovalEntry>, now: Instant) {
    m.retain(|_, e| now < e.keep_until);
    for e in m.values_mut() {
        if e.phase == ApprovalPhase::Pending && now >= e.until {
            e.phase = ApprovalPhase::Expired;
        }
    }
}

fn settle_approval_in(
    entries: &Mutex<HashMap<String, ApprovalEntry>>,
    id: &str,
    answer: Result<Value, String>,
    now: Instant,
) {
    let mut m = entries.lock();
    let Some(e) = m.get_mut(id) else { return };
    if e.phase != ApprovalPhase::Pending {
        return;
    }
    e.phase = match answer {
        Ok(v) if v.get("approved").and_then(Value::as_bool) == Some(true) => ApprovalPhase::Approved,
        Ok(_) => ApprovalPhase::Denied,
        Err(why) if why == "expired" => ApprovalPhase::Expired,
        Err(why) if why == "busy" => ApprovalPhase::Busy,
        Err(_) => ApprovalPhase::Denied,
    };
    e.keep_until = e.keep_until.max(now + APPROVAL_GRACE);
}

impl ApprovalStore {
    /// Opens a new pending in-player approval bound to `(token_id, args, plan)`.
    /// Returns `(approval_id, reply)` where `reply` is delivered to the runtime.
    pub fn open(&self, token_id: &str, args: &str, plan: &str, now: Instant) -> Result<(String, ApiReply), ApiError> {
        let secret = nikgob_core::api_token::generate().ok_or_else(|| ApiError::internal("No random numbers"))?;
        let id = format!("ap_{}", secret.trim_start_matches("nk_"));
        let mut m = self.entries.lock();
        prune_approvals(&mut m, now);
        let pending = m.values().filter(|e| e.phase == ApprovalPhase::Pending && now < e.until).count();
        if pending >= APPROVALS_MAX {
            return Err(ApiError::of(
                StatusCode::TOO_MANY_REQUESTS,
                "approval_busy",
                "Too many pending approval requests in the player: wait for existing prompts to be answered",
            ));
        }
        while m.len() >= KEPT {
            let oldest = m
                .iter()
                .filter(|(_, x)| x.phase != ApprovalPhase::Pending)
                .min_by_key(|(_, x)| x.keep_until)
                .or_else(|| m.iter().min_by_key(|(_, x)| x.until))
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { break };
            m.remove(&oldest);
        }
        m.insert(
            id.clone(),
            ApprovalEntry {
                token_id: token_id.to_owned(),
                args: args.to_owned(),
                plan: plan.to_owned(),
                phase: ApprovalPhase::Pending,
                until: now + APPROVAL_TTL,
                keep_until: now + APPROVAL_TTL + APPROVAL_GRACE,
            },
        );
        drop(m);
        let weak = Arc::downgrade(&self.entries);
        let entry_id = id.clone();
        let reply = ApiReply::new(move |answer| {
            if let Some(entries) = weak.upgrade() {
                settle_approval_in(&entries, &entry_id, answer, Instant::now());
            }
        });
        Ok((id, reply))
    }

    /// Checks `id` for `(token_id, args)`. Pending entries stay in place so the
    /// agent can retry after the user approves; terminal entries (`Approved`,
    /// `Denied`, `Expired`) are consumed single-use.
    pub fn check_or_take(&self, id: &str, token_id: &str, args: &str, now: Instant) -> ApprovalCheck {
        let key = id.trim();
        let mut m = self.entries.lock();
        prune_approvals(&mut m, now);
        let Some(e) = m.get(key) else {
            return ApprovalCheck::Unknown;
        };
        if e.token_id != token_id {
            return ApprovalCheck::Unknown;
        }
        if e.args != args {
            return ApprovalCheck::Mismatch;
        }
        match e.phase {
            ApprovalPhase::Pending if now < e.until => {
                ApprovalCheck::Pending { expires_in_s: e.until.saturating_duration_since(now).as_secs() }
            }
            ApprovalPhase::Pending | ApprovalPhase::Expired => {
                m.remove(key);
                ApprovalCheck::Expired
            }
            ApprovalPhase::Denied => {
                m.remove(key);
                ApprovalCheck::Denied
            }
            ApprovalPhase::Busy => {
                m.remove(key);
                ApprovalCheck::Busy
            }
            ApprovalPhase::Approved => {
                let Some(taken) = m.remove(key) else {
                    return ApprovalCheck::Unknown;
                };
                ApprovalCheck::Approved { plan_hash: taken.plan }
            }
        }
    }

    /// Clears all pending approvals (called on API stop/restart).
    pub fn clear(&self) {
        self.entries.lock().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_token_works_once_for_its_arguments() {
        let s = Store::default();
        let t0 = Instant::now();
        let h = args_hash("POST /v1/library/trash", &json!({"track_ids": ["a"]}));
        let tok = s.issue("tok1", &h, "p", t0).unwrap();
        assert!(tok.starts_with("ct_"));
        assert_eq!(s.take(&tok, "tok1", &h, t0 + Duration::from_secs(10)), Ok("p".to_owned()));
        assert_eq!(s.take(&tok, "tok1", &h, t0 + Duration::from_secs(11)), Err(Refused::Unknown), "reuse refused");
    }

    #[test]
    fn a_token_expires_and_binds_to_its_arguments_and_caller() {
        let s = Store::default();
        let t0 = Instant::now();
        let h = args_hash("POST /v1/library/trash", &json!({"track_ids": ["a"]}));
        let other = args_hash("POST /v1/library/trash", &json!({"track_ids": ["b"]}));
        let tok = s.issue("tok1", &h, "p", t0).unwrap();
        assert_eq!(s.take(&tok, "tok1", &h, t0 + TTL + Duration::from_secs(1)), Err(Refused::Expired));
        let tok = s.issue("tok1", &h, "p", t0).unwrap();
        assert_eq!(s.take(&tok, "tok1", &other, t0), Err(Refused::Mismatch));
        assert_eq!(s.take(&tok, "tok1", &h, t0), Err(Refused::Unknown), "gone after a wrong try");
        let tok = s.issue("tok1", &h, "p", t0).unwrap();
        assert_eq!(s.take(&tok, "tok2", &h, t0), Err(Refused::Unknown), "another token's plan");
        assert_eq!(s.take("ct_nothing", "tok1", &h, t0), Err(Refused::Unknown));
        let e: ApiError = Refused::Expired.into();
        assert_eq!((e.status, e.code), (StatusCode::CONFLICT, "confirm_expired"));
    }

    #[test]
    fn the_hash_ignores_key_order_and_the_token() {
        let a = args_hash("r", &json!({"b": 1, "a": {"y": 2, "x": [1, 2]}}));
        let b = args_hash("r", &json!({"a": {"x": [1, 2], "y": 2}, "b": 1, "confirm_token": "ct_x"}));
        assert_eq!(a, b);
        assert_ne!(a, args_hash("r2", &json!({"b": 1, "a": {"y": 2, "x": [1, 2]}})));
        assert_ne!(a, args_hash("r", &json!({"b": 1, "a": {"y": 2, "x": [2, 1]}})));
    }

    #[test]
    fn the_plan_hash_ignores_key_order_only() {
        assert_eq!(plan_hash(&json!({"a": 1, "b": [1, 2]})), plan_hash(&json!({"b": [1, 2], "a": 1})));
        assert_ne!(plan_hash(&json!({"tracks": ["a"]})), plan_hash(&json!({"tracks": ["a", "b"]})));
    }

    #[test]
    fn the_store_keeps_a_bounded_number() {
        let s = Store::default();
        let t0 = Instant::now();
        let first = s.issue("t", "h", "p", t0).unwrap();
        for i in 1..=KEPT as u64 {
            s.issue("t", "h", "p", t0 + Duration::from_millis(i)).unwrap();
        }
        assert!(s.pending.lock().len() <= KEPT);
        assert_eq!(s.take(&first, "t", "h", t0), Err(Refused::Unknown), "the oldest went");
    }

    #[test]
    fn approval_store_requires_user_decision_and_is_single_use() {
        let s = ApprovalStore::default();
        let t0 = Instant::now();
        let h = args_hash("POST /v1/library/trash", &json!({"track_ids": ["a"]}));
        let h_with_ap = args_hash("POST /v1/library/trash", &json!({"track_ids": ["a"], "approval_id": "ap_123"}));
        assert_eq!(h, h_with_ap, "approval_id is excluded from args_hash");

        let (id, reply) = s.open("agent1", &h, "plan1", t0).unwrap();
        assert!(id.starts_with("ap_"));
        // Agent retrying before user clicks Approve stays Pending.
        assert!(matches!(s.check_or_take(&id, "agent1", &h, t0 + Duration::from_secs(5)), ApprovalCheck::Pending { .. }));
        // Wrong caller cannot inspect or consume.
        assert_eq!(s.check_or_take(&id, "other", &h, t0 + Duration::from_secs(5)), ApprovalCheck::Unknown);
        // Wrong args returns Mismatch without granting approval.
        assert_eq!(s.check_or_take(&id, "agent1", "other_args", t0 + Duration::from_secs(5)), ApprovalCheck::Mismatch);

        // User approves in the player.
        reply.send(Ok(json!({"approved": true, "id": id})));
        assert_eq!(
            s.check_or_take(&id, "agent1", &h, t0 + Duration::from_secs(6)),
            ApprovalCheck::Approved { plan_hash: "plan1".to_owned() }
        );
        // Single-use: replay fails.
        assert_eq!(s.check_or_take(&id, "agent1", &h, t0 + Duration::from_secs(7)), ApprovalCheck::Unknown);

        // User denies in the player.
        let (denied_id, deny_reply) = s.open("agent1", &h, "plan1", t0).unwrap();
        deny_reply.send(Err("denied".into()));
        assert_eq!(s.check_or_take(&denied_id, "agent1", &h, t0 + Duration::from_secs(1)), ApprovalCheck::Denied);
        assert_eq!(s.check_or_take(&denied_id, "agent1", &h, t0 + Duration::from_secs(2)), ApprovalCheck::Unknown);

        // Expiration without user answer.
        let (exp_id, _reply) = s.open("agent1", &h, "plan1", t0).unwrap();
        assert_eq!(s.check_or_take(&exp_id, "agent1", &h, t0 + APPROVAL_TTL + Duration::from_secs(1)), ApprovalCheck::Expired);

        // Runtime "busy" rejection maps to ApprovalCheck::Busy (not user Denied).
        let (busy_id, busy_reply) = s.open("agent1", &h, "plan1", t0).unwrap();
        busy_reply.send(Err("busy".into()));
        assert_eq!(s.check_or_take(&busy_id, "agent1", &h, t0 + Duration::from_secs(1)), ApprovalCheck::Busy);
        assert_eq!(s.check_or_take(&busy_id, "agent1", &h, t0 + Duration::from_secs(2)), ApprovalCheck::Unknown);

        // Pending queue is capped at APPROVALS_MAX with synchronous 429 approval_busy.
        let s2 = ApprovalStore::default();
        let mut replies = Vec::new();
        for _ in 0..APPROVALS_MAX {
            let (_, r) = s2.open("agent1", &h, "plan1", t0).unwrap();
            replies.push(r);
        }
        let overflow = s2.open("agent1", &h, "plan1", t0).unwrap_err();
        assert_eq!((overflow.status, overflow.code), (StatusCode::TOO_MANY_REQUESTS, "approval_busy"));
    }
}
