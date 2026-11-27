//! Main window: one page per tool, each a radio list of sign-in methods.

use super::extras::Extras;
use super::key_dialog;
use crate::model::{Mode, Profile, Store, Tool};
use crate::switcher::{self, Status, Target};
use crate::{claude, codex, shell};
use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

/// Build the main window. Its state lives as long as the window does.
pub fn build(app: &adw::Application) -> adw::ApplicationWindow {
    Inner::build(app).window.clone()
}

struct Page {
    tool: Tool,
    /// Hidden radio-group anchor, so even a single row draws as a radio.
    leader: gtk::CheckButton,
    root: gtk::Box,
    banner: adw::Banner,
    badge_icon: gtk::Image,
    pill: gtk::Label,
    title: gtk::Label,
    subtitle: gtk::Label,
    group: adw::PreferencesGroup,
    rows: RefCell<Vec<gtk::Widget>>,
    extras: Rc<Extras>,
}

pub(super) struct Inner {
    pub window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    stack: adw::ViewStack,
    pages: Vec<Page>,
    store: RefCell<Store>,
    /// Guards radio `toggled` handlers while we rebuild rows.
    rebuilding: Cell<bool>,
    busy: Cell<bool>,
    /// Account emails are masked until the user clicks one.
    show_email: Cell<bool>,
    pending_refresh: RefCell<Option<glib::SourceId>>,
    monitors: RefCell<Vec<gio::FileMonitor>>,
}

impl Inner {
    fn build(app: &adw::Application) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Keyshift")
            .default_width(560)
            .default_height(720)
            .width_request(360)
            .height_request(294)
            .build();

        let stack = adw::ViewStack::new();
        let pages: Vec<Page> = Tool::ALL.iter().map(|&t| Page::build(t)).collect();
        for page in &pages {
            let (icon, root) = (page.tool.icon_name(), page.root());
            stack.add_titled_with_icon(&root, Some(page.tool.id()), page.tool.name(), icon);
        }

        let switcher = adw::ViewSwitcher::builder()
            .stack(&stack)
            .policy(adw::ViewSwitcherPolicy::Wide)
            .build();
        let header = adw::HeaderBar::builder().title_widget(&switcher).build();

        let add_btn = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Add API Key")
            .action_name("win.add-key")
            .build();
        header.pack_start(&add_btn);

        let menu = gio::Menu::new();
        let top = gio::Menu::new();
        top.append(Some("Show in Top Bar"), Some("win.top-bar"));
        menu.append_section(None, &top);
        top.append(Some("Show Amounts in Euros"), Some("win.euros"));
        let misc = gio::Menu::new();
        misc.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
        misc.append(Some("About Keyshift"), Some("app.about"));
        menu.append_section(None, &misc);
        let menu_btn = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&menu)
            .primary(true)
            .tooltip_text("Main Menu")
            .build();
        header.pack_end(&menu_btn);

        let switcher_bar = adw::ViewSwitcherBar::builder().stack(&stack).build();

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&stack));
        toolbar.add_bottom_bar(&switcher_bar);

        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&toolbar));
        window.set_content(Some(&toasts));

        // Narrow windows: move the switcher to the bottom bar.
        let bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            520.0,
            adw::LengthUnit::Sp,
        ));
        bp.add_setter(
            &header,
            "title-widget",
            Some(&None::<gtk::Widget>.to_value()),
        );
        bp.add_setter(&switcher_bar, "reveal", Some(&true.to_value()));
        window.add_breakpoint(bp);

        let inner = Rc::new(Self {
            window,
            toasts,
            stack,
            pages,
            store: RefCell::new(Store::load().unwrap_or_default()),
            rebuilding: Cell::new(false),
            busy: Cell::new(false),
            show_email: Cell::new(false),
            pending_refresh: RefCell::new(None),
            monitors: RefCell::new(Vec::new()),
        });
        inner.setup_actions();
        for page in &inner.pages {
            let click = gtk::GestureClick::new();
            let weak = Rc::downgrade(&inner);
            click.connect_released(move |_, _, _, _| {
                if let Some(inner) = weak.upgrade() {
                    inner.show_email.set(!inner.show_email.get());
                    inner.refresh();
                }
            });
            page.subtitle.add_controller(click);
        }
        inner.watch_files();
        inner.refresh();
        inner.poll();
        let weak = Rc::downgrade(&inner);
        glib::timeout_add_seconds_local(60, move || match weak.upgrade() {
            Some(inner) => {
                inner.poll();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });

        // Open on the tool that is actually installed, if only one is.
        let installed: Vec<Tool> = Tool::ALL
            .into_iter()
            .filter(|&t| switcher::status(t, &inner.store.borrow()).installed)
            .collect();
        if let [only] = installed.as_slice() {
            inner.stack.set_visible_child_name(only.id());
        }

        // Keep `inner` alive as long as the window lives.
        let keep = RefCell::new(Some(inner.clone()));
        inner.window.connect_destroy(move |_| {
            keep.borrow_mut().take();
        });
        inner
    }

    fn current_tool(&self) -> Tool {
        self.stack
            .visible_child_name()
            .and_then(|n| Tool::from_id(&n))
            .unwrap_or(Tool::Claude)
    }

    fn setup_actions(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let add = gio::ActionEntry::builder("add-key")
            .activate(clone_weak(&weak, |inner: Rc<Inner>| {
                inner.open_key_dialog(inner.current_tool(), None);
            }))
            .build();

        let w = weak.clone();
        let show_page = gio::ActionEntry::builder("show-page")
            .parameter_type(Some(glib::VariantTy::STRING))
            .activate(move |_: &adw::ApplicationWindow, _, param| {
                if let (Some(inner), Some(name)) = (w.upgrade(), param.and_then(|p| p.str())) {
                    inner.stack.set_visible_child_name(name);
                }
            })
            .build();

        let shortcuts = gio::ActionEntry::builder("shortcuts")
            .activate(clone_weak(&weak, |inner: Rc<Inner>| inner.show_shortcuts()))
            .build();

        let w = weak.clone();
        let top_bar = gio::ActionEntry::builder("top-bar")
            .state(shell::indicator_enabled().to_variant())
            .activate(move |_: &adw::ApplicationWindow, action, _| {
                let Some(inner) = w.upgrade() else { return };
                let on = !action.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
                if on && !shell::extension_installed() {
                    inner.toast("The top bar extension isn't installed. Run install.sh to add it.");
                    return;
                }
                match shell::set_indicator_enabled(on) {
                    Ok(()) => {
                        action.set_state(&on.to_variant());
                        if on {
                            inner.toast("Top bar indicator enabled. If it doesn't appear, log out and back in.");
                        }
                    }
                    Err(e) => inner.toast(&format!("Couldn't change the extension: {e}")),
                }
            })
            .build();

        let w = weak.clone();
        let euros = gio::ActionEntry::builder("euros")
            .state((self.store.borrow().currency == crate::money::Currency::Eur).to_variant())
            .activate(move |_: &adw::ApplicationWindow, action, _| {
                let Some(inner) = w.upgrade() else { return };
                let on = !action.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
                let Ok(mut store) = Store::load() else { return };
                store.currency = if on { crate::money::Currency::Eur } else { crate::money::Currency::Usd };
                if let Err(e) = store.save() {
                    inner.toast(&format!("{e:#}"));
                    return;
                }
                action.set_state(&on.to_variant());
                let weak = Rc::downgrade(&inner);
                glib::spawn_future_local(async move {
                    crate::money::refresh_fx(&store, false).await;
                    if let Some(inner) = weak.upgrade() {
                        if on && crate::state::State::load().fx.is_none() {
                            inner.toast("Couldn't get the exchange rate. Showing dollars for now.");
                        }
                        inner.refresh();
                    }
                });
            })
            .build();
        self.window
            .add_action_entries([add, show_page, shortcuts, top_bar, euros]);
    }

    fn show_shortcuts(&self) {
        let dialog = adw::ShortcutsDialog::new();
        let section = adw::ShortcutsSection::new(None);
        for (title, accel) in [
            ("Add API Key", "<Control>n"),
            ("Claude Code", "<Alt>1"),
            ("Codex", "<Alt>2"),
            ("Keyboard Shortcuts", "<Control>question"),
            ("Close Window", "<Control>w"),
            ("Quit", "<Control>q"),
        ] {
            section.add(adw::ShortcutsItem::new(title, accel));
        }
        dialog.add(section);
        dialog.present(Some(&self.window));
    }

    fn watch_files(self: &Rc<Self>) {
        let mut paths = claude::watch_paths();
        paths.extend(codex::watch_paths());
        paths.push(Store::path());
        paths.push(crate::state::State::path());
        let mut monitors = Vec::new();
        for path in paths {
            let file = gio::File::for_path(&path);
            let Ok(mon) =
                file.monitor_file(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
            else {
                continue;
            };
            let weak = Rc::downgrade(self);
            mon.connect_changed(move |_, _, _, _| {
                if let Some(inner) = weak.upgrade() {
                    inner.schedule_refresh();
                }
            });
            monitors.push(mon);
        }
        *self.monitors.borrow_mut() = monitors;
    }

    /// Coalesce bursts of file events into one refresh.
    fn schedule_refresh(self: &Rc<Self>) {
        if self.pending_refresh.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(200), move || {
            if let Some(inner) = weak.upgrade() {
                inner.pending_refresh.borrow_mut().take();
                if !inner.busy.get() {
                    inner.refresh();
                }
            }
        });
        *self.pending_refresh.borrow_mut() = Some(id);
    }

    pub fn toast(&self, msg: &str) {
        let toast = adw::Toast::builder()
            .title(glib::markup_escape_text(msg))
            .timeout(3)
            .build();
        self.toasts.add_toast(toast);
    }

    pub fn refresh(self: &Rc<Self>) {
        match Store::load() {
            Ok(s) => *self.store.borrow_mut() = s,
            Err(e) => self.toast(&format!("{e:#}")),
        }
        let state = crate::state::State::load();
        self.rebuilding.set(true);
        for page in &self.pages {
            let status = switcher::status(page.tool, &self.store.borrow());
            self.fill_page(page, &status, &state);
            page.extras.update(&self.store.borrow(), &state);
        }
        self.rebuilding.set(false);
    }

    /// Refresh usage and credit in the background (rate-limited internally).
    /// The state file monitor triggers the UI refresh.
    fn poll(self: &Rc<Self>) {
        let store = self.store.borrow().clone();
        glib::spawn_future_local(async move {
            for tool in Tool::ALL {
                crate::auto::refresh_usage(tool, true).await;
            }
            crate::auto::refresh_credit(&store, false).await;
            crate::money::refresh_fx(&store, false).await;
        });
    }

    fn fill_page(self: &Rc<Self>, page: &Page, status: &Status, state: &crate::state::State) {
        let store = self.store.borrow();
        let tool = page.tool;
        page.banner.set_revealed(!status.installed);

        // Mask the account email everywhere unless revealed.
        let has_email = status.account.is_some();
        let mut status = status.clone();
        if !self.show_email.get() {
            status.account = status.account.as_deref().map(mask_email);
        }
        let status = &status;
        page.subtitle.set_tooltip_text(has_email.then_some(if self.show_email.get() {
            "Click to hide email"
        } else {
            "Click to show email"
        }));
        page.subtitle.set_cursor_from_name(has_email.then_some("pointer"));

        // Hero
        let (icon, _, title, mut subtitle) = hero_text(tool, status, &store);
        if let Some(p) = status.mode.profile_id().and_then(|id| store.get(id))
            && let Some(left) = switcher::credit_left(p, state) {
                subtitle.push_str(&format!(" · {} left", crate::money::show_with(left, &store, state)));
            }
        page.badge_icon.set_icon_name(Some(icon));
        let auto = state
            .auto
            .get(&tool)
            .is_some_and(|a| status.mode.profile_id() == Some(a.profile.as_str()));
        page.pill.set_label(match &status.mode {
            Mode::Subscription { .. } => "SUBSCRIPTION",
            Mode::Profile(_) if auto => "API KEY · AUTO",
            Mode::Profile(_) | Mode::External => "API KEY",
        });
        page.title.set_label(&title);
        page.subtitle.set_label(&subtitle);

        // Rows
        for row in page.rows.borrow_mut().drain(..) {
            page.group.remove(&row);
        }
        let mut rows: Vec<gtk::Widget> = Vec::new();
        let leader = &page.leader;

        let sub_subtitle = match &status.mode {
            Mode::Subscription {
                signed_in: false, ..
            } => login_hint(tool).to_owned(),
            _ => subscription_detail(tool, status).unwrap_or_else(|| match tool {
                Tool::Claude => "Your Claude Pro or Max sign-in".into(),
                Tool::Codex => "Restores your ChatGPT sign-in".into(),
            }),
        };
        let is_sub = matches!(status.mode, Mode::Subscription { .. });
        let sub_row = self.choice_row(
            tool,
            leader,
            "Subscription",
            &sub_subtitle,
            is_sub,
            Target::Subscription,
        );
        rows.push(sub_row.upcast());

        if status.mode == Mode::External {
            let row = adw::ActionRow::builder()
                .title("Unmanaged API Key")
                .subtitle("Set outside Keyshift. Pick a method to replace it.")
                .build();
            row.add_css_class("choice-row");
            let check = gtk::CheckButton::builder()
                .active(true)
                .sensitive(false)
                .build();
            check.set_group(Some(leader));
            row.add_prefix(&check);
            row.add_suffix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
            rows.push(row.upcast());
        }

        for profile in store.for_tool(tool) {
            let mut sub = profile.masked();
            if let Some(url) = &profile.base_url {
                sub.push_str(" · ");
                sub.push_str(&short_host(url));
            }
            if profile.credit.is_some() {
                match (
                    switcher::credit_left(profile, state),
                    state.credit.get(&profile.id).and_then(|c| c.error.as_ref()),
                ) {
                    (_, Some(_)) => sub.push_str(" · credit unavailable"),
                    (Some(left), None) => {
                        sub.push_str(&format!(" · {} left", crate::money::show_with(left, &store, state)))
                    }
                    (None, None) => sub.push_str(" · checking credit…"),
                }
            }
            let active = status.mode.profile_id() == Some(profile.id.as_str());
            let row = self.choice_row(
                tool,
                leader,
                &profile.name,
                &sub,
                active,
                Target::Profile(profile.id.clone()),
            );
            let edit = gtk::Button::builder()
                .icon_name("document-edit-symbolic")
                .tooltip_text("Edit Key")
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            let weak = Rc::downgrade(self);
            let p = profile.clone();
            edit.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.open_key_dialog(p.tool, Some(p.clone()));
                }
            });
            row.add_suffix(&edit);
            rows.push(row.upcast());
        }

        let add = adw::ButtonRow::builder()
            .title("Add API Key")
            .start_icon_name("list-add-symbolic")
            .build();
        let weak = Rc::downgrade(self);
        add.connect_activated(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.open_key_dialog(tool, None);
            }
        });
        rows.push(add.upcast());

        for row in &rows {
            page.group.add(row);
        }
        *page.rows.borrow_mut() = rows;
    }

    fn choice_row(
        self: &Rc<Self>,
        tool: Tool,
        leader: &gtk::CheckButton,
        title: &str,
        subtitle: &str,
        active: bool,
        target: Target,
    ) -> adw::ActionRow {
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .build();
        check.set_group(Some(leader));
        check.set_active(active);

        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(title))
            .subtitle(glib::markup_escape_text(subtitle))
            .activatable_widget(&check)
            .build();
        row.add_css_class("choice-row");
        row.add_prefix(&check);

        let weak = Rc::downgrade(self);
        check.connect_toggled(move |btn| {
            let Some(inner) = weak.upgrade() else { return };
            if inner.rebuilding.get() || !btn.is_active() {
                return;
            }
            inner.switch_to(tool, target.clone());
        });
        row
    }

    fn switch_to(self: &Rc<Self>, tool: Tool, target: Target) {
        let current = switcher::status(tool, &self.store.borrow()).mode;
        let already = match (&target, &current) {
            (Target::Subscription, Mode::Subscription { .. }) => true,
            (Target::Profile(id), Mode::Profile(cur)) => id == cur,
            _ => false,
        };
        if already {
            return;
        }
        self.set_busy(tool, true);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Some(inner) = weak.upgrade() else { return };
            let store = Store::load().unwrap_or_default();
            let result = switcher::activate(tool, &target, &store).await;
            inner.set_busy(tool, false);
            match result {
                Ok(msg) => inner.toast(&msg),
                Err(e) => inner.toast(&format!("Couldn't switch: {e:#}")),
            }
            inner.refresh();
        });
    }

    fn set_busy(&self, tool: Tool, busy: bool) {
        self.busy.set(busy);
        if let Some(page) = self.pages.iter().find(|p| p.tool == tool) {
            page.group.set_sensitive(!busy);
        }
    }

    fn open_key_dialog(self: &Rc<Self>, tool: Tool, existing: Option<Profile>) {
        let weak: Weak<Inner> = Rc::downgrade(self);
        key_dialog::present(&self.window, tool, existing, move |outcome| {
            if let Some(inner) = weak.upgrade() {
                inner.toast(&outcome);
                inner.refresh();
            }
        });
    }
}

impl Page {
    fn build(tool: Tool) -> Self {
        let banner = adw::Banner::builder()
            .title(format!(
                "{} isn't installed. Changes apply once it is.",
                tool.name()
            ))
            .revealed(false)
            .build();

        let badge_icon = gtk::Image::builder()
            .pixel_size(36)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .hexpand(true)
            .build();
        let badge = gtk::Box::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .css_classes(["mode-badge", tool.id()])
            .build();
        badge.append(&badge_icon);

        let pill = gtk::Label::builder()
            .css_classes(["card", "mode-pill", "caption-heading"])
            .halign(gtk::Align::Center)
            .build();
        let title = gtk::Label::builder()
            .css_classes(["title-1"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        let subtitle = gtk::Label::builder()
            .css_classes(["dim-label"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .selectable(false)
            .build();

        let hero = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .css_classes(["mode-hero"])
            .build();
        hero.append(&badge);
        let gap = gtk::Box::builder().height_request(8).build();
        hero.append(&gap);
        hero.append(&pill);
        hero.append(&title);
        hero.append(&subtitle);

        let hero_group = adw::PreferencesGroup::new();
        hero_group.add(&hero);

        let group = adw::PreferencesGroup::builder()
            .title("Sign-in Method")
            .description(
                "New sessions use the selected method. Sessions already running keep theirs.",
            )
            .build();

        let extras = Extras::build(tool);
        let page = adw::PreferencesPage::new();
        page.add(&hero_group);
        page.add(&group);
        page.add(&extras.usage_group);
        page.add(&extras.rules_group);
        page.set_vexpand(true);

        let root_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root_box.append(&banner);
        root_box.append(&page);
        Self {
            tool,
            leader: gtk::CheckButton::new(),
            root: root_box,
            banner,
            badge_icon,
            pill,
            title,
            subtitle,
            group,
            rows: RefCell::new(Vec::new()),
            extras,
        }
    }

    fn root(&self) -> gtk::Widget {
        self.root.clone().upcast()
    }
}

fn login_hint(tool: Tool) -> &'static str {
    match tool {
        Tool::Claude => "Not signed in. Run “claude” and use /login",
        Tool::Codex => "Not signed in. Run “codex login”",
    }
}

/// Mask like API keys (`••••1234`): a few visible characters and a fixed
/// run of bullets, so the length isn't revealed either.
/// "jane.doe@gmail.com" → "ja••••@g••••.com"
pub fn mask_email(email: &str) -> String {
    const DOTS: &str = "••••";
    let head = |s: &str, n: usize| -> String { s.chars().take(n).collect() };
    let Some((local, domain)) = email.split_once('@') else {
        return format!("{}{DOTS}", head(email, 2));
    };
    let (name, tld) = domain.rsplit_once('.').unwrap_or((domain, ""));
    let tld = if tld.is_empty() { String::new() } else { format!(".{tld}") };
    format!("{}{DOTS}@{}{DOTS}{tld}", head(local, 2), head(name, 1))
}

fn subscription_detail(tool: Tool, status: &Status) -> Option<String> {
    let plan = match &status.mode {
        Mode::Subscription { plan, .. } => plan.clone(),
        _ => match tool {
            Tool::Claude => claude::subscription_plan(),
            Tool::Codex => codex::subscription_plan(),
        },
    };
    let brand = match tool {
        Tool::Claude => "Claude",
        Tool::Codex => "ChatGPT",
    };
    let plan = plan.map(|p| format!("{brand} {}", switcher::plan_label(&p)));
    match (plan, &status.account) {
        (Some(p), Some(a)) => Some(format!("{p} · {a}")),
        (Some(p), None) => Some(p),
        (None, Some(a)) => Some(a.clone()),
        (None, None) => None,
    }
}

fn hero_text(
    tool: Tool,
    status: &Status,
    store: &Store,
) -> (&'static str, Option<&'static str>, String, String) {
    match &status.mode {
        Mode::Subscription {
            signed_in: true,
            plan,
        } => {
            let brand = match tool {
                Tool::Claude => "Claude",
                Tool::Codex => "ChatGPT",
            };
            let title = match plan {
                Some(p) => format!("{brand} {}", switcher::plan_label(p)),
                None => format!("{brand} Account"),
            };
            let sub = status.account.clone().unwrap_or_else(|| "Signed in".into());
            (tool.icon_name(), Some("sub"), title, sub)
        }
        Mode::Subscription {
            signed_in: false, ..
        } => (
            "dialog-warning-symbolic",
            Some("warning"),
            "Not Signed In".into(),
            login_hint(tool).into(),
        ),
        Mode::Profile(id) => {
            let p = store.get(id);
            let name = p
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "API Key".into());
            let host = p
                .and_then(|p| p.base_url.as_deref())
                .map(short_host)
                .unwrap_or_else(|| default_host(tool).into());
            let sub = format!("{} · {host}", p.map(|p| p.masked()).unwrap_or_default());
            ("dialog-password-symbolic", Some("api"), name, sub)
        }
        Mode::External => (
            "dialog-warning-symbolic",
            Some("warning"),
            "Unmanaged API Key".into(),
            format!("{} uses a key set outside Keyshift", tool.name()),
        ),
    }
}

fn default_host(tool: Tool) -> &'static str {
    match tool {
        Tool::Claude => "api.anthropic.com",
        Tool::Codex => "api.openai.com",
    }
}

pub fn short_host(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    rest.split('/').next().unwrap_or(rest).to_owned()
}

fn clone_weak(
    weak: &Weak<Inner>,
    f: impl Fn(Rc<Inner>) + 'static,
) -> impl Fn(&adw::ApplicationWindow, &gio::SimpleAction, Option<&glib::Variant>) + 'static {
    let weak = weak.clone();
    move |_, _, _| {
        if let Some(inner) = weak.upgrade() {
            f(inner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mask_email;
    #[test]
    fn masks() {
        assert_eq!(mask_email("jane.doe@gmail.com"), "ja••••@g••••.com");
        assert_eq!(mask_email("a@b.co.uk"), "a••••@b••••.uk");
        assert_eq!(mask_email("nodomain"), "no••••");
    }
}
