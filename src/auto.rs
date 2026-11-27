//! Rule engine, run every couple of minutes by a systemd user timer
//! (`keyshift auto`). It refreshes usage and credit, switches a tool to its
//! fallback key when the subscription runs low, and switches back once the
//! limit has reset.

use crate::billing;
use crate::model::{Mode, Rules, Store, Tool};
use crate::state::{AutoSwitch, CreditStatus, State};
use crate::switcher::{self, Target};
use crate::timeutil::{self, now};
use crate::usage::{self, Usage};
use anyhow::Result;
use gtk::{gio, glib};

/// Minimum seconds between live (network) usage checks.
pub const LIVE_INTERVAL: i64 = 300;
/// Minimum seconds between credit refreshes.
pub const CREDIT_INTERVAL: i64 = 1800;

/// Why a switch should happen, and when the limit resets.
pub struct Trigger {
    pub reason: String,
    pub resume_at: Option<i64>,
}

pub fn trigger(usage: Option<&Usage>, rules: &Rules, t: i64) -> Option<Trigger> {
    let usage = usage?;
    let mut reasons = Vec::new();
    let mut resume: Option<i64> = None;
    let mut bump = |r: Option<i64>| {
        if let Some(r) = r {
            resume = Some(resume.map_or(r, |cur| cur.max(r)));
        }
    };
    if let Some(hit) = usage.active_hit(t) {
        reasons.push(match hit.kind.as_str() {
            "five_hour" => "You hit your 5-hour limit".to_owned(),
            k if k.starts_with("seven_day") => "You hit your weekly limit".to_owned(),
            _ => "You hit your usage limit".to_owned(),
        });
        bump(Some(hit.resets_at));
    }
    if let Some(w) = &usage.session {
        let pct = w.effective(t);
        if pct >= f64::from(rules.session_pct) {
            reasons.push(format!("Session usage is at {pct:.0}%"));
            bump(w.resets_at);
        }
    }
    if let Some(w) = &usage.weekly {
        let pct = w.effective(t);
        if pct >= f64::from(rules.weekly_pct) {
            reasons.push(format!("Weekly usage is at {pct:.0}%"));
            bump(w.resets_at);
        }
    }
    (!reasons.is_empty()).then(|| Trigger {
        reason: reasons.join(" · "),
        resume_at: resume,
    })
}

/// Refresh usage for one tool and store it. Returns the new reading.
pub async fn refresh_usage(tool: Tool, allow_live: bool) -> Option<Usage> {
    let state = State::load();
    let prev = state.usage.get(&tool).cloned();
    let live_due = allow_live
        && tool == Tool::Claude
        && now() - state.last_live.get(&tool).copied().unwrap_or(0) >= LIVE_INTERVAL;
    let usage = billing::blocking(move || usage::read(tool, live_due, prev.as_ref())).await;
    let u = usage.clone();
    let _ = State::update(move |s| {
        if let Some(u) = u {
            s.usage.insert(tool, u);
        }
        if live_due {
            s.last_live.insert(tool, now());
        }
    });
    usage
}

/// Refresh remaining credit for every tracked key (rate-limited unless `force`).
pub async fn refresh_credit(store: &Store, force: bool) {
    let state = State::load();
    for p in store.profiles.iter().filter(|p| p.credit.is_some()) {
        let fresh = state
            .credit
            .get(&p.id)
            .is_some_and(|c| now() - c.fetched_at < CREDIT_INTERVAL && c.error.is_none());
        if fresh && !force {
            continue;
        }
        let status = match billing::fetch_spent(p).await {
            Ok(spent) => CreditStatus {
                spent_cents: spent.cents,
                fetched_at: now(),
                data_as_of: spent.data_as_of,
                error: None,
            },
            Err(e) => {
                let mut s = state.credit.get(&p.id).cloned().unwrap_or_default();
                s.fetched_at = now();
                s.error = Some(format!("{e:#}"));
                s
            }
        };
        let id = p.id.clone();
        let _ = State::update(move |s| {
            s.credit.insert(id, status);
        });
    }
}

/// One pass of the engine. Returns human-readable notes of what happened.
pub async fn run(live: bool) -> Result<Vec<String>> {
    let store = Store::load()?;
    let mut notes = Vec::new();
    let t = now();

    for tool in Tool::ALL {
        let rules = store.rules(tool);
        // The top bar shows usage too, so keep it current (rate-limited, read-only).
        let usage = refresh_usage(tool, live).await;
        let status = switcher::status(tool, &store);
        let record = State::load().auto.get(&tool).cloned();

        if !rules.enabled {
            if record.is_some() {
                let _ = State::update(|s| s.auto.remove(&tool));
            }
            continue;
        }

        match &status.mode {
            Mode::Subscription {
                signed_in: true, ..
            } => {
                if record.is_some() {
                    // The user (or we) went back to the subscription.
                    let _ = State::update(|s| s.auto.remove(&tool));
                }
                let Some(trig) = trigger(usage.as_ref(), &rules, t) else {
                    continue;
                };
                let fallback = rules
                    .fallback
                    .as_deref()
                    .and_then(|id| store.get(id))
                    .filter(|p| p.tool == tool);
                let Some(fallback) = fallback else {
                    warn_once(
                        tool,
                        &format!("{} is running low but has no fallback key", tool.name()),
                        &trig.reason,
                    );
                    continue;
                };
                // Don't jump to a key we know is out of money.
                if let (Some(c), Some(cs)) =
                    (fallback.credit, State::load().credit.get(&fallback.id))
                    && c.balance_cents - cs.spent_cents <= 0 {
                        warn_once(
                            tool,
                            &format!("“{}” is out of credit", fallback.name),
                            "Keyshift didn't switch to it.",
                        );
                        continue;
                    }
                match switcher::activate(tool, &Target::Profile(fallback.id.clone()), &store).await
                {
                    Ok(_) => {
                        let rec = AutoSwitch {
                            profile: fallback.id.clone(),
                            at: t,
                            resume_at: trig.resume_at,
                            reason: trig.reason.clone(),
                        };
                        let _ = State::update(|s| s.auto.insert(tool, rec));
                        let back = match (rules.switch_back, trig.resume_at) {
                            (true, Some(r)) => {
                                format!(" Switching back at {}.", timeutil::local_label(r))
                            }
                            (true, None) => " Switching back once the limit resets.".into(),
                            _ => String::new(),
                        };
                        let title = format!("{} switched to “{}”", tool.name(), fallback.name);
                        let body = format!("{}.{back}", trig.reason);
                        notify(&title, &body);
                        notes.push(format!("{title}: {body}"));
                    }
                    Err(e) => warn_once(
                        tool,
                        &format!("Couldn't switch {}", tool.name()),
                        &format!("{e:#}"),
                    ),
                }
            }
            Mode::Profile(id) => {
                let Some(rec) = record else { continue };
                if &rec.profile != id {
                    // The user picked something else; stop managing it.
                    let _ = State::update(|s| s.auto.remove(&tool));
                    continue;
                }
                if !rules.switch_back {
                    continue;
                }
                let due = match rec.resume_at {
                    Some(r) => t >= r,
                    // Unknown reset time: wait for a fresh reading that's below the rules.
                    None => usage.as_ref().is_some_and(|u| {
                        u.measured_at > rec.at && trigger(Some(u), &rules, t).is_none()
                    }),
                };
                if !due {
                    continue;
                }
                match switcher::activate(tool, &Target::Subscription, &store).await {
                    Ok(_) => {
                        let _ = State::update(|s| s.auto.remove(&tool));
                        let title = format!("{} is back on your subscription", tool.name());
                        notify(&title, "Your usage limit has reset.");
                        notes.push(title);
                    }
                    Err(e) => warn_once(
                        tool,
                        &format!("Couldn't switch {} back", tool.name()),
                        &format!("{e:#}"),
                    ),
                }
            }
            _ => {
                if record.is_some() {
                    let _ = State::update(|s| s.auto.remove(&tool));
                }
            }
        }
    }

    refresh_credit(&store, false).await;
    crate::money::refresh_fx(&store, false).await;
    Ok(notes)
}

/// Notify about a problem at most every 6 hours per tool.
fn warn_once(tool: Tool, title: &str, body: &str) {
    let last = State::load().warned.get(&tool).copied().unwrap_or(0);
    if now() - last < 6 * 3600 {
        return;
    }
    let _ = State::update(|s| s.warned.insert(tool, now()));
    notify(title, body);
}

/// Desktop notification over D-Bus (works without a GTK display).
pub fn notify(summary: &str, body: &str) {
    if std::env::var_os("KEYSHIFT_NO_NOTIFY").is_some() {
        eprintln!("[notification] {summary} — {body}");
        return;
    }
    let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return;
    };
    let hints = glib::VariantDict::new(None);
    hints.insert("desktop-entry", crate::APP_ID);
    let args = glib::Variant::tuple_from_iter([
        "Keyshift".to_variant(),
        0u32.to_variant(),
        crate::APP_ID.to_variant(),
        summary.to_variant(),
        body.to_variant(),
        Vec::<String>::new().to_variant(),
        hints.end(),
        (-1i32).to_variant(),
    ]);
    let _ = conn.call_sync(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        Some(&args),
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    );
}

use glib::prelude::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{Hit, Window};

    fn usage(s: f64, w: f64) -> Usage {
        Usage {
            session: Some(Window {
                pct: s,
                resets_at: Some(1000),
            }),
            weekly: Some(Window {
                pct: w,
                resets_at: Some(5000),
            }),
            measured_at: 1,
            ..Default::default()
        }
    }

    #[test]
    fn rules() {
        let r = Rules {
            enabled: true,
            session_pct: 90,
            weekly_pct: 95,
            ..Default::default()
        };
        assert!(trigger(Some(&usage(50.0, 50.0)), &r, 10).is_none());
        let t = trigger(Some(&usage(91.0, 50.0)), &r, 10).unwrap();
        assert_eq!(t.resume_at, Some(1000));
        let t = trigger(Some(&usage(91.0, 96.0)), &r, 10).unwrap();
        assert_eq!(t.resume_at, Some(5000));
        // Session window already reset: ignored.
        assert!(trigger(Some(&usage(99.0, 10.0)), &r, 2000).is_none());
        let mut u = usage(0.0, 0.0);
        u.hit = Some(Hit {
            kind: "five_hour".into(),
            resets_at: 3000,
        });
        assert_eq!(trigger(Some(&u), &r, 10).unwrap().resume_at, Some(3000));
    }
}
