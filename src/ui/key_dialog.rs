//! Add / edit / remove an API key profile.

use crate::model::{self, Profile, Tool};
use crate::switcher;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

pub fn present(
    parent: &adw::ApplicationWindow,
    tool: Tool,
    existing: Option<Profile>,
    on_done: impl Fn(String) + 'static,
) {
    let on_done = Rc::new(on_done);
    let editing = existing.is_some();

    let dialog = adw::Dialog::builder()
        .title(if editing {
            "Edit API Key"
        } else {
            "Add API Key"
        })
        .content_width(440)
        .build();

    let cancel = gtk::Button::with_label("Cancel");
    let save = gtk::Button::builder()
        .label(if editing { "Save" } else { "Add" })
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    let spinner = adw::Spinner::builder().visible(false).build();

    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel);
    header.pack_end(&save);
    header.pack_end(&spinner);

    // — Key —
    let name = adw::EntryRow::builder().title("Name").build();
    let key = adw::PasswordEntryRow::builder()
        .title(if editing {
            "New API Key (optional)"
        } else {
            "API Key"
        })
        .build();
    let main = adw::PreferencesGroup::builder()
        .description(match tool {
            Tool::Claude => "Create keys in the Claude Console under Settings → API Keys.",
            Tool::Codex => "Create keys on the OpenAI Platform under API keys.",
        })
        .build();
    main.add(&name);
    main.add(&key);

    // — Endpoint —
    let base_url = adw::EntryRow::builder()
        .title(match tool {
            Tool::Claude => "Base URL (e.g. https://gateway.example.com)",
            Tool::Codex => "Base URL (e.g. https://gateway.example.com/v1)",
        })
        .input_purpose(gtk::InputPurpose::Url)
        .build();
    let bearer = adw::SwitchRow::builder()
        .title("Send as Bearer Token")
        .subtitle("Uses ANTHROPIC_AUTH_TOKEN. Most gateways and OpenRouter need this.")
        .build();
    let endpoint = adw::PreferencesGroup::builder()
        .title("Custom Endpoint")
        .description("Leave empty to use the official API.")
        .build();
    endpoint.add(&base_url);
    if tool == Tool::Claude {
        endpoint.add(&bearer);
    }

    // — Remaining credit —
    let has_credit = existing.as_ref().is_some_and(|p| p.credit.is_some());
    let admin = adw::PasswordEntryRow::builder()
        .title(if has_credit {
            "New Admin Key (optional)"
        } else {
            "Admin Key"
        })
        .build();
    let balance = adw::EntryRow::builder()
        .title(if has_credit {
            "Reset Balance (USD, optional)"
        } else {
            "Current Balance (USD)"
        })
        .input_purpose(gtk::InputPurpose::Number)
        .build();
    let credit = adw::PreferencesGroup::builder()
        .title("Remaining Credit")
        .description(match tool {
            Tool::Claude => "Optional. Enter the balance shown in the Claude Console under Billing, and an Admin key (Settings → Admin Keys). Keyshift subtracts your organization's spend to show what's left.",
            Tool::Codex => "Optional. Enter the balance shown on the OpenAI Platform under Billing, and an Admin key (Organization → Admin Keys). Keyshift subtracts your organization's spend to show what's left.",
        })
        .build();
    credit.add(&balance);
    credit.add(&admin);
    if let Some(p) = existing.as_ref().filter(|p| p.credit.is_some()) {
        let c = p.credit.unwrap();
        let state = crate::state::State::load();
        let store = crate::model::Store::load().unwrap_or_default();
        let left = switcher::credit_left(p, &state)
            .map(|l| format!("{} left", crate::money::show_with(l, &store, &state)))
            .unwrap_or_else(|| "Not checked yet".into());
        let since = crate::timeutil::local_label(c.as_of);
        let info = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&left))
            .subtitle(glib::markup_escape_text(&{
                let mut s = format!(
                    "{} entered {since}",
                    crate::money::show_with(c.balance_cents, &store, &state)
                );
                if let (crate::money::Currency::Eur, Some(fx)) = (store.currency, &state.fx) {
                    s.push_str(&format!(" · 1 USD = {:.4} EUR (ECB, {})", fx.usd_to_eur, fx.date));
                }
                s
            }))
            .build();
        info.add_prefix(&gtk::Image::from_icon_name("object-select-symbolic"));
        credit.add(&info);
        let stop = adw::ButtonRow::builder()
            .title("Stop Tracking Credit")
            .build();
        let (id, on_done, d) = (p.id.clone(), on_done.clone(), dialog.downgrade());
        stop.connect_activated(move |_| {
            let (id, on_done, d) = (id.clone(), on_done.clone(), d.clone());
            glib::spawn_future_local(async move {
                let r = switcher::stop_credit(&id).await;
                if let Some(d) = d.upgrade() {
                    d.close();
                }
                on_done(match r {
                    Ok(()) => "Stopped tracking credit".into(),
                    Err(e) => format!("{e:#}"),
                });
            });
        });
        credit.add(&stop);
    }

    let page = adw::PreferencesPage::new();
    page.add(&main);
    page.add(&credit);
    page.add(&endpoint);

    if let Some(p) = &existing {
        name.set_text(&p.name);
        base_url.set_text(p.base_url.as_deref().unwrap_or(""));
        bearer.set_active(p.bearer);
        key.set_tooltip_text(Some(&format!("Current key ends in {}", p.last4)));

        let remove = adw::ButtonRow::builder()
            .title("Remove Key")
            .css_classes(["destructive-action"])
            .build();
        let danger = adw::PreferencesGroup::new();
        danger.add(&remove);
        page.add(&danger);

        let dialog_w = dialog.downgrade();
        let profile = p.clone();
        let on_done = on_done.clone();
        remove.connect_activated(move |_| {
            let Some(dialog) = dialog_w.upgrade() else {
                return;
            };
            confirm_remove(&dialog, profile.clone(), on_done.clone());
        });
    }

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&page));
    dialog.set_child(Some(&toolbar));

    // Validation
    let validate = {
        let (name, key, base_url, save) =
            (name.clone(), key.clone(), base_url.clone(), save.clone());
        let (admin, balance) = (admin.clone(), balance.clone());
        move || {
            let name_ok = !name.text().trim().is_empty();
            let key_text = key.text();
            let key_ok = if editing {
                true
            } else {
                !key_text.trim().is_empty()
            };
            let url = base_url.text();
            let url_ok = url.trim().is_empty() || valid_url(url.trim());
            if url_ok {
                base_url.remove_css_class("error");
            } else {
                base_url.add_css_class("error");
            }
            let bal = balance.text();
            let bal_ok = bal.trim().is_empty() || crate::billing::parse_dollars(&bal).is_some();
            if bal_ok {
                balance.remove_css_class("error");
            } else {
                balance.add_css_class("error");
            }
            let has_admin = !admin.text().trim().is_empty();
            let has_bal = !bal.trim().is_empty();
            // New tracking needs both; existing tracking can change either.
            let credit_ok = has_credit || has_admin == has_bal;
            let ok = name_ok && key_ok && url_ok && bal_ok && credit_ok;
            save.set_sensitive(ok);
            ok
        }
    };
    let validate = Rc::new(validate);
    for row in [
        name.upcast_ref::<adw::EntryRow>(),
        key.upcast_ref(),
        &base_url,
        admin.upcast_ref(),
        &balance,
    ] {
        let v = validate.clone();
        row.connect_changed(move |_| {
            v();
        });
        // Enter in any field submits.
        let save = save.clone();
        row.connect_entry_activated(move |_| {
            if save.is_sensitive() {
                save.emit_clicked();
            }
        });
    }
    validate();

    let d = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(d) = d.upgrade() {
            d.close();
        }
    });

    let focus = name.clone();
    let d = dialog.downgrade();
    save.connect_clicked(move |save| {
        if !validate() {
            return;
        }
        let Some(dialog) = d.upgrade() else { return };
        let url = base_url.text().trim().trim_end_matches('/').to_owned();
        let profile = Profile {
            id: existing
                .as_ref()
                .map(|p| p.id.clone())
                .unwrap_or_else(model::new_id),
            tool,
            name: name.text().trim().to_owned(),
            base_url: (!url.is_empty()).then_some(url),
            bearer: tool == Tool::Claude && bearer.is_active(),
            fingerprint: existing
                .as_ref()
                .map(|p| p.fingerprint.clone())
                .unwrap_or_default(),
            last4: existing
                .as_ref()
                .map(|p| p.last4.clone())
                .unwrap_or_default(),
            credit: existing.as_ref().and_then(|p| p.credit),
        };
        let admin_text = admin.text().trim().to_owned();
        let new_admin = (!admin_text.is_empty()).then_some(admin_text);
        let new_balance = crate::billing::parse_dollars(&balance.text());
        let key_text = key.text().trim().to_owned();
        let new_key = (!key_text.is_empty()).then_some(key_text);

        save.set_sensitive(false);
        spinner.set_visible(true);
        page.set_sensitive(false);

        let on_done = on_done.clone();
        let (spinner, page, save) = (spinner.clone(), page.clone(), save.clone());
        let editing = existing.is_some();
        glib::spawn_future_local(async move {
            let result = switcher::save_profile(profile, new_key.as_deref()).await;
            // The key is saved even if credit setup fails, so close either way then.
            let credit_err = match &result {
                Ok(p) if new_admin.is_some() || new_balance.is_some() => {
                    switcher::set_credit(&p.id, new_admin, new_balance)
                        .await
                        .err()
                }
                _ => None,
            };
            spinner.set_visible(false);
            page.set_sensitive(true);
            match (result, credit_err) {
                (Ok(p), None) => {
                    dialog.close();
                    on_done(if editing {
                        format!("Saved “{}”", p.name)
                    } else {
                        format!("Added “{}”", p.name)
                    });
                }
                (Ok(p), Some(e)) => {
                    dialog.close();
                    on_done(format!(
                        "Saved “{}”, but credit tracking failed: {e:#}",
                        p.name
                    ));
                }
                (Err(e), _) => {
                    save.set_sensitive(true);
                    let alert =
                        adw::AlertDialog::new(Some("Couldn't Save Key"), Some(&format!("{e:#}")));
                    alert.add_response("ok", "OK");
                    alert.present(Some(&dialog));
                }
            }
        });
    });

    dialog.present(Some(parent));
    focus.grab_focus();
}

fn confirm_remove(dialog: &adw::Dialog, profile: Profile, on_done: Rc<dyn Fn(String)>) {
    let alert = adw::AlertDialog::new(
        Some(&format!("Remove “{}”?", profile.name)),
        Some(&format!(
            "The key is deleted from your keyring. If {} is using it, it switches back to your subscription.",
            profile.tool.name()
        )),
    );
    alert.add_responses(&[("cancel", "Cancel"), ("remove", "Remove")]);
    alert.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");

    let d = dialog.downgrade();
    alert.connect_response(None, move |_, response| {
        if response != "remove" {
            return;
        }
        let (profile, on_done, d) = (profile.clone(), on_done.clone(), d.clone());
        glib::spawn_future_local(async move {
            let result = switcher::delete_profile(&profile.id).await;
            if let Some(dialog) = d.upgrade() {
                dialog.close();
            }
            on_done(match result {
                Ok(()) => format!("Removed “{}”", profile.name),
                Err(e) => format!("Couldn't remove key: {e:#}"),
            });
        });
    });
    alert.present(Some(dialog));
}

fn valid_url(s: &str) -> bool {
    let Some((scheme, rest)) = s.split_once("://") else {
        return false;
    };
    matches!(scheme, "http" | "https") && !rest.is_empty() && !rest.contains(char::is_whitespace)
}
