//! Subscription usage (5-hour session and weekly windows).
//!
//! Claude: live from the same read-only endpoint `/usage` uses (only while
//! Claude Code's access token is still valid; we never refresh it), else
//! the copy Claude Code caches in `~/.claude.json`. Hard limit hits come
//! from session transcripts.
//! Codex: the `rate_limits` snapshots codex writes to its rollout files.

use crate::fsutil;
use crate::model::Tool;
use crate::timeutil::{self, now};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// 0–100 (can exceed 100 for codex).
    pub pct: f64,
    pub resets_at: Option<i64>,
}

impl Window {
    /// Usage that still applies at `t` (a window that has reset is empty).
    pub fn effective(&self, t: i64) -> f64 {
        match self.resets_at {
            Some(r) if r <= t => 0.0,
            _ => self.pct,
        }
    }
}

/// A "limit reached" event reported by the tool itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    pub kind: String,
    pub resets_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub session: Option<Window>,
    pub weekly: Option<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit: Option<Hit>,
    /// When these numbers were measured (Unix seconds).
    pub measured_at: i64,
    /// "live", "cache" or "log".
    pub source: String,
}

impl Usage {
    pub fn active_hit(&self, t: i64) -> Option<&Hit> {
        self.hit.as_ref().filter(|h| h.resets_at > t)
    }
}

/// Read the freshest usage we can get. `allow_live` permits one network
/// call (Claude only).
pub fn read(tool: Tool, allow_live: bool, previous: Option<&Usage>) -> Option<Usage> {
    let mut best = match tool {
        Tool::Claude => claude(allow_live),
        Tool::Codex => codex(),
    };
    // Keep an older reading if the new one is staler.
    if let (Some(prev), Some(cur)) = (previous, best.as_ref()) {
        if prev.measured_at > cur.measured_at {
            let mut merged = prev.clone();
            merged.hit = cur.hit.clone().or(merged.hit);
            best = Some(merged);
        }
    } else if best.is_none() {
        best = previous.cloned();
    }
    let hit = match tool {
        Tool::Claude => claude_hit(),
        Tool::Codex => None, // folded into codex() already
    };
    if let (Some(u), Some(h)) = (best.as_mut(), hit)
        && u.hit.as_ref().is_none_or(|old| old.resets_at < h.resets_at) {
            u.hit = Some(h);
        }
    best
}

// ───────────────────────────── Claude ─────────────────────────────

fn claude_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| fsutil::home().join(".claude"))
}

fn claude_state_file() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        Some(d) => d.join(".claude.json"),
        None => fsutil::home().join(".claude.json"),
    }
}

fn window_from_claude(v: Option<&Value>) -> Option<Window> {
    let v = v?;
    let pct = v.get("utilization")?.as_f64()?;
    let resets_at = v
        .get("resets_at")
        .and_then(Value::as_str)
        .and_then(timeutil::parse_rfc3339);
    Some(Window { pct, resets_at })
}

fn parse_claude_usage(v: &Value, measured_at: i64, source: &str) -> Option<Usage> {
    let session = window_from_claude(v.get("five_hour"));
    let weekly = window_from_claude(v.get("seven_day"));
    (session.is_some() || weekly.is_some()).then(|| Usage {
        session,
        weekly,
        hit: None,
        measured_at,
        source: source.into(),
    })
}

fn claude(allow_live: bool) -> Option<Usage> {
    let cached = claude_cached();
    if allow_live
        && let Some(live) = claude_live() {
            return Some(live);
        }
    cached
}

fn claude_cached() -> Option<Usage> {
    let text = fsutil::read_optional(&claude_state_file()).ok()??;
    let v: Value = serde_json::from_str(&text).ok()?;
    let c = v.get("cachedUsageUtilization")?;
    let at = c.get("fetchedAtMs")?.as_i64()? / 1000;
    parse_claude_usage(c.get("utilization")?, at, "cache")
}

fn claude_live() -> Option<Usage> {
    let text = fsutil::read_optional(&claude_dir().join(".credentials.json")).ok()??;
    let v: Value = serde_json::from_str(&text).ok()?;
    let oauth = v.get("claudeAiOauth")?;
    let token = oauth.get("accessToken")?.as_str()?;
    let expires = oauth.get("expiresAt").and_then(Value::as_i64).unwrap_or(0) / 1000;
    // Never refresh: refresh tokens rotate and Claude Code would be signed out.
    if expires <= now() + 60 {
        return None;
    }
    let auth = format!("Bearer {token}");
    let (status, json) = crate::http::get_json(
        "https://api.anthropic.com/api/oauth/usage",
        &[
            ("Authorization", &auth),
            ("anthropic-beta", "oauth-2025-04-20"),
        ],
    )
    .ok()?;
    (status == 200)
        .then(|| parse_claude_usage(&json, now(), "live"))
        .flatten()
}

/// Most recent "usage limit reached" in Claude Code transcripts that hasn't
/// reset yet. Only reads the tail of files touched in the last 7 days.
fn claude_hit() -> Option<Hit> {
    let projects = claude_dir().join("projects");
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(7 * 86400);
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for dir in std::fs::read_dir(&projects).ok()?.flatten() {
        let Ok(entries) = std::fs::read_dir(dir.path()) else {
            continue;
        };
        for f in entries.flatten() {
            let p = f.path();
            if p.extension().is_some_and(|e| e == "jsonl")
                && let Ok(m) = f.metadata().and_then(|m| m.modified())
                    && m > cutoff {
                        files.push((m, p));
                    }
        }
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    let t = now();
    let mut best: Option<Hit> = None;
    for (_, path) in files.into_iter().take(12) {
        for line in tail_lines(&path, 256 * 1024) {
            if !line.contains("\"quotaLimits\"") || !line.contains("rate_limit") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let Some(q) = v.get("quotaLimits") else {
                continue;
            };
            if q.get("status").and_then(Value::as_str) != Some("rejected") {
                continue;
            }
            let Some(resets_at) = q.get("resetsAt").and_then(Value::as_i64) else {
                continue;
            };
            if resets_at <= t {
                continue;
            }
            let kind = q
                .get("rateLimitType")
                .and_then(Value::as_str)
                .unwrap_or("limit")
                .to_owned();
            if best.as_ref().is_none_or(|b| resets_at > b.resets_at) {
                best = Some(Hit { kind, resets_at });
            }
        }
    }
    best
}

// ───────────────────────────── Codex ─────────────────────────────

fn codex_sessions() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| fsutil::home().join(".codex"))
        .join("sessions")
}

/// Newest rollout files (sessions/YYYY/MM/DD/rollout-*.jsonl).
fn newest_rollouts(limit: usize) -> Vec<PathBuf> {
    fn sorted_dirs(p: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(p)
            .map(|r| {
                r.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v.reverse();
        v
    }
    let mut out = Vec::new();
    'outer: for y in sorted_dirs(&codex_sessions()) {
        for m in sorted_dirs(&y) {
            for d in sorted_dirs(&m) {
                let mut files: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&d)
                    .map(|r| {
                        r.flatten()
                            .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
                            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
                            .collect()
                    })
                    .unwrap_or_default();
                files.sort_by_key(|f| std::cmp::Reverse(f.0));
                for (_, f) in files {
                    out.push(f);
                    if out.len() >= limit {
                        break 'outer;
                    }
                }
            }
        }
    }
    out
}

fn codex_window(v: Option<&Value>) -> Option<(Window, i64)> {
    let v = v.filter(|v| !v.is_null())?;
    let pct = v.get("used_percent")?.as_f64()?;
    let minutes = v
        .get("window_minutes")
        .and_then(Value::as_i64)
        .unwrap_or(300);
    let resets_at = v.get("resets_at").and_then(Value::as_i64);
    Some((Window { pct, resets_at }, minutes))
}

fn codex() -> Option<Usage> {
    for path in newest_rollouts(3) {
        let lines = tail_lines(&path, 512 * 1024);
        for line in lines.iter().rev() {
            if !line.contains("\"rate_limits\"") || !line.contains("token_count") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let Some(rl) = v.pointer("/payload/rate_limits").filter(|r| !r.is_null()) else {
                continue;
            };
            let measured_at = v
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(timeutil::parse_rfc3339)
                .unwrap_or_else(now);
            let mut usage = Usage {
                measured_at,
                source: "log".into(),
                ..Default::default()
            };
            for (win, minutes) in [
                codex_window(rl.get("primary")),
                codex_window(rl.get("secondary")),
            ]
            .into_iter()
            .flatten()
            {
                if minutes <= 24 * 60 {
                    usage.session = Some(win);
                } else {
                    usage.weekly = Some(win);
                }
            }
            let reached = rl
                .get("rate_limit_reached_type")
                .is_some_and(|r| !r.is_null());
            let full = [&usage.session, &usage.weekly]
                .into_iter()
                .flatten()
                .filter(|w| reached || w.pct >= 100.0)
                .filter_map(|w| w.resets_at)
                .max();
            if let Some(resets_at) = full {
                usage.hit = Some(Hit {
                    kind: "limit".into(),
                    resets_at,
                });
            }
            return Some(usage);
        }
    }
    None
}

// ───────────────────────────── helpers ─────────────────────────────

/// Complete lines from the last `max` bytes of a file.
fn tail_lines(path: &Path, max: u64) -> Vec<String> {
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    if f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // probably cut in half
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_shape() {
        let v: Value = serde_json::from_str(
            r#"{"five_hour":{"utilization":28,"resets_at":"2026-11-27T17:29:59.8+00:00"},"seven_day":{"utilization":75.5,"resets_at":null}}"#,
        )
        .unwrap();
        let u = parse_claude_usage(&v, 1, "live").unwrap();
        assert_eq!(u.session.as_ref().unwrap().pct, 28.0);
        assert!(u.session.unwrap().resets_at.is_some());
        assert_eq!(u.weekly.unwrap().pct, 75.5);
    }

    #[test]
    fn effective_resets() {
        let w = Window {
            pct: 99.0,
            resets_at: Some(100),
        };
        assert_eq!(w.effective(50), 99.0);
        assert_eq!(w.effective(100), 0.0);
    }
}
