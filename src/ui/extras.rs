//! Per-tool "Subscription Usage" and "Automatic Switching" groups.

use crate::model::{Rules, Store, Tool};
use crate::state::State;
use crate::timeutil::{human_duration, local_label, now};
use crate::usage::{Usage, Window};
use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct Meter {
    row: adw::ActionRow,
    bar: gtk::ProgressBar,
    pct: gtk::Label,
}

impl Meter {
    fn new(title: &str) -> Self {
        let bar = gtk::ProgressBar::builder()
            .valign(gtk::Align::Center)
            .width_request(110)
            .css_classes(["usage-bar"])
            .build();
        let pct = gtk::Label::builder()
            .css_classes(["numeric", "usage-pct"])
            .width_chars(4)
            .xalign(1.0)
            .build();
        let row = adw::ActionRow::builder().title(title).build();
        row.add_suffix(&bar);
        row.add_suffix(&pct);
        Self { row, bar, pct }
    }

    fn set(&self, w: Option<&Window>, t: i64) {
        self.row.set_visible(w.is_some());
        let Some(w) = w else { return };
        let pct = w.effective(t);
        self.bar.set_fraction((pct / 100.0).clamp(0.0, 1.0));
        self.pct.set_label(&format!("{pct:.0}%"));
        for c in ["warning", "error"] {
            self.bar.remove_css_class(c);
        }
        if pct >= 90.0 {
            self.bar.add_css_class("error");
        } else if pct >= 70.0 {
            self.bar.add_css_class("warning");
        }
        let sub = match w.resets_at {
            Some(r) if r > t => format!("Resets in {} · {}", human_duration(r - t), local_label(r)),
            Some(_) => "Reset".to_owned(),
            None => String::new(),
        };
        self.row.set_subtitle(&sub);
    }
}

pub struct Extras {
    tool: Tool,
    pub usage_group: adw::PreferencesGroup,
    session: Meter,
    weekly: Meter,
    hit_row: adw::ActionRow,
    empty_row: adw::ActionRow,

    pub rules_group: adw::PreferencesGroup,
    enable: adw::SwitchRow,
    session_spin: adw::SpinRow,
    weekly_spin: adw::SpinRow,
    fallback: adw::ComboRow,
    fallback_ids: RefCell<Vec<String>>,
    back: adw::SwitchRow,
    auto_row: adw::ActionRow,
    updating: Rc<Cell<bool>>,
}

impl Extras {
    pub fn build(tool: Tool) -> Rc<Self> {
        let usage_group = adw::PreferencesGroup::builder()
            .title("Subscription Usage")
            .description(match tool {
                Tool::Claude => "From your Claude account, checked every few minutes.",
                Tool::Codex => "From your latest Codex sessions; updates while you use Codex.",
            })
            .build();
        let session = Meter::new("Current Session");
        let weekly = Meter::new("Weekly");
        let hit_row = adw::ActionRow::builder().title("Limit Reached").build();
        hit_row.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        hit_row.add_css_class("warning");
        let empty_row = adw::ActionRow::builder()
            .title("No Usage Data Yet")
            .subtitle(match tool {
                Tool::Claude => "Appears once you've signed in and used Claude Code.",
                Tool::Codex => "Appears after your next Codex session.",
            })
            .build();
        for r in [&hit_row, &session.row, &weekly.row, &empty_row] {
            usage_group.add(r);
        }

        let rules_group = adw::PreferencesGroup::builder()
            .title("Automatic Switching")
            .description(
                "Switch to an API key when your subscription is close to its limit, and back once it resets. Checked every 2 minutes in the background.",
            )
            .build();
        let enable = adw::SwitchRow::builder()
            .title("Switch When Running Low")
            .build();
        let spin = |title: &str, subtitle: &str| {
            adw::SpinRow::builder()
                .title(title)
                .subtitle(subtitle)
                .adjustment(&gtk::Adjustment::new(95.0, 50.0, 100.0, 1.0, 5.0, 0.0))
                .numeric(true)
                .build()
        };
        let session_spin = spin("Session Limit", "Switch at this % of the 5-hour window");
        let weekly_spin = spin("Weekly Limit", "Switch at this % of the weekly window");
        let fallback = adw::ComboRow::builder()
            .title("Fallback Key")
            .model(&gtk::StringList::new(&["None"]))
            .build();
        let back = adw::SwitchRow::builder()
            .title("Switch Back After Reset")
            .subtitle("Return to the subscription when the limit resets")
            .build();
        let auto_row = adw::ActionRow::builder().visible(false).build();
        auto_row.add_prefix(&gtk::Image::from_icon_name(
            "media-playlist-repeat-symbolic",
        ));
        rules_group.add(&enable);
        rules_group.add(&session_spin);
        rules_group.add(&weekly_spin);
        rules_group.add(&fallback);
        rules_group.add(&back);
        rules_group.add(&auto_row);

        let this = Rc::new(Self {
            tool,
            usage_group,
            session,
            weekly,
            hit_row,
            empty_row,
            rules_group,
            enable,
            session_spin,
            weekly_spin,
            fallback,
            fallback_ids: RefCell::new(Vec::new()),
            back,
            auto_row,
            updating: Rc::new(Cell::new(false)),
        });
        this.connect();
        this
    }

    fn connect(self: &Rc<Self>) {
        let save = {
            let weak = Rc::downgrade(self);
            move || {
                if let Some(this) = weak.upgrade()
                    && !this.updating.get() {
                        this.save_rules();
                    }
            }
        };
        let s = save.clone();
        self.enable.connect_active_notify(move |_| s());
        let s = save.clone();
        self.back.connect_active_notify(move |_| s());
        let s = save.clone();
        self.session_spin.connect_value_notify(move |_| s());
        let s = save.clone();
        self.weekly_spin.connect_value_notify(move |_| s());
        let s = save;
        self.fallback.connect_selected_notify(move |_| s());
    }

    fn read_rules(&self) -> Rules {
        let idx = self.fallback.selected() as usize;
        Rules {
            enabled: self.enable.is_active(),
            session_pct: self.session_spin.value().round() as u8,
            weekly_pct: self.weekly_spin.value().round() as u8,
            fallback: idx
                .checked_sub(1)
                .and_then(|i| self.fallback_ids.borrow().get(i).cloned()),
            switch_back: self.back.is_active(),
        }
    }

    fn save_rules(&self) {
        self.set_rows_sensitive(self.enable.is_active());
        let rules = self.read_rules();
        let Ok(mut store) = Store::load() else { return };
        if store.rules(self.tool) == rules {
            return;
        }
        store.rules.insert(self.tool, rules);
        let _ = store.save();
    }

    fn set_rows_sensitive(&self, on: bool) {
        for w in [
            self.session_spin.upcast_ref::<gtk::Widget>(),
            self.weekly_spin.upcast_ref(),
            self.fallback.upcast_ref(),
            self.back.upcast_ref(),
        ] {
            w.set_sensitive(on);
        }
    }

    /// Sync widgets with the store and runtime state.
    pub fn update(&self, store: &Store, state: &State) {
        self.updating.set(true);
        let t = now();
        let tool = self.tool;

        // Usage
        let usage: Option<&Usage> = state.usage.get(&tool);
        self.session.set(usage.and_then(|u| u.session.as_ref()), t);
        self.weekly.set(usage.and_then(|u| u.weekly.as_ref()), t);
        let hit = usage.and_then(|u| u.active_hit(t));
        self.hit_row.set_visible(hit.is_some());
        if let Some(h) = hit {
            self.hit_row.set_subtitle(&format!(
                "Resets in {} · {}",
                human_duration(h.resets_at - t),
                local_label(h.resets_at)
            ));
        }
        let has = usage.is_some_and(|u| u.session.is_some() || u.weekly.is_some());
        self.empty_row.set_visible(!has && hit.is_none());

        // Rules
        let rules = store.rules(tool);
        let profiles: Vec<_> = store.for_tool(tool).collect();
        let ids: Vec<String> = profiles.iter().map(|p| p.id.clone()).collect();
        if *self.fallback_ids.borrow() != ids
            || self.fallback.model().map_or(0, |m| m.n_items()) as usize != ids.len() + 1
        {
            let mut names: Vec<String> = vec!["None".into()];
            names.extend(profiles.iter().map(|p| p.name.clone()));
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            self.fallback.set_model(Some(&gtk::StringList::new(&refs)));
            *self.fallback_ids.borrow_mut() = ids.clone();
        }
        let sel = rules
            .fallback
            .as_ref()
            .and_then(|id| ids.iter().position(|i| i == id))
            .map_or(0, |i| i + 1);
        self.fallback.set_selected(sel as u32);
        self.enable.set_active(rules.enabled);
        self.session_spin.set_value(f64::from(rules.session_pct));
        self.weekly_spin.set_value(f64::from(rules.weekly_pct));
        self.back.set_active(rules.switch_back);
        self.set_rows_sensitive(rules.enabled);

        let subtitle = if rules.enabled && rules.fallback.is_none() {
            "Choose a fallback key below"
        } else {
            "Use an API key when your subscription runs low"
        };
        self.enable.set_subtitle(subtitle);

        match state.auto.get(&tool) {
            Some(a) => {
                let name = store
                    .get(&a.profile)
                    .map(|p| p.name.as_str())
                    .unwrap_or("API key");
                self.auto_row.set_title(&glib::markup_escape_text(&format!(
                    "Switched to “{name}” at {}",
                    local_label(a.at)
                )));
                let back = match (rules.switch_back, a.resume_at) {
                    (true, Some(r)) => format!("{} · back at {}", a.reason, local_label(r)),
                    _ => a.reason.clone(),
                };
                self.auto_row.set_subtitle(&glib::markup_escape_text(&back));
                self.auto_row.set_visible(true);
            }
            None => self.auto_row.set_visible(false),
        }
        self.updating.set(false);
    }
}
