//! Local usage remaining % for Claude / Codex / Grok.
//! Credentials are read only at runtime for provider status APIs — never logged.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Anthropic rate-limits `/api/oauth/usage` aggressively for non-CLI UAs.
/// Community + Claude Code statusline tools poll ~every 180s with a CLI UA.
const CACHE_TTL: Duration = Duration::from_secs(180);
const STALE_TTL: Duration = Duration::from_secs(30 * 60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(8);
const CLAUDE_OAUTH_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
/// Must look like Claude Code — bare custom UAs land in a permanent 429 bucket.
const CLAUDE_USER_AGENT: &str = "claude-code/2.1.212";
const CODEX_USER_AGENT: &str = "Bondsmiths/0.1";
// Honest identifier — Bondsmiths is not the official Grok CLI and must not claim to be
// one over the wire (see issue #9). Grok-specific request shaping below is otherwise
// reverse-engineered from the current official open-source client, recorded once here:
//
//   Upstream:   https://github.com/xai-org/grok-build (public)
//   Commit SHA: 69f0ba880aa98f55e3ac1dcc570e2f332f825fe2
//   Checked:    2026-07-24
//   Files:
//     crates/codegen/xai-grok-shell/src/extensions/billing.rs  (request headers, endpoint)
//     crates/codegen/xai-grok-http/src/lib.rs                  (CLIENT_MODE_HEADER, modes)
//     crates/codegen/xai-grok-shell/src/auth/config.rs         (X-XAI-Token-Auth value)
//     crates/codegen/xai-grok-env/src/lib.rs                   (cli-chat-proxy base URL)
//
// This is a private, unstable contract, not a documented public API — it may change
// without notice. All of it is isolated to this module so a break is a one-file fix.
const GROK_USER_AGENT: &str = "Bondsmiths/0.1";
/// Value of the `X-XAI-Token-Auth` header the upstream client sends (`GrokComConfig`'s
/// default `token_header`). A fixed compatibility string, not a secret.
const GROK_TOKEN_AUTH_VALUE: &str = "xai-grok-cli";
/// Header name upstream calls `CLIENT_MODE_HEADER`.
const GROK_CLIENT_MODE_HEADER: &str = "x-grok-client-mode";
/// Bondsmiths polls in the background on a timer, not driving an interactive TUI turn —
/// "headless" is the honest classification of the two upstream sends (interactive/headless).
const GROK_CLIENT_MODE_VALUE: &str = "headless";
/// Current-period (typically weekly) shared-pool usage. Preferred source — see issue #7.
const GROK_BILLING_CREDITS_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
/// Deprecated monthly billing pool. Only used when the credits endpoint's contract is
/// explicitly unsupported (400/404), or when a credits response has no new-schema fields.
const GROK_BILLING_LEGACY_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing";
/// Hard cap on a Grok billing response body. See issue #9.
const GROK_RESPONSE_MAX_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum UsageStatus {
    Ok,
    /// Last real success, kept temporarily because the current probe hit a transient
    /// failure. Bounded by `STALE_TTL` from the original `fetched_at`. See issue #10.
    Stale,
    Unknown,
    Error,
    Unsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UsageWindow {
    pub label: String,
    pub remaining_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentUsage {
    pub source: String,
    pub status: UsageStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_pct: Option<f64>,
    #[serde(default)]
    pub windows: Vec<UsageWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub fetched_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UsageSnapshot {
    pub agents: Vec<AgentUsage>,
}

struct Cache {
    at: Instant,
    snap: UsageSnapshot,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn home_dir() -> Option<PathBuf> {
    crate::paths::home_opt()
}

fn clamp_pct(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    v.clamp(0.0, 100.0)
}

/// Convert provider "used/utilization %" into remaining %.
pub fn remaining_from_used(used_pct: f64) -> f64 {
    clamp_pct(100.0 - used_pct)
}

/// Convert absolute used/limit amounts into remaining %.
pub fn remaining_from_amount(used: f64, limit: f64) -> f64 {
    if !used.is_finite() || !limit.is_finite() || limit <= 0.0 {
        return 0.0;
    }
    clamp_pct((1.0 - used / limit) * 100.0)
}

fn json_num(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_i64().map(|i| i as f64))
        .or_else(|| v.as_u64().map(|u| u as f64))
}

/// True when a Grok `creditUsagePercent` value is representable and in the valid range.
/// JSON itself cannot encode NaN/Infinity, but this is unit-tested directly against those
/// values too since a future transport (or a hand-built `serde_json::Value`) could carry one.
fn valid_credit_pct(v: f64) -> bool {
    v.is_finite() && (0.0..=100.0).contains(&v)
}

/// `currentPeriod.type` -> canonical window label. Unknown/missing period types must not be
/// guessed as weekly — they fall back to a neutral "usage" label instead.
fn canonical_grok_period_label(period_type: &str) -> &'static str {
    if period_type.contains("WEEKLY") {
        "weekly"
    } else if period_type.contains("MONTHLY") {
        "monthly"
    } else {
        "usage"
    }
}

fn unknown(source: &str, detail: &str) -> AgentUsage {
    AgentUsage {
        source: source.to_string(),
        status: UsageStatus::Unknown,
        primary_pct: None,
        windows: vec![],
        detail: Some(detail.to_string()),
        fetched_at: now_unix(),
    }
}

#[allow(dead_code)]
fn unsupported(source: &str, detail: &str) -> AgentUsage {
    AgentUsage {
        source: source.to_string(),
        status: UsageStatus::Unsupported,
        primary_pct: None,
        windows: vec![],
        detail: Some(detail.to_string()),
        fetched_at: now_unix(),
    }
}

fn err(source: &str, detail: &str) -> AgentUsage {
    AgentUsage {
        source: source.to_string(),
        status: UsageStatus::Error,
        primary_pct: None,
        windows: vec![],
        detail: Some(detail.to_string()),
        fetched_at: now_unix(),
    }
}

// --------------- parsers (unit-tested) ---------------

/// Claude OAuth usage JSON → AgentUsage.
pub fn parse_claude_usage_json(body: &str) -> Result<AgentUsage, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| format!("json: {e}"))?;
    let mut windows = Vec::new();

    if let Some(util) = v.pointer("/five_hour/utilization").and_then(|x| x.as_f64()) {
        let resets = v
            .pointer("/five_hour/resets_at")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        windows.push(UsageWindow {
            label: "5h".into(),
            remaining_pct: remaining_from_used(util),
            resets_at: resets,
        });
    }
    if let Some(util) = v.pointer("/seven_day/utilization").and_then(|x| x.as_f64()) {
        let resets = v
            .pointer("/seven_day/resets_at")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        windows.push(UsageWindow {
            label: "7d".into(),
            remaining_pct: remaining_from_used(util),
            resets_at: resets,
        });
    }

    if windows.is_empty() {
        return Err("no five_hour/seven_day utilization".into());
    }

    let primary = windows
        .iter()
        .find(|w| w.label == "5h")
        .or_else(|| windows.first())
        .map(|w| w.remaining_pct);

    Ok(AgentUsage {
        source: "claude".into(),
        status: UsageStatus::Ok,
        primary_pct: primary,
        windows,
        detail: None,
        fetched_at: now_unix(),
    })
}

/// Codex ChatGPT `wham/usage` JSON → AgentUsage.
pub fn parse_codex_wham_usage_json(body: &str) -> Result<AgentUsage, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| format!("json: {e}"))?;
    let mut windows = Vec::new();

    if let Some(used) = v
        .pointer("/rate_limit/primary_window/used_percent")
        .and_then(|x| x.as_f64().or_else(|| x.as_i64().map(|i| i as f64)))
    {
        let secs = v
            .pointer("/rate_limit/primary_window/limit_window_seconds")
            .and_then(|x| x.as_u64());
        let label = match secs {
            Some(s) if s <= 6 * 3600 => "5h",
            Some(s) if s >= 6 * 24 * 3600 => "weekly",
            _ => "primary",
        };
        windows.push(UsageWindow {
            label: label.into(),
            remaining_pct: remaining_from_used(used),
            resets_at: None,
        });
    }
    if let Some(used) = v
        .pointer("/rate_limit/secondary_window/used_percent")
        .and_then(|x| x.as_f64().or_else(|| x.as_i64().map(|i| i as f64)))
    {
        let secs = v
            .pointer("/rate_limit/secondary_window/limit_window_seconds")
            .and_then(|x| x.as_u64());
        let label = match secs {
            Some(s) if s <= 6 * 3600 => "5h",
            Some(s) if s >= 6 * 24 * 3600 => "weekly",
            _ => "secondary",
        };
        windows.push(UsageWindow {
            label: label.into(),
            remaining_pct: remaining_from_used(used),
            resets_at: None,
        });
    }

    if windows.is_empty() {
        return Err("no rate_limit windows".into());
    }

    // Prefer 5h window when present; else first window.
    let primary = windows
        .iter()
        .find(|w| w.label == "5h")
        .or_else(|| windows.first())
        .map(|w| w.remaining_pct);

    Ok(AgentUsage {
        source: "codex".into(),
        status: UsageStatus::Ok,
        primary_pct: primary,
        windows,
        detail: None,
        fetched_at: now_unix(),
    })
}

/// Grok Build `cli-chat-proxy .../v1/billing` JSON → AgentUsage.
///
/// Prefers `config.creditUsagePercent` + `config.currentPeriod` — the current billing-period
/// shared pool, typically weekly on unified-billing accounts. Falls back to the deprecated
/// `monthlyLimit`/`used` fields only when the new fields are absent from the response, so a
/// credits-endpoint response that happens to retain legacy fields for compatibility does not
/// get reported as monthly. See issue #7: the previous parser only ever read the legacy
/// monthly fields, so Bondsmiths reported "month remaining" even when the account's real
/// constraint was a much-more-depleted weekly pool.
pub fn parse_grok_billing_json(body: &str) -> Result<AgentUsage, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| format!("json: {e}"))?;
    let cfg = v.get("config").ok_or_else(|| "no config".to_string())?;

    if let Some(raw) = cfg.get("creditUsagePercent") {
        let used = json_num(raw).ok_or_else(|| "creditUsagePercent not numeric".to_string())?;
        if !valid_credit_pct(used) {
            return Err(format!("creditUsagePercent out of range: {used}"));
        }
        let remaining = clamp_pct(100.0 - used);

        let period = cfg.get("currentPeriod");
        let period_type = period
            .and_then(|p| p.get("type"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let label = canonical_grok_period_label(period_type);
        let resets = period
            .and_then(|p| p.get("end"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());

        return Ok(AgentUsage {
            source: "grok".into(),
            status: UsageStatus::Ok,
            primary_pct: Some(remaining),
            windows: vec![UsageWindow {
                label: label.into(),
                remaining_pct: remaining,
                resets_at: resets,
            }],
            detail: (label == "usage").then(|| "unrecognized billing period type".to_string()),
            fetched_at: now_unix(),
        });
    }

    // Legacy fallback: deprecated monthly billing fields only reached when the response has
    // no creditUsagePercent at all. Always canonicalized as "monthly" — never "30d".
    let limit = cfg
        .pointer("/monthlyLimit/val")
        .and_then(json_num)
        .ok_or_else(|| "no monthlyLimit.val".to_string())?;
    let used = cfg
        .pointer("/used/val")
        .and_then(json_num)
        .ok_or_else(|| "no used.val".to_string())?;

    let resets = cfg
        .get("billingPeriodEnd")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());

    let remaining = remaining_from_amount(used, limit);
    let windows = vec![UsageWindow {
        label: "monthly".into(),
        remaining_pct: remaining,
        resets_at: resets,
    }];

    Ok(AgentUsage {
        source: "grok".into(),
        status: UsageStatus::Ok,
        primary_pct: Some(remaining),
        windows,
        detail: Some("legacy monthly billing fallback (weekly credits unavailable)".into()),
        fetched_at: now_unix(),
    })
}

// --------------- credential readers (no logging of secrets) ---------------

fn read_json_file(path: &Path) -> Option<serde_json::Value> {
    let txt = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&txt).ok()
}

fn credentials_path(home: &Path) -> PathBuf {
    home.join(".claude").join(".credentials.json")
}

/// Claude Code on macOS stores its OAuth credentials in the login Keychain
/// under this service name, keyed by the local account name — never in
/// `.credentials.json` (that path is Windows/Linux only). Reading the wrong
/// source doesn't error; it just finds nothing, which is why usage silently
/// showed "unknown" here until this was added.
#[cfg(target_os = "macos")]
mod claude_keychain {
    const SERVICE: &str = "Claude Code-credentials";

    fn account() -> Option<String> {
        std::env::var("USER").ok().filter(|s| !s.is_empty())
    }

    pub fn read() -> Option<serde_json::Value> {
        let acct = account()?;
        let bytes = security_framework::passwords::get_generic_password(SERVICE, &acct).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// `set_generic_password` creates or updates in place, so this also carries
    /// the refreshed-token write path — the rotated refresh token must land
    /// back in the same place Claude Code itself reads, or a second refresh
    /// reuses an already-invalidated token and signs the CLI out entirely.
    pub fn write(root: &serde_json::Value) -> Result<(), String> {
        let acct = account().ok_or_else(|| "no macOS account name".to_string())?;
        let bytes = serde_json::to_vec(root).map_err(|e| format!("serialize: {e}"))?;
        security_framework::passwords::set_generic_password(SERVICE, &acct, &bytes)
            .map_err(|e| format!("keychain write: {e}"))
    }
}

/// The raw `{"claudeAiOauth": {...}}` document, wherever this platform actually
/// keeps it. macOS prefers the Keychain and falls back to the file only if
/// nothing is there — some non-standard installs still use it.
fn load_claude_root(home: &Path) -> Option<serde_json::Value> {
    #[cfg(target_os = "macos")]
    if let Some(v) = claude_keychain::read() {
        return Some(v);
    }
    read_json_file(&credentials_path(home))
}

struct ClaudeOAuth {
    access_token: String,
    refresh_token: Option<String>,
    /// Epoch milliseconds (Claude Code format).
    expires_at_ms: Option<i64>,
}

fn claude_oauth_from_value(v: &serde_json::Value) -> Option<ClaudeOAuth> {
    let oauth = v.get("claudeAiOauth").unwrap_or(v);
    let access = oauth
        .get("accessToken")
        .or_else(|| oauth.get("access_token"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())?
        .to_string();
    let refresh = oauth
        .get("refreshToken")
        .or_else(|| oauth.get("refresh_token"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let expires_at_ms = oauth
        .get("expiresAt")
        .or_else(|| oauth.get("expires_at"))
        .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)));
    Some(ClaudeOAuth {
        access_token: access,
        refresh_token: refresh,
        expires_at_ms,
    })
}

fn claude_oauth(home: &Path) -> Option<ClaudeOAuth> {
    let v = load_claude_root(home)?;
    claude_oauth_from_value(&v)
}

fn access_token_expired(expires_at_ms: Option<i64>) -> bool {
    match expires_at_ms {
        // 60s skew so we refresh before hard expiry.
        Some(ms) => now_unix_ms() + 60_000 >= ms,
        // Unknown expiry: still try the token; 401 triggers refresh.
        None => false,
    }
}

#[derive(Debug, Clone)]
struct RefreshedTokens {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    refresh_token_expires_in: Option<i64>,
}

/// Parse OAuth token response (unit-tested).
fn parse_oauth_token_response(body: &str) -> Result<RefreshedTokens, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| format!("json: {e}"))?;
    let access = v
        .get("access_token")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "no access_token".to_string())?
        .to_string();
    let refresh = v
        .get("refresh_token")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let expires_in = v.get("expires_in").and_then(|x| x.as_i64());
    let refresh_token_expires_in = v.get("refresh_token_expires_in").and_then(|x| x.as_i64());
    Ok(RefreshedTokens {
        access_token: access,
        refresh_token: refresh,
        expires_in,
        refresh_token_expires_in,
    })
}

fn write_refreshed_credentials(home: &Path, tokens: &RefreshedTokens) -> Result<(), String> {
    let mut root = load_claude_root(home).ok_or_else(|| "credentials missing".to_string())?;
    let oauth = root
        .get_mut("claudeAiOauth")
        .ok_or_else(|| "no claudeAiOauth".to_string())?;

    let now_ms = now_unix_ms();
    oauth["accessToken"] = serde_json::Value::String(tokens.access_token.clone());
    if let Some(ref rt) = tokens.refresh_token {
        oauth["refreshToken"] = serde_json::Value::String(rt.clone());
    }
    if let Some(secs) = tokens.expires_in {
        oauth["expiresAt"] = serde_json::Value::Number((now_ms + secs * 1000).into());
    }
    if let Some(secs) = tokens.refresh_token_expires_in {
        oauth["refreshTokenExpiresAt"] = serde_json::Value::Number((now_ms + secs * 1000).into());
    }

    // Write back to wherever it came from. On macOS that's the Keychain — a
    // file write here would land somewhere Claude Code itself never reads,
    // leaving a stale copy while the CLI keeps using the un-rotated token.
    #[cfg(target_os = "macos")]
    if claude_keychain::read().is_some() {
        return claude_keychain::write(&root);
    }

    let path = credentials_path(home);
    let txt = serde_json::to_string(&root).map_err(|e| format!("serialize: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, txt.as_bytes()).map_err(|e| format!("write tmp: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("rename: {e}"))?;
    Ok(())
}

fn refresh_claude_access_token(home: &Path, refresh_token: &str) -> Result<String, String> {
    let body = serde_json::json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CLAUDE_OAUTH_CLIENT_ID,
    })
    .to_string();

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(HTTP_TIMEOUT)
        .timeout(HTTP_TIMEOUT)
        .build();
    let resp = agent
        .post("https://api.anthropic.com/v1/oauth/token")
        .set("Accept", "application/json")
        .set("Content-Type", "application/json")
        .set("User-Agent", CLAUDE_USER_AGENT)
        .send_string(&body)
        .map_err(|e| format!("refresh http: {e}"))?;
    let status = resp.status();
    let text = resp
        .into_string()
        .map_err(|e| format!("refresh body: {e}"))?;
    if !(200..300).contains(&status) {
        // Never include body text — may echo tokens.
        return Err(format!("refresh status {status}"));
    }
    let tokens = parse_oauth_token_response(&text)?;
    // Always persist: refresh tokens rotate; losing the new one locks the user out.
    if let Err(e) = write_refreshed_credentials(home, &tokens) {
        // Still return the access token for this probe if write fails.
        eprintln!("[bondsmiths] claude credentials write failed: {e}");
    }
    Ok(tokens.access_token)
}

fn ensure_claude_access_token(home: &Path) -> Result<String, String> {
    let oauth = claude_oauth(home).ok_or_else(|| "not signed in".to_string())?;
    if !access_token_expired(oauth.expires_at_ms) {
        return Ok(oauth.access_token);
    }
    let refresh = oauth
        .refresh_token
        .ok_or_else(|| "access expired; no refresh token".to_string())?;
    refresh_claude_access_token(home, &refresh)
}

fn codex_tokens(home: &Path) -> Option<(String, Option<String>)> {
    let v = read_json_file(&home.join(".codex").join("auth.json"))?;
    let access = v
        .pointer("/tokens/access_token")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())?
        .to_string();
    let account = v
        .pointer("/tokens/account_id")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    Some((access, account))
}

// --------------- Grok credential selection (unit-tested; see issue #8) ---------------

/// A Grok credential selected deterministically from `~/.grok/auth.json`. Deliberately does
/// not derive `Debug`/`Serialize` — this must never reach a log line or the Tauri IPC surface.
#[derive(Clone)]
pub struct GrokCredential {
    pub access_token: String,
    /// Consumed by the request adapter added in issue #9 (sent as an identity header).
    #[allow(dead_code)]
    pub user_id: String,
    /// Diagnostic-only: which priority tier this candidate matched.
    #[allow(dead_code)]
    pub scope_key: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrokAuthError {
    NotSignedIn,
    MissingUserId,
    Ambiguous,
}

impl GrokAuthError {
    pub fn message(&self) -> &'static str {
        match self {
            GrokAuthError::NotSignedIn => "not signed in",
            GrokAuthError::MissingUserId => {
                "Grok login is missing a user id; run `grok login` and retry"
            }
            GrokAuthError::Ambiguous => "multiple Grok logins found; run `grok login` to reselect",
        }
    }
}

struct GrokCandidate {
    key: String,
    user_id: Option<String>,
    tier: u8,
    tier_label: &'static str,
    updated_at_ts: Option<i64>,
}

/// Issuer/scope string -> (priority tier, diagnostic label). Lower tier wins.
fn grok_credential_tier(issuer: Option<&str>) -> (u8, &'static str) {
    match issuer {
        Some(s) if s.contains("auth.x.ai") => (0, "current"),
        Some(s) if s.contains("accounts.x.ai") => (1, "legacy"),
        Some(s) if !s.is_empty() => (2, "other-xai"),
        _ => (3, "unspecified"),
    }
}

fn grok_is_api_key_mode(mode: Option<&str>) -> bool {
    mode.map(|m| m.to_ascii_lowercase())
        .is_some_and(|m| m.contains("api_key") || m.contains("apikey") || m == "key")
}

/// `Ok(true)` = expired, `Ok(false)` = not expired / no expiry set, `Err(())` = present but
/// unparseable — such a candidate must be treated as invalid, not silently kept alive.
fn grok_entry_expired(expires_at: Option<&str>, now: i64) -> Result<bool, ()> {
    match expires_at {
        None => Ok(false),
        Some(s) => {
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
                return Ok(dt.timestamp() <= now);
            }
            if let Ok(secs) = s.parse::<i64>() {
                return Ok(secs <= now);
            }
            Err(())
        }
    }
}

fn grok_str_field<'a>(entry: &'a serde_json::Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| entry.get(*k))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
}

/// One raw auth-store entry -> a ranked candidate, or `None` if unusable (no key, API-key-only
/// login, expired, or an unparseable expiry). A missing `user_id` does NOT exclude it here —
/// that's tracked separately by the caller so a `user_id`-less best-tier candidate produces an
/// actionable error instead of silently falling through to a worse one.
fn grok_candidate_from_entry(entry: &serde_json::Value, now: i64) -> Option<GrokCandidate> {
    let key = grok_str_field(entry, &["key", "access_token"])?.to_string();

    if grok_is_api_key_mode(grok_str_field(entry, &["auth_mode", "authMode", "mode"])) {
        return None;
    }

    let expires_at = grok_str_field(entry, &["expires_at", "expiresAt"]);
    match grok_entry_expired(expires_at, now) {
        Ok(true) | Err(()) => return None,
        Ok(false) => {}
    }

    let issuer = grok_str_field(entry, &["issuer", "oidc_issuer", "scope"]);
    let (tier, tier_label) = grok_credential_tier(issuer);
    let user_id = grok_str_field(entry, &["user_id", "userId"]).map(|s| s.to_string());
    let updated_at_ts = grok_str_field(entry, &["updated_at", "created_at"])
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp());

    Some(GrokCandidate {
        key,
        user_id,
        tier,
        tier_label,
        updated_at_ts,
    })
}

/// Every candidate entry in the auth store, regardless of shape: a map of `{ id: entry }`
/// (the common case), or a single flat entry at the root (legacy shape).
fn grok_all_entries(root: &serde_json::Value) -> Vec<&serde_json::Value> {
    if let Some(obj) = root.as_object() {
        let nested: Vec<&serde_json::Value> = obj.values().filter(|v| v.is_object()).collect();
        if !nested.is_empty() {
            return nested;
        }
    }
    vec![root]
}

/// Deterministically select the Grok credential to use for billing requests from the raw
/// `~/.grok/auth.json` contents. Never takes "the first entry" — candidates are ranked by
/// issuer tier (current `auth.x.ai` > legacy `accounts.x.ai` > other named xAI issuer >
/// unspecified), then by most-recently-updated; a genuine tie is a hard error rather than an
/// arbitrary pick. See issue #8.
pub fn select_grok_credential(auth_json: &str, now: i64) -> Result<GrokCredential, GrokAuthError> {
    let root: serde_json::Value =
        serde_json::from_str(auth_json).map_err(|_| GrokAuthError::NotSignedIn)?;

    let mut candidates: Vec<GrokCandidate> = Vec::new();
    // Tier of every otherwise-usable entry that's only missing user_id. Tracked by tier
    // (not just a bool) so a broken *best* candidate can't be silently shadowed by a
    // valid but lower-priority one — that would show the wrong account without warning,
    // exactly what this function exists to prevent.
    let mut missing_user_id_tiers: Vec<u8> = Vec::new();

    for entry in grok_all_entries(&root) {
        let Some(c) = grok_candidate_from_entry(entry, now) else {
            continue;
        };
        if c.user_id.is_none() {
            missing_user_id_tiers.push(c.tier);
            continue;
        }
        candidates.push(c);
    }

    let best_valid_tier = candidates.iter().map(|c| c.tier).min();
    let best_missing_uid_tier = missing_user_id_tiers.into_iter().min();

    let outranked_by_broken_entry = match (best_missing_uid_tier, best_valid_tier) {
        (Some(missing), Some(valid)) => missing < valid,
        (Some(_), None) => true,
        (None, _) => false,
    };
    if outranked_by_broken_entry {
        return Err(GrokAuthError::MissingUserId);
    }

    if candidates.is_empty() {
        return Err(GrokAuthError::NotSignedIn);
    }

    let best_tier = best_valid_tier.unwrap();
    let mut top: Vec<&GrokCandidate> = candidates.iter().filter(|c| c.tier == best_tier).collect();

    if top.len() > 1 {
        // Tie-break on most-recently-updated, if that alone disambiguates.
        if let Some(best_time) = top.iter().filter_map(|c| c.updated_at_ts).max() {
            top.retain(|c| c.updated_at_ts == Some(best_time));
        }
    }

    match top.as_slice() {
        [only] => Ok(GrokCredential {
            access_token: only.key.clone(),
            user_id: only.user_id.clone().expect("filtered above"),
            scope_key: only.tier_label,
        }),
        _ => Err(GrokAuthError::Ambiguous),
    }
}

/// File-IO wrapper: re-reads `~/.grok/auth.json` fresh on every call (so an official-CLI
/// token refresh is picked up automatically) and never writes back to it.
fn grok_credential(home: &Path) -> Result<GrokCredential, GrokAuthError> {
    let text = std::fs::read_to_string(home.join(".grok").join("auth.json"))
        .map_err(|_| GrokAuthError::NotSignedIn)?;
    select_grok_credential(&text, now_unix())
}

#[derive(Debug)]
enum HttpOutcome {
    Ok(String),
    Status(u16),
    Transport(String),
    /// Response body exceeded the caller's size cap — abandoned before full parsing.
    TooLarge,
}

fn http_get(url: &str, headers: &[(&str, &str)]) -> HttpOutcome {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(HTTP_TIMEOUT)
        .timeout(HTTP_TIMEOUT)
        .build();
    let mut req = agent.get(url);
    for (k, v) in headers {
        req = req.set(k, v);
    }
    match req.call() {
        Ok(resp) => {
            let status = resp.status();
            match resp.into_string() {
                Ok(body) if (200..300).contains(&status) => HttpOutcome::Ok(body),
                Ok(_) => HttpOutcome::Status(status),
                Err(e) => HttpOutcome::Transport(format!("body: {e}")),
            }
        }
        Err(ureq::Error::Status(code, _)) => HttpOutcome::Status(code),
        Err(e) => HttpOutcome::Transport(format!("http: {e}")),
    }
}

/// Grok-specific hardened GET, isolated from the shared `http_get` used by other
/// providers (issue #9's private-contract adapter): zero redirects (a 3xx is surfaced as
/// an opaque `Status`, never silently followed) and a hard cap on the response body so a
/// misbehaving or hostile endpoint can't force unbounded memory use. `max_bytes` is a
/// parameter (rather than always `GROK_RESPONSE_MAX_BYTES`) purely so tests can use a
/// small cap without transferring 64 KiB of fixture data.
fn grok_http_get_bounded(url: &str, headers: &[(&str, &str)], max_bytes: u64) -> HttpOutcome {
    // Never send the bearer token over plaintext. Real endpoints are https:// constants; a
    // loopback http listener is permitted solely so the size/redirect mechanics can be
    // exercised in unit tests without a TLS certificate (those requests carry no token).
    let scheme_ok = url.starts_with("https://")
        || url.starts_with("http://127.0.0.1")
        || url.starts_with("http://[::1]")
        || url.starts_with("http://localhost");
    if !scheme_ok {
        return HttpOutcome::Transport("refusing non-https url".into());
    }
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(HTTP_TIMEOUT)
        .timeout(HTTP_TIMEOUT)
        .redirects(0)
        .build();
    let mut req = agent.get(url);
    for (k, v) in headers {
        req = req.set(k, v);
    }
    let resp = match req.call() {
        Ok(resp) => resp,
        Err(ureq::Error::Status(code, _)) => return HttpOutcome::Status(code),
        Err(e) => return HttpOutcome::Transport(format!("http: {e}")),
    };
    let status = resp.status();
    if !(200..300).contains(&status) {
        return HttpOutcome::Status(status);
    }

    let mut body = Vec::new();
    if let Err(e) = resp
        .into_reader()
        .take(max_bytes + 1)
        .read_to_end(&mut body)
    {
        return HttpOutcome::Transport(format!("body: {e}"));
    }
    if body.len() as u64 > max_bytes {
        return HttpOutcome::TooLarge;
    }
    match String::from_utf8(body) {
        Ok(s) => HttpOutcome::Ok(s),
        Err(_) => HttpOutcome::Transport("body: invalid utf8".into()),
    }
}

/// Reject a header value that could inject a second header or carry unbounded data.
/// Grok header values are either fixed constants or come from `select_grok_credential`'s
/// `user_id` / a `grok --version` probe — none should ever legitimately contain a
/// newline, and a very long value is itself a sign something is wrong upstream.
fn sanitize_grok_header_value(v: &str) -> Option<&str> {
    const MAX_HEADER_VALUE_LEN: usize = 256;
    if v.is_empty() || v.len() > MAX_HEADER_VALUE_LEN {
        return None;
    }
    if v.contains(['\r', '\n']) {
        return None;
    }
    Some(v)
}

/// Best-effort `grok --version`, sanitized for use in the `x-grok-client-version` header.
/// Never fabricates a version when the binary is missing or the call fails — see issue #9
/// (ADR-006 in the originating spec): an invented "looks official" version is worse than
/// omitting the header, since it could hide a real client/server contract mismatch.
fn grok_client_version() -> Option<String> {
    use std::process::{Command, Stdio};

    // Prefer whatever `grok` resolves to on PATH; fall back to the CLI's own install
    // directory, which is not on PATH for a GUI app launched from Finder/Dock on macOS.
    let on_path = crate::paths::GROK_BIN_NAME;
    let installed = crate::paths::home()
        .join(".grok")
        .join("bin")
        .join(crate::paths::GROK_BIN_NAME);
    let program = if installed.exists() {
        installed.into_os_string()
    } else {
        on_path.into()
    };

    let mut child = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    // Bounded wait: a hung `grok` binary must not block the whole usage probe. Poll for
    // exit and, on timeout, kill the child rather than leaving it (and us) stuck.
    let deadline = Instant::now() + Duration::from_secs(3);
    let exited_ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return None,
        }
    };
    if !exited_ok {
        return None;
    }

    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut out);
    }
    let first_line = out.lines().next().unwrap_or("").trim();
    sanitize_grok_header_value(first_line).map(|s| s.to_string())
}

/// Failure classification for a Grok billing attempt — shared vocabulary for whether a
/// bounded-stale reading is later permitted (issue #10) and for what gets logged. Never
/// derived from a `detail` string; always the direct classification of the underlying
/// `HttpOutcome` / `GrokAuthError`. See issue #9.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureClass {
    /// Network/DNS/timeout, or a status the server itself flags as temporary.
    Transient,
    /// Credential rejected or absent — must not be bridged with stale data.
    Authentication,
    /// Local configuration problem (ambiguous/incomplete credential) — not the server's fault.
    Configuration,
    /// The credits endpoint's contract isn't available; the caller should try the legacy one.
    UnsupportedContract,
    /// Response too large or otherwise malformed.
    Protocol,
}

impl FailureClass {
    fn of_http_outcome(outcome: &HttpOutcome) -> Option<Self> {
        match outcome {
            HttpOutcome::Ok(_) => None,
            HttpOutcome::Status(400) | HttpOutcome::Status(404) => {
                Some(FailureClass::UnsupportedContract)
            }
            HttpOutcome::Status(401) | HttpOutcome::Status(403) => {
                Some(FailureClass::Authentication)
            }
            HttpOutcome::Status(408) | HttpOutcome::Status(429) => Some(FailureClass::Transient),
            HttpOutcome::Status(s) if *s >= 500 => Some(FailureClass::Transient),
            HttpOutcome::Status(_) => Some(FailureClass::Protocol),
            HttpOutcome::Transport(_) => Some(FailureClass::Transient),
            HttpOutcome::TooLarge => Some(FailureClass::Protocol),
        }
    }

    fn of_grok_auth_error(_e: &GrokAuthError) -> Self {
        // Every current variant (NotSignedIn / MissingUserId / Ambiguous) is a local
        // credential-configuration problem, not a transient server condition.
        FailureClass::Configuration
    }

    /// Whether a failure of this class may temporarily bridge to the last good reading as
    /// `Stale`. Authentication and Configuration must not — showing an old percentage after
    /// a 401 or an ambiguous-credential error would misrepresent a genuinely broken state.
    fn allows_stale(self) -> bool {
        matches!(
            self,
            FailureClass::Transient | FailureClass::Protocol | FailureClass::UnsupportedContract
        )
    }
}

/// A probe's result plus how its failure (if any) should be treated by the stale merge.
/// `failure` is `None` exactly when `usage.status == Ok`.
struct ProbeResult {
    usage: AgentUsage,
    failure: Option<FailureClass>,
}

/// Coarse failure classification for Claude/Codex, which don't carry the precise
/// `FailureClass` the Grok adapter produces. Preserves their prior "keep last good on a
/// fetch error" behavior (now as explicit, TTL-bounded `Stale`): only an `Error` bridges;
/// `Unknown`/`Unsupported` (e.g. "not signed in") never did and still don't.
fn coarse_probe_failure(u: &AgentUsage) -> Option<FailureClass> {
    match u.status {
        UsageStatus::Ok => None,
        UsageStatus::Error => Some(FailureClass::Transient),
        _ => Some(FailureClass::Configuration),
    }
}

fn fetch_claude_usage_body(token: &str) -> HttpOutcome {
    let auth = format!("Bearer {token}");
    http_get(
        "https://api.anthropic.com/api/oauth/usage",
        &[
            ("Accept", "application/json"),
            ("Content-Type", "application/json"),
            ("User-Agent", CLAUDE_USER_AGENT),
            ("Authorization", auth.as_str()),
            ("anthropic-beta", "oauth-2025-04-20"),
        ],
    )
}

fn probe_claude(home: &Path) -> ProbeResult {
    let usage = probe_claude_usage(home);
    ProbeResult {
        failure: coarse_probe_failure(&usage),
        usage,
    }
}

fn probe_claude_usage(home: &Path) -> AgentUsage {
    let token = match ensure_claude_access_token(home) {
        Ok(t) => t,
        Err(e) if e.contains("not signed in") => return unknown("claude", &e),
        Err(e) => return err("claude", &e),
    };

    match fetch_claude_usage_body(&token) {
        HttpOutcome::Ok(body) => {
            parse_claude_usage_json(&body).unwrap_or_else(|e| err("claude", &e))
        }
        HttpOutcome::Status(401) | HttpOutcome::Status(403) => {
            // Access token rejected — force one refresh attempt.
            let Some(oauth) = claude_oauth(home) else {
                return unknown("claude", "not signed in");
            };
            let Some(refresh) = oauth.refresh_token else {
                return err("claude", "auth expired; re-login via Claude Code");
            };
            match refresh_claude_access_token(home, &refresh) {
                Ok(new_token) => match fetch_claude_usage_body(&new_token) {
                    HttpOutcome::Ok(body) => {
                        parse_claude_usage_json(&body).unwrap_or_else(|e| err("claude", &e))
                    }
                    HttpOutcome::Status(s) => err("claude", &format!("status {s} after refresh")),
                    HttpOutcome::Transport(e) => err("claude", &e),
                    HttpOutcome::TooLarge => err("claude", "response too large"),
                },
                Err(_) => err("claude", "auth expired; re-login via Claude Code"),
            }
        }
        HttpOutcome::Status(429) => err("claude", "rate limited (retry later)"),
        HttpOutcome::Status(s) => err("claude", &format!("status {s}")),
        HttpOutcome::Transport(e) => err("claude", &e),
        HttpOutcome::TooLarge => err("claude", "response too large"),
    }
}

fn probe_codex(home: &Path) -> ProbeResult {
    let usage = probe_codex_usage(home);
    ProbeResult {
        failure: coarse_probe_failure(&usage),
        usage,
    }
}

fn probe_codex_usage(home: &Path) -> AgentUsage {
    let Some((access, account)) = codex_tokens(home) else {
        return unknown("codex", "not signed in");
    };
    let auth = format!("Bearer {access}");
    let mut headers: Vec<(&str, &str)> = vec![
        ("Accept", "application/json"),
        ("User-Agent", CODEX_USER_AGENT),
        ("Authorization", auth.as_str()),
    ];
    if let Some(ref acc) = account {
        headers.push(("ChatGPT-Account-Id", acc.as_str()));
    }
    match http_get("https://chatgpt.com/backend-api/wham/usage", &headers) {
        HttpOutcome::Ok(body) => {
            parse_codex_wham_usage_json(&body).unwrap_or_else(|e| err("codex", &e))
        }
        HttpOutcome::Status(s) => err("codex", &format!("status {s}")),
        HttpOutcome::Transport(e) => err("codex", &e),
        HttpOutcome::TooLarge => err("codex", "response too large"),
    }
}

/// Turn one Grok billing HTTP outcome into `AgentUsage` — either the parsed body or a
/// sanitized error. Shared by the primary credits request and the legacy fallback so the
/// two call sites in `probe_grok` don't duplicate the same status/transport handling.
fn interpret_grok_billing_outcome(outcome: HttpOutcome) -> AgentUsage {
    match outcome {
        HttpOutcome::Ok(body) => parse_grok_billing_json(&body).unwrap_or_else(|e| err("grok", &e)),
        HttpOutcome::Status(401) | HttpOutcome::Status(403) => {
            err("grok", "auth expired; re-login via Grok Build (`grok`)")
        }
        HttpOutcome::Status(429) => err("grok", "rate limited (retry later)"),
        HttpOutcome::Status(s) => err("grok", &format!("status {s}")),
        HttpOutcome::Transport(e) => err("grok", &e),
        HttpOutcome::TooLarge => err("grok", "response too large"),
    }
}

fn probe_grok(home: &Path) -> ProbeResult {
    let credential = match grok_credential(home) {
        Ok(c) => c,
        Err(e) => {
            return ProbeResult {
                usage: unknown("grok", e.message()),
                failure: Some(FailureClass::of_grok_auth_error(&e)),
            }
        }
    };

    let auth = format!("Bearer {}", credential.access_token);
    // Identity headers required by the upstream billing contract (see the module-level
    // provenance note). user_id comes from the selected credential; everything else is a
    // fixed constant except the optional, never-faked client version.
    let mut headers: Vec<(&str, &str)> = vec![
        ("Accept", "application/json"),
        ("User-Agent", GROK_USER_AGENT),
        ("Authorization", auth.as_str()),
        ("X-XAI-Token-Auth", GROK_TOKEN_AUTH_VALUE),
        (GROK_CLIENT_MODE_HEADER, GROK_CLIENT_MODE_VALUE),
    ];
    if let Some(uid) = sanitize_grok_header_value(&credential.user_id) {
        headers.push(("x-userid", uid));
    }
    let client_version = grok_client_version();
    if let Some(ref ver) = client_version {
        headers.push(("x-grok-client-version", ver));
    }

    let primary =
        grok_http_get_bounded(GROK_BILLING_CREDITS_URL, &headers, GROK_RESPONSE_MAX_BYTES);
    // Credits endpoint contract not supported (older account/build) — fall back once.
    // Every other outcome (401/403/429/5xx/timeout/too-large) resolves without a retry.
    let outcome = if matches!(primary, HttpOutcome::Status(400) | HttpOutcome::Status(404)) {
        grok_http_get_bounded(GROK_BILLING_LEGACY_URL, &headers, GROK_RESPONSE_MAX_BYTES)
    } else {
        primary
    };

    let http_failure = FailureClass::of_http_outcome(&outcome);
    let usage = interpret_grok_billing_outcome(outcome);
    // A 2xx body that failed to parse is a protocol failure, not a success.
    let failure = if usage.status == UsageStatus::Ok {
        None
    } else {
        http_failure.or(Some(FailureClass::Protocol))
    };
    ProbeResult { usage, failure }
}

/// A human-readable, secret-free note for a stale reading, built from the current probe's
/// already-sanitized `detail` (provider `err()`/`unknown()` details never contain tokens).
fn sanitized_stale_detail(current: &AgentUsage) -> String {
    let reason = current.detail.as_deref().unwrap_or("fetch failed");
    format!("stale — last update kept; current fetch: {reason}")
}

/// Freshness decision for a single provider, per issue #10. Pure: time is injected so the
/// TTL boundary is testable without sleeping. A fresh success always wins. Otherwise, only a
/// stale-eligible failure (transient/protocol/unsupported-contract) may bridge to the prior
/// reading, and only while that reading's *own* last-success time is within `STALE_TTL` —
/// the bridged copy keeps the original `fetched_at`, so repeated failures can't refresh the
/// window. Authentication/configuration failures never bridge.
fn merge_agent_usage_at(
    previous: Option<&AgentUsage>,
    current: AgentUsage,
    failure_class: Option<FailureClass>,
    now_unix: i64,
) -> AgentUsage {
    if current.status == UsageStatus::Ok {
        return current;
    }
    if failure_class.map(FailureClass::allows_stale) != Some(true) {
        return current;
    }
    let Some(old) = previous else {
        return current;
    };
    let has_value =
        matches!(old.status, UsageStatus::Ok | UsageStatus::Stale) && old.primary_pct.is_some();
    let within_ttl = now_unix.saturating_sub(old.fetched_at) <= STALE_TTL.as_secs() as i64;
    if has_value && within_ttl {
        let mut stale = old.clone();
        stale.status = UsageStatus::Stale;
        stale.detail = Some(sanitized_stale_detail(&current));
        // NB: fetched_at is intentionally preserved from `old` (the last real success).
        return stale;
    }
    current
}

fn fetch_fresh(prev: Option<&UsageSnapshot>, now_unix: i64) -> UsageSnapshot {
    let home = match home_dir() {
        Some(h) => h,
        None => {
            return UsageSnapshot {
                agents: vec![
                    unknown("claude", "no home"),
                    unknown("codex", "no home"),
                    unknown("grok", "no home"),
                ],
            };
        }
    };

    // Sequential probes with short timeouts; total budget ~24s worst case. Each carries its
    // own FailureClass so the stale merge is decided per-provider.
    let probes = [probe_claude(&home), probe_codex(&home), probe_grok(&home)];

    let agents = probes
        .into_iter()
        .map(|pr| {
            let previous = prev.and_then(|p| p.agents.iter().find(|a| a.source == pr.usage.source));
            merge_agent_usage_at(previous, pr.usage, pr.failure, now_unix)
        })
        .collect();

    UsageSnapshot { agents }
}

/// Cached usage snapshot for the pill UI. The cache is a request throttle only (`CACHE_TTL`);
/// per-provider freshness / stale bounding lives entirely in `merge_agent_usage_at`.
pub fn get_usage_snapshot() -> UsageSnapshot {
    {
        let guard = CACHE.lock();
        if let Some(c) = guard.as_ref() {
            if c.at.elapsed() < CACHE_TTL {
                return c.snap.clone();
            }
        }
    }

    let prev = CACHE.lock().as_ref().map(|c| c.snap.clone());
    let snap = fetch_fresh(prev.as_ref(), now_unix());

    *CACHE.lock() = Some(Cache {
        at: Instant::now(),
        snap: snap.clone(),
    });
    snap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_from_used_math() {
        assert!((remaining_from_used(0.0) - 100.0).abs() < 1e-6);
        assert!((remaining_from_used(93.0) - 7.0).abs() < 1e-6);
        assert!((remaining_from_used(100.0) - 0.0).abs() < 1e-6);
        assert!((remaining_from_used(120.0) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn remaining_from_amount_math() {
        assert!((remaining_from_amount(0.0, 100.0) - 100.0).abs() < 1e-6);
        assert!((remaining_from_amount(25.0, 100.0) - 75.0).abs() < 1e-6);
        assert!((remaining_from_amount(150.0, 100.0) - 0.0).abs() < 1e-6);
        assert!((remaining_from_amount(10.0, 0.0) - 0.0).abs() < 1e-6);
    }

    // --- legacy monthly fallback (no creditUsagePercent in the response) ---

    #[test]
    fn parse_grok_billing_sample() {
        let body = r#"{
          "config": {
            "monthlyLimit": {"val": 15000},
            "used": {"val": 3000},
            "onDemandCap": {"val": 0},
            "billingPeriodStart": "2026-07-01T00:00:00+00:00",
            "billingPeriodEnd": "2026-08-01T00:00:00+00:00"
          }
        }"#;
        let u = parse_grok_billing_json(body).unwrap();
        assert_eq!(u.source, "grok");
        assert_eq!(u.status, UsageStatus::Ok);
        assert!((u.primary_pct.unwrap() - 80.0).abs() < 1e-6);
        // Legacy pool is always canonicalized as "monthly" — never "30d" and never "weekly".
        assert_eq!(u.windows[0].label, "monthly");
        assert_eq!(
            u.windows[0].resets_at.as_deref(),
            Some("2026-08-01T00:00:00+00:00")
        );
        assert!(
            u.detail.is_some(),
            "legacy fallback must be explicitly labeled in detail"
        );
    }

    #[test]
    fn parse_grok_legacy_monthly_3000_of_15000_is_80_percent() {
        // Exact fixture from the spec: used=3000, limit=15000 -> 80% remaining, monthly.
        let body = r#"{
          "config": {
            "monthlyLimit": {"val": 15000},
            "used": {"val": 3000},
            "billingPeriodEnd": "2026-07-31T00:00:00Z"
          }
        }"#;
        let u = parse_grok_billing_json(body).unwrap();
        assert_eq!(u.windows[0].label, "monthly");
        assert!((u.primary_pct.unwrap() - 80.0).abs() < 1e-6);
    }

    #[test]
    fn parse_grok_over_limit_is_zero() {
        let body = r#"{
          "config": {
            "monthlyLimit": {"val": 15000},
            "used": {"val": 18277},
            "billingPeriodEnd": "2026-08-01T00:00:00+00:00"
          }
        }"#;
        let u = parse_grok_billing_json(body).unwrap();
        assert!((u.primary_pct.unwrap() - 0.0).abs() < 1e-6);
    }

    #[test]
    fn parse_grok_legacy_denominator_edge_cases_never_panic() {
        let cases: &[(&str, bool)] = &[
            // (body, expect_ok)
            (
                r#"{"config":{"monthlyLimit":{"val":0},"used":{"val":5},"billingPeriodEnd":"x"}}"#,
                true,
            ),
            (
                r#"{"config":{"monthlyLimit":{"val":-100},"used":{"val":5},"billingPeriodEnd":"x"}}"#,
                true,
            ),
            (
                r#"{"config":{"used":{"val":5},"billingPeriodEnd":"x"}}"#,
                false,
            ),
            (
                r#"{"config":{"monthlyLimit":{"val":100},"billingPeriodEnd":"x"}}"#,
                false,
            ),
            (
                r#"{"config":{"monthlyLimit":{"val":"lots"},"used":{"val":5}}}"#,
                false,
            ),
            (
                r#"{"config":{"monthlyLimit":{"val":100},"used":{"val":250}}}"#,
                true,
            ),
        ];
        for (body, expect_ok) in cases {
            let result = parse_grok_billing_json(body);
            assert_eq!(result.is_ok(), *expect_ok, "body={body}");
            if let Ok(u) = result {
                assert!(u.primary_pct.unwrap().is_finite());
                assert!((0.0..=100.0).contains(&u.primary_pct.unwrap()));
            }
        }
    }

    // --- current-period credits schema (preferred) ---

    #[test]
    fn parse_grok_weekly_credits_42_5_percent_used() {
        let body = r#"{
          "config": {
            "creditUsagePercent": 42.5,
            "currentPeriod": {
              "type": "USAGE_PERIOD_TYPE_WEEKLY",
              "start": "2026-06-01T00:00:00Z",
              "end": "2026-06-08T00:00:00Z"
            }
          }
        }"#;
        let u = parse_grok_billing_json(body).unwrap();
        assert_eq!(u.windows[0].label, "weekly");
        assert!((u.primary_pct.unwrap() - 57.5).abs() < 1e-6);
        assert_eq!(
            u.windows[0].resets_at.as_deref(),
            Some("2026-06-08T00:00:00Z")
        );
        assert!(u.detail.is_none());
    }

    #[test]
    fn parse_grok_credits_boundary_values() {
        let zero_used = r#"{"config":{"creditUsagePercent":0,"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY"}}}"#;
        let full_used = r#"{"config":{"creditUsagePercent":100,"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY"}}}"#;
        assert!(
            (parse_grok_billing_json(zero_used)
                .unwrap()
                .primary_pct
                .unwrap()
                - 100.0)
                .abs()
                < 1e-6
        );
        assert!(
            (parse_grok_billing_json(full_used)
                .unwrap()
                .primary_pct
                .unwrap()
                - 0.0)
                .abs()
                < 1e-6
        );
    }

    #[test]
    fn parse_grok_credits_rejects_invalid_percent() {
        let cases = [
            r#"{"config":{"creditUsagePercent":-0.1}}"#,
            r#"{"config":{"creditUsagePercent":100.1}}"#,
            r#"{"config":{"creditUsagePercent":"forty"}}"#,
            r#"{"config":{"creditUsagePercent":null}}"#,
        ];
        for body in cases {
            assert!(parse_grok_billing_json(body).is_err(), "body={body}");
        }
    }

    #[test]
    fn valid_credit_pct_rejects_non_finite() {
        assert!(!valid_credit_pct(f64::NAN));
        assert!(!valid_credit_pct(f64::INFINITY));
        assert!(!valid_credit_pct(f64::NEG_INFINITY));
        assert!(!valid_credit_pct(-0.1));
        assert!(!valid_credit_pct(100.1));
        assert!(valid_credit_pct(0.0));
        assert!(valid_credit_pct(100.0));
    }

    #[test]
    fn parse_grok_unknown_period_type_is_not_guessed_as_weekly() {
        let body = r#"{
          "config": {
            "creditUsagePercent": 30,
            "currentPeriod": {"type": "USAGE_PERIOD_TYPE_UNSPECIFIED"}
          }
        }"#;
        let u = parse_grok_billing_json(body).unwrap();
        assert_eq!(u.windows[0].label, "usage");
        assert!((u.primary_pct.unwrap() - 70.0).abs() < 1e-6);
        assert!(u.detail.is_some());

        let missing_period = r#"{"config":{"creditUsagePercent":30}}"#;
        let u2 = parse_grok_billing_json(missing_period).unwrap();
        assert_eq!(u2.windows[0].label, "usage");
    }

    #[test]
    fn parse_grok_new_field_wins_over_legacy_when_both_present() {
        // credits=80 used -> 20% remaining; legacy would say 80% remaining. New field must win.
        let body = r#"{
          "config": {
            "creditUsagePercent": 80,
            "currentPeriod": {
              "type": "USAGE_PERIOD_TYPE_WEEKLY",
              "end": "2026-06-08T00:00:00Z"
            },
            "monthlyLimit": {"val": 10000},
            "used": {"val": 2000}
          }
        }"#;
        let u = parse_grok_billing_json(body).unwrap();
        assert_eq!(u.windows[0].label, "weekly");
        assert!((u.primary_pct.unwrap() - 20.0).abs() < 1e-6);
    }

    #[test]
    fn parse_claude_sample() {
        let body = r#"{
          "five_hour": {"utilization": 10.0, "resets_at": "2026-07-20T12:00:00Z"},
          "seven_day": {"utilization": 40.0, "resets_at": "2026-07-22T02:00:00Z"}
        }"#;
        let u = parse_claude_usage_json(body).unwrap();
        assert_eq!(u.source, "claude");
        assert_eq!(u.status, UsageStatus::Ok);
        assert!((u.primary_pct.unwrap() - 90.0).abs() < 1e-6);
        assert_eq!(u.windows.len(), 2);
        assert_eq!(u.windows[0].label, "5h");
        assert!((u.windows[1].remaining_pct - 60.0).abs() < 1e-6);
    }

    /// The macOS Keychain entry ("Claude Code-credentials") holds exactly this
    /// shape — pins it against drift in `claude_oauth_from_value`, since the two
    /// are maintained in different files and nothing else would catch a rename.
    #[test]
    fn claude_oauth_from_value_reads_the_keychain_entry_shape() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{
              "claudeAiOauth": {
                "accessToken": "sk-ant-oat-fake",
                "refreshToken": "sk-ant-ort-fake",
                "expiresAt": 1771609401511,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max",
                "rateLimitTier": "default_claude_ai"
              }
            }"#,
        )
        .unwrap();
        let oauth = claude_oauth_from_value(&v).expect("parses");
        assert_eq!(oauth.access_token, "sk-ant-oat-fake");
        assert_eq!(oauth.refresh_token.as_deref(), Some("sk-ant-ort-fake"));
        assert_eq!(oauth.expires_at_ms, Some(1771609401511));
    }

    #[test]
    fn parse_codex_sample() {
        let body = r#"{
          "rate_limit": {
            "primary_window": {
              "used_percent": 10,
              "limit_window_seconds": 604800
            },
            "secondary_window": {
              "used_percent": 25,
              "limit_window_seconds": 18000
            }
          }
        }"#;
        let u = parse_codex_wham_usage_json(body).unwrap();
        assert_eq!(u.source, "codex");
        // prefers 5h (secondary in this sample)
        assert!((u.primary_pct.unwrap() - 75.0).abs() < 1e-6);
        assert!(u.windows.iter().any(|w| w.label == "5h"));
        assert!(u.windows.iter().any(|w| w.label == "weekly"));
    }

    #[test]
    fn parse_rejects_empty() {
        assert!(parse_claude_usage_json("{}").is_err());
        assert!(parse_codex_wham_usage_json("{}").is_err());
    }

    #[test]
    fn parse_oauth_token_sample() {
        let body = r#"{
          "token_type": "Bearer",
          "access_token": "sk-ant-oat01-aaa",
          "expires_in": 28800,
          "refresh_token": "sk-ant-ort01-bbb",
          "refresh_token_expires_in": 2592000
        }"#;
        let t = parse_oauth_token_response(body).unwrap();
        assert_eq!(t.access_token, "sk-ant-oat01-aaa");
        assert_eq!(t.refresh_token.as_deref(), Some("sk-ant-ort01-bbb"));
        assert_eq!(t.expires_in, Some(28800));
        assert_eq!(t.refresh_token_expires_in, Some(2592000));
    }

    #[test]
    fn access_token_expiry_helper() {
        assert!(access_token_expired(Some(now_unix_ms() - 1000)));
        assert!(!access_token_expired(Some(now_unix_ms() + 3_600_000)));
        assert!(!access_token_expired(None));
    }

    // --- stale / freshness merge (issue #10) ---

    const T0: i64 = 1_800_000_000;
    const TTL: i64 = 30 * 60;

    fn ok_reading(source: &str, pct: f64, fetched_at: i64) -> AgentUsage {
        AgentUsage {
            source: source.into(),
            status: UsageStatus::Ok,
            primary_pct: Some(pct),
            windows: vec![UsageWindow {
                label: "weekly".into(),
                remaining_pct: pct,
                resets_at: None,
            }],
            detail: None,
            fetched_at,
        }
    }

    #[test]
    fn merge_fresh_ok_always_wins_and_replaces_stale() {
        let prev = ok_reading("grok", 42.0, T0);
        let fresh = ok_reading("grok", 88.0, T0 + 60);
        let m = merge_agent_usage_at(Some(&prev), fresh, None, T0 + 60);
        assert_eq!(m.status, UsageStatus::Ok);
        assert!((m.primary_pct.unwrap() - 88.0).abs() < 1e-6);
    }

    #[test]
    fn merge_transient_within_ttl_becomes_stale_keeping_last_success_time() {
        let prev = ok_reading("grok", 42.0, T0);
        let cur = err("grok", "status 500");
        let m = merge_agent_usage_at(
            Some(&prev),
            cur,
            Some(FailureClass::Transient),
            T0 + 10 * 60,
        );
        assert_eq!(m.status, UsageStatus::Stale);
        assert!((m.primary_pct.unwrap() - 42.0).abs() < 1e-6);
        assert_eq!(
            m.fetched_at, T0,
            "stale must keep the last real success time"
        );
        assert!(m.detail.as_deref().unwrap_or("").contains("stale"));
    }

    #[test]
    fn merge_ttl_boundary_is_inclusive_at_exactly_ttl_and_expires_one_second_later() {
        let prev = ok_reading("grok", 42.0, T0);
        // Exactly at TTL: still Stale (inclusive boundary).
        let at_ttl = merge_agent_usage_at(
            Some(&prev),
            err("grok", "status 500"),
            Some(FailureClass::Transient),
            T0 + TTL,
        );
        assert_eq!(at_ttl.status, UsageStatus::Stale);
        // One second past TTL: Error, old percentage dropped.
        let past_ttl = merge_agent_usage_at(
            Some(&prev),
            err("grok", "status 500"),
            Some(FailureClass::Transient),
            T0 + TTL + 1,
        );
        assert_eq!(past_ttl.status, UsageStatus::Error);
        assert!(past_ttl.primary_pct.is_none());
    }

    #[test]
    fn merge_stale_does_not_refresh_its_own_window() {
        // A prior Stale reading (last success at T0) keeps failing. Even though the Stale
        // entry itself was produced at T0+10m and re-cached, the TTL is measured from the
        // preserved fetched_at (T0), so at T0+31m it expires to Error — no self-renewal.
        let mut stale = ok_reading("grok", 42.0, T0);
        stale.status = UsageStatus::Stale;
        let m = merge_agent_usage_at(
            Some(&stale),
            err("grok", "status 500"),
            Some(FailureClass::Transient),
            T0 + TTL + 60,
        );
        assert_eq!(m.status, UsageStatus::Error);
        assert!(m.primary_pct.is_none());
    }

    #[test]
    fn merge_recache_does_not_extend_stale_window_scripted_timeline() {
        // Literal spec timeline: success at T0; transient failure at T0+10m produces Stale
        // (this is what gets re-cached, e.g. at T0+12m); a further failure at T0+31m, using
        // that re-cached Stale as `previous`, must still expire to Error because the TTL is
        // measured from the preserved original fetched_at (T0), not the re-cache time.
        let orig = ok_reading("grok", 42.0, T0);
        let stale_at_10 = merge_agent_usage_at(
            Some(&orig),
            err("grok", "status 500"),
            Some(FailureClass::Transient),
            T0 + 10 * 60,
        );
        assert_eq!(stale_at_10.status, UsageStatus::Stale);
        assert_eq!(stale_at_10.fetched_at, T0);

        let at_31 = merge_agent_usage_at(
            Some(&stale_at_10),
            err("grok", "status 500"),
            Some(FailureClass::Transient),
            T0 + 31 * 60,
        );
        assert_eq!(at_31.status, UsageStatus::Error);
        assert!(at_31.primary_pct.is_none());
    }

    #[test]
    fn merge_auth_and_config_failures_never_reuse_stale() {
        let prev = ok_reading("grok", 42.0, T0);
        for class in [FailureClass::Authentication, FailureClass::Configuration] {
            let m = merge_agent_usage_at(
                Some(&prev),
                err("grok", "auth expired"),
                Some(class),
                T0 + 60, // well within TTL
            );
            assert_eq!(
                m.status,
                UsageStatus::Error,
                "class {class:?} must not bridge"
            );
            assert!(m.primary_pct.is_none());
        }
    }

    #[test]
    fn merge_without_prior_reading_returns_the_current_failure() {
        let m = merge_agent_usage_at(
            None,
            err("grok", "status 500"),
            Some(FailureClass::Transient),
            T0,
        );
        assert_eq!(m.status, UsageStatus::Error);
    }

    #[test]
    fn merge_is_per_provider_independent() {
        // A healthy claude does not keep grok's stale window alive: the merge is called
        // per-provider against that provider's own previous reading only.
        let prev_grok = ok_reading("grok", 42.0, T0);
        // Grok fails past TTL while (elsewhere) claude keeps succeeding.
        let grok_expired = merge_agent_usage_at(
            Some(&prev_grok),
            err("grok", "status 500"),
            Some(FailureClass::Transient),
            T0 + TTL + 300,
        );
        assert_eq!(grok_expired.status, UsageStatus::Error);
    }

    // --- Grok credential selection (issue #8) ---

    const NOW: i64 = 1_800_000_000; // fixed reference instant for all fixtures below

    /// The auth store root is itself the map of `{ id: entry }` — no extra wrapper key.
    /// This just documents that expectation at each call site.
    fn grok_fixture(root_json: &str) -> String {
        root_json.to_string()
    }

    /// `GrokCredential` deliberately doesn't derive `Debug` (it holds an access token), so
    /// `Result::unwrap_err` can't be used directly — it requires `T: Debug`. This extracts
    /// the error without ever formatting the `Ok` side.
    fn expect_grok_err(r: Result<GrokCredential, GrokAuthError>) -> GrokAuthError {
        match r {
            Err(e) => e,
            Ok(_) => panic!("expected an error, got a credential"),
        }
    }

    #[test]
    fn select_grok_credential_1_legacy_first_but_expired_is_skipped() {
        let auth = grok_fixture(
            r#"{
              "a": {"key": "legacy-tok", "user_id": "u-legacy", "issuer": "https://accounts.x.ai/sign-in", "expires_at": "2020-01-01T00:00:00Z"},
              "b": {"key": "current-tok", "user_id": "u-current", "issuer": "https://auth.x.ai"}
            }"#,
        );
        let c = select_grok_credential(&auth, NOW).unwrap();
        assert_eq!(c.access_token, "current-tok");
        assert_eq!(c.user_id, "u-current");
    }

    #[test]
    fn select_grok_credential_2_current_issuer_wins_over_legacy() {
        let auth = grok_fixture(
            r#"{
              "a": {"key": "legacy-tok", "user_id": "u-legacy", "issuer": "https://accounts.x.ai/sign-in"},
              "b": {"key": "current-tok", "user_id": "u-current", "issuer": "https://auth.x.ai"}
            }"#,
        );
        let c = select_grok_credential(&auth, NOW).unwrap();
        assert_eq!(c.access_token, "current-tok");
    }

    #[test]
    fn select_grok_credential_3_selection_is_independent_of_map_order() {
        let forward = grok_fixture(
            r#"{
              "a": {"key": "legacy-tok", "user_id": "u-legacy", "issuer": "https://accounts.x.ai/sign-in"},
              "b": {"key": "current-tok", "user_id": "u-current", "issuer": "https://auth.x.ai"}
            }"#,
        );
        let reversed = grok_fixture(
            r#"{
              "b": {"key": "current-tok", "user_id": "u-current", "issuer": "https://auth.x.ai"},
              "a": {"key": "legacy-tok", "user_id": "u-legacy", "issuer": "https://accounts.x.ai/sign-in"}
            }"#,
        );
        let c1 = select_grok_credential(&forward, NOW).unwrap();
        let c2 = select_grok_credential(&reversed, NOW).unwrap();
        assert_eq!(c1.access_token, c2.access_token);
        assert_eq!(c1.access_token, "current-tok");
    }

    #[test]
    fn select_grok_credential_4_missing_user_id_on_the_only_candidate_is_actionable() {
        let auth = grok_fixture(r#"{"a": {"key": "current-tok", "issuer": "https://auth.x.ai"}}"#);
        let e = expect_grok_err(select_grok_credential(&auth, NOW));
        assert_eq!(e, GrokAuthError::MissingUserId);
        assert!(e.message().contains("grok login"));
    }

    #[test]
    fn select_grok_credential_4b_broken_best_tier_is_not_silently_shadowed_by_a_worse_valid_one() {
        // The current-issuer entry (best tier) is missing user_id; a fully-valid legacy
        // entry exists too. Falling back to the legacy account here would silently show
        // the wrong account's usage — must error instead.
        let auth = grok_fixture(
            r#"{
              "a": {"key": "current-tok", "issuer": "https://auth.x.ai"},
              "b": {"key": "legacy-tok", "user_id": "u-legacy", "issuer": "https://accounts.x.ai/sign-in"}
            }"#,
        );
        let e = expect_grok_err(select_grok_credential(&auth, NOW));
        assert_eq!(e, GrokAuthError::MissingUserId);
    }

    #[test]
    fn select_grok_credential_4c_broken_lower_tier_does_not_block_a_valid_best_tier() {
        // Inverse of 4b: the *legacy* entry is missing user_id, but the current-issuer
        // entry is fully valid. The broken entry is worse-tier, so it must not block
        // selecting the good one.
        let auth = grok_fixture(
            r#"{
              "a": {"key": "legacy-tok", "issuer": "https://accounts.x.ai/sign-in"},
              "b": {"key": "current-tok", "user_id": "u-current", "issuer": "https://auth.x.ai"}
            }"#,
        );
        let c = select_grok_credential(&auth, NOW).unwrap();
        assert_eq!(c.access_token, "current-tok");
    }

    #[test]
    fn select_grok_credential_5_api_key_entry_is_excluded_in_favor_of_oidc() {
        let auth = grok_fixture(
            r#"{
              "a": {"key": "apikey-tok", "user_id": "u-key", "auth_mode": "api_key"},
              "b": {"key": "oidc-tok", "user_id": "u-oidc", "issuer": "https://auth.x.ai"}
            }"#,
        );
        let c = select_grok_credential(&auth, NOW).unwrap();
        assert_eq!(c.access_token, "oidc-tok");
    }

    #[test]
    fn select_grok_credential_6_true_tie_is_ambiguous_not_arbitrary() {
        let auth = grok_fixture(
            r#"{
              "a": {"key": "tok-a", "user_id": "u-a", "issuer": "https://auth.x.ai"},
              "b": {"key": "tok-b", "user_id": "u-b", "issuer": "https://auth.x.ai"}
            }"#,
        );
        let e = expect_grok_err(select_grok_credential(&auth, NOW));
        assert_eq!(e, GrokAuthError::Ambiguous);
    }

    #[test]
    fn select_grok_credential_6b_tie_broken_by_most_recently_updated() {
        let auth = grok_fixture(
            r#"{
              "a": {"key": "tok-a", "user_id": "u-a", "issuer": "https://auth.x.ai", "updated_at": "2026-01-01T00:00:00Z"},
              "b": {"key": "tok-b", "user_id": "u-b", "issuer": "https://auth.x.ai", "updated_at": "2026-06-01T00:00:00Z"}
            }"#,
        );
        let c = select_grok_credential(&auth, NOW).unwrap();
        assert_eq!(c.access_token, "tok-b");
    }

    #[test]
    fn select_grok_credential_7_malformed_expires_at_invalidates_candidate() {
        let auth = grok_fixture(
            r#"{
              "a": {"key": "bad-tok", "user_id": "u-bad", "issuer": "https://auth.x.ai", "expires_at": "not-a-date"},
              "b": {"key": "good-tok", "user_id": "u-good", "issuer": "https://accounts.x.ai/sign-in"}
            }"#,
        );
        let c = select_grok_credential(&auth, NOW).unwrap();
        assert_eq!(c.access_token, "good-tok");
    }

    #[test]
    fn select_grok_credential_8_root_flat_shape_is_treated_as_one_entry() {
        let auth = r#"{"key": "flat-tok", "user_id": "u-flat", "issuer": "https://auth.x.ai"}"#;
        let c = select_grok_credential(auth, NOW).unwrap();
        assert_eq!(c.access_token, "flat-tok");
        assert_eq!(c.user_id, "u-flat");
    }

    #[test]
    fn select_grok_credential_no_entries_is_not_signed_in() {
        let auth = grok_fixture("{}");
        let e = expect_grok_err(select_grok_credential(&auth, NOW));
        assert_eq!(e, GrokAuthError::NotSignedIn);
    }

    #[test]
    fn select_grok_credential_errors_never_leak_the_secret_canary() {
        let canary = "sk-CANARY-super-secret-token-do-not-leak";
        let auth = grok_fixture(&format!(
            r#"{{"a": {{"key": "{canary}", "issuer": "https://auth.x.ai", "expires_at": "garbage"}}}}"#
        ));
        let e = expect_grok_err(select_grok_credential(&auth, NOW));
        assert!(!e.message().contains(canary));
        assert!(!format!("{e:?}").contains(canary));
    }

    #[test]
    fn select_grok_credential_ambiguous_error_never_leaks_a_user_id_canary() {
        let uid_canary = "user_CANARY-do-not-leak-this-id";
        let auth = grok_fixture(&format!(
            r#"{{
              "a": {{"key": "tok-a", "user_id": "{uid_canary}", "issuer": "https://auth.x.ai"}},
              "b": {{"key": "tok-b", "user_id": "u-b", "issuer": "https://auth.x.ai"}}
            }}"#
        ));
        let e = expect_grok_err(select_grok_credential(&auth, NOW));
        assert_eq!(e, GrokAuthError::Ambiguous);
        assert!(!e.message().contains(uid_canary));
        assert!(!format!("{e:?}").contains(uid_canary));
    }

    // --- Grok request adapter hardening (issue #9) ---

    #[test]
    fn sanitize_grok_header_value_rejects_injection_and_bounds_length() {
        assert_eq!(sanitize_grok_header_value("user-123"), Some("user-123"));
        // CRLF / bare newline / bare CR — header-injection vectors.
        assert_eq!(sanitize_grok_header_value("a\r\nX-Evil: 1"), None);
        assert_eq!(sanitize_grok_header_value("a\nb"), None);
        assert_eq!(sanitize_grok_header_value("a\rb"), None);
        // Empty and over-long.
        assert_eq!(sanitize_grok_header_value(""), None);
        assert_eq!(sanitize_grok_header_value(&"x".repeat(257)), None);
        assert!(sanitize_grok_header_value(&"x".repeat(256)).is_some());
    }

    #[test]
    fn failure_class_maps_outcomes_without_reading_detail_strings() {
        use FailureClass::*;
        let cases: &[(HttpOutcome, Option<FailureClass>)] = &[
            (HttpOutcome::Ok("body".into()), None),
            (HttpOutcome::Status(400), Some(UnsupportedContract)),
            (HttpOutcome::Status(404), Some(UnsupportedContract)),
            (HttpOutcome::Status(401), Some(Authentication)),
            (HttpOutcome::Status(403), Some(Authentication)),
            (HttpOutcome::Status(408), Some(Transient)),
            (HttpOutcome::Status(429), Some(Transient)),
            (HttpOutcome::Status(500), Some(Transient)),
            (HttpOutcome::Status(503), Some(Transient)),
            (HttpOutcome::Status(418), Some(Protocol)),
            (HttpOutcome::Transport("dns".into()), Some(Transient)),
            (HttpOutcome::TooLarge, Some(Protocol)),
        ];
        for (outcome, expected) in cases {
            assert_eq!(
                FailureClass::of_http_outcome(outcome),
                *expected,
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn failure_class_treats_all_auth_errors_as_configuration() {
        for e in [
            GrokAuthError::NotSignedIn,
            GrokAuthError::MissingUserId,
            GrokAuthError::Ambiguous,
        ] {
            assert_eq!(
                FailureClass::of_grok_auth_error(&e),
                FailureClass::Configuration
            );
        }
    }

    #[test]
    fn grok_bounded_get_transport_error_does_not_echo_header_values() {
        // Nothing is listening on this reserved port → a Transport error. A passed header
        // value (here a fake token canary) must never appear in the sanitized error string.
        let canary = "sk-CANARY-header-token-do-not-leak";
        let outcome =
            grok_http_get_bounded("http://127.0.0.1:1", &[("Authorization", canary)], 1024);
        if let HttpOutcome::Transport(e) = &outcome {
            assert!(!e.contains(canary), "transport error leaked a header value");
        }
    }

    #[test]
    fn grok_bounded_get_refuses_non_https_public_url() {
        let outcome = grok_http_get_bounded("http://cli-chat-proxy.grok.com/v1/billing", &[], 1024);
        assert!(matches!(outcome, HttpOutcome::Transport(_)));
    }

    #[test]
    fn grok_too_large_outcome_becomes_a_sanitized_error_not_a_parse() {
        let u = interpret_grok_billing_outcome(HttpOutcome::TooLarge);
        assert_eq!(u.status, UsageStatus::Error);
        assert_eq!(u.source, "grok");
        assert!(u.primary_pct.is_none());
    }

    #[test]
    fn grok_bounded_get_rejects_oversized_body_from_a_local_server() {
        // Spin a one-shot loopback server that returns a body larger than the tiny cap.
        use std::io::Write as _;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let payload = "x".repeat(5000);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let url = format!("http://127.0.0.1:{port}/billing");
        let outcome = grok_http_get_bounded(&url, &[("Accept", "application/json")], 1024);
        let _ = handle.join();
        assert!(
            matches!(outcome, HttpOutcome::TooLarge),
            "expected TooLarge, got {outcome:?}"
        );
    }

    #[test]
    fn grok_bounded_get_accepts_a_body_within_the_cap() {
        use std::io::Write as _;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let payload = r#"{"ok":true}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let url = format!("http://127.0.0.1:{port}/billing");
        let outcome = grok_http_get_bounded(&url, &[("Accept", "application/json")], 1024);
        let _ = handle.join();
        match outcome {
            HttpOutcome::Ok(body) => assert!(body.contains("\"ok\":true")),
            other => panic!("expected Ok body, got {other:?}"),
        }
    }
}
