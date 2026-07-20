//! Local usage remaining % for Claude / Codex / Grok.
//! Credentials are read only at runtime for provider status APIs — never logged.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CACHE_TTL: Duration = Duration::from_secs(90);
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum UsageStatus {
    Ok,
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

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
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
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("json: {e}"))?;
    let mut windows = Vec::new();

    if let Some(util) = v
        .pointer("/five_hour/utilization")
        .and_then(|x| x.as_f64())
    {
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
    if let Some(util) = v
        .pointer("/seven_day/utilization")
        .and_then(|x| x.as_f64())
    {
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
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("json: {e}"))?;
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

// --------------- credential readers (no logging of secrets) ---------------

fn read_json_file(path: &Path) -> Option<serde_json::Value> {
    let txt = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&txt).ok()
}

fn claude_access_token(home: &Path) -> Option<String> {
    let v = read_json_file(&home.join(".claude").join(".credentials.json"))?;
    v.pointer("/claudeAiOauth/accessToken")
        .or_else(|| v.get("accessToken"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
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

fn http_get(url: &str, headers: &[(&str, &str)]) -> Result<String, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(HTTP_TIMEOUT)
        .timeout(HTTP_TIMEOUT)
        .build();
    let mut req = agent.get(url);
    for (k, v) in headers {
        req = req.set(k, v);
    }
    let resp = req.call().map_err(|e| format!("http: {e}"))?;
    if !(200..300).contains(&resp.status()) {
        return Err(format!("status {}", resp.status()));
    }
    resp.into_string().map_err(|e| format!("body: {e}"))
}

fn probe_claude(home: &Path) -> AgentUsage {
    let Some(token) = claude_access_token(home) else {
        return unknown("claude", "not signed in");
    };
    let auth = format!("Bearer {token}");
    match http_get(
        "https://api.anthropic.com/api/oauth/usage",
        &[
            ("Accept", "application/json"),
            ("Content-Type", "application/json"),
            ("User-Agent", "Bondsmiths/0.1"),
            ("Authorization", auth.as_str()),
            ("anthropic-beta", "oauth-2025-04-20"),
        ],
    ) {
        Ok(body) => parse_claude_usage_json(&body).unwrap_or_else(|e| err("claude", &e)),
        Err(e) => err("claude", &e),
    }
}

fn probe_codex(home: &Path) -> AgentUsage {
    let Some((access, account)) = codex_tokens(home) else {
        return unknown("codex", "not signed in");
    };
    let auth = format!("Bearer {access}");
    let mut headers: Vec<(&str, &str)> = vec![
        ("Accept", "application/json"),
        ("User-Agent", "Bondsmiths/0.1"),
        ("Authorization", auth.as_str()),
    ];
    if let Some(ref acc) = account {
        headers.push(("ChatGPT-Account-Id", acc.as_str()));
    }
    match http_get("https://chatgpt.com/backend-api/wham/usage", &headers) {
        Ok(body) => parse_codex_wham_usage_json(&body).unwrap_or_else(|e| err("codex", &e)),
        Err(e) => err("codex", &e),
    }
}

fn probe_grok(_home: &Path) -> AgentUsage {
    // No stable public remaining-% endpoint for Grok Build yet.
    unsupported("grok", "usage API unavailable")
}

fn fetch_fresh() -> UsageSnapshot {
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

    // Sequential probes with short timeouts; total budget ~15s worst case.
    let claude = probe_claude(&home);
    let codex = probe_codex(&home);
    let grok = probe_grok(&home);

    UsageSnapshot {
        agents: vec![claude, codex, grok],
    }
}

/// Cached usage snapshot for the pill UI.
pub fn get_usage_snapshot() -> UsageSnapshot {
    {
        let guard = CACHE.lock();
        if let Some(c) = guard.as_ref() {
            if c.at.elapsed() < CACHE_TTL {
                return c.snap.clone();
            }
        }
    }
    let snap = fetch_fresh();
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
}
