mod extras;
mod key_dialog;
mod window;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::process::ExitCode;

const CSS: &str = r#"
.mode-hero {
  padding: 18px 6px 6px 6px;
}
/* Round card in the brand colour of the tool, white glyph on top. */
.mode-badge {
  min-width: 72px;
  min-height: 72px;
  border-radius: 999px;
  color: #ffffff;
}
.mode-badge.claude {
  background-color: #d97757; /* Claude terracotta */
}
.mode-badge.codex {
  background-color: #000000; /* OpenAI black */
  box-shadow: inset 0 0 0 1px rgb(255 255 255 / 14%);
}
/* Status label: a plain card, no colour. */
.mode-pill {
  padding: 3px 12px;
  border-radius: 999px;
  letter-spacing: 0.04em;
}
progressbar.usage-bar > trough {
  min-height: 8px;
  min-width: 110px;
  border-radius: 999px;
}
progressbar.usage-bar > trough > progress {
  min-height: 8px;
  border-radius: 999px;
  background-color: var(--accent-bg-color);
}
progressbar.usage-bar.warning > trough > progress {
  background-color: var(--warning-bg-color);
}
progressbar.usage-bar.error > trough > progress {
  background-color: var(--error-bg-color);
}
.usage-pct {
  font-weight: 600;
  margin-left: 6px;
}
row.warning .title {
  color: var(--warning-color);
}
"#;

pub fn run() -> ExitCode {
    gio::resources_register_include!("keyshift.gresource").expect("bundled resources");
    let app = adw::Application::builder()
        .application_id(crate::APP_ID)
        .flags(if std::env::var_os("KEYSHIFT_SCREENSHOT").is_some() {
            // Dev screenshots must not hand off to an already running instance.
            gio::ApplicationFlags::NON_UNIQUE
        } else {
            gio::ApplicationFlags::default()
        })
        .build();

    app.connect_startup(|app| {
        if let Some(display) = gdk::Display::default() {
            let provider = gtk::CssProvider::new();
            provider.load_from_string(CSS);
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
        glib::set_application_name("Keyshift");
        gtk::Window::set_default_icon_name(crate::APP_ID);
        setup_actions(app);
    });

    app.connect_activate(|app| {
        if let Some(win) = app.active_window() {
            win.present();
            return;
        }
        let win = window::build(app);
        win.present();
        if let Some(path) = std::env::var_os("KEYSHIFT_SCREENSHOT") {
            debug_screenshot(&win, path.into());
        }
    });

    // CLI arguments were already handled; hand GTK only argv[0].
    let code = app.run_with_args(&[std::env::args().next().unwrap_or_default()]);
    ExitCode::from(code.get() as u8)
}

fn setup_actions(app: &adw::Application) {
    let quit = gio::ActionEntry::builder("quit")
        .activate(|app: &adw::Application, _, _| app.quit())
        .build();
    let about = gio::ActionEntry::builder("about")
        .activate(|app: &adw::Application, _, _| show_about(app))
        .build();
    app.add_action_entries([quit, about]);

    app.set_accels_for_action("app.quit", &["<Control>q"]);
    app.set_accels_for_action("window.close", &["<Control>w"]);
    app.set_accels_for_action("win.add-key", &["<Control>n"]);
    app.set_accels_for_action("win.show-page::claude", &["<Alt>1"]);
    app.set_accels_for_action("win.show-page::codex", &["<Alt>2"]);
    app.set_accels_for_action("win.shortcuts", &["<Control>question"]);
}

fn show_about(app: &adw::Application) {
    let about = adw::AboutDialog::builder()
        .application_name("Keyshift")
        .application_icon(crate::APP_ID)
        .developer_name("Silke Pilon")
        .website("https://github.com/SilkePilon/keyshift")
        .issue_url("https://github.com/SilkePilon/keyshift/issues")
        .version(crate::VERSION)
        .comments("Switch Claude Code and Codex between your subscription and API keys.")
        .license_type(gtk::License::Gpl30)
        .build();
    about.add_credit_section(
        Some("Secrets"),
        &["API keys are stored in your login keyring (Secret Service)."],
    );
    if let Some(win) = app.active_window() {
        about.present(Some(&win));
    }
}

/// Development aid: render the window to a PNG after it settles.
fn debug_screenshot(win: &adw::ApplicationWindow, path: std::path::PathBuf) {
    if let Some(h) = std::env::var("KEYSHIFT_HEIGHT")
        .ok()
        .and_then(|h| h.parse().ok())
    {
        win.set_default_size(560, h);
    }
    if let Ok(page) = std::env::var("KEYSHIFT_PAGE") {
        let _ = WidgetExt::activate_action(win, "win.show-page", Some(&page.to_variant()));
    }
    if std::env::var_os("KEYSHIFT_ADD").is_some() {
        let _ = WidgetExt::activate_action(win, "win.add-key", None);
    }
    let win = win.clone();
    glib::timeout_add_local_once(std::time::Duration::from_millis(1200), move || {
        let paintable = gtk::WidgetPaintable::new(Some(&win));
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(&snapshot, win.width() as f64, win.height() as f64);
        if let (Some(node), Some(native)) = (snapshot.to_node(), win.native()) {
            let texture = native.renderer().unwrap().render_texture(node, None);
            if let Err(e) = texture.save_to_png(&path) {
                eprintln!("screenshot: {e}");
            }
        }
        win.application().unwrap().quit();
    });
}
