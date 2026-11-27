//! Top-bar indicator (GNOME Shell extension) on/off.

use gtk::gio;
use gtk::prelude::*;

pub const EXTENSION_UUID: &str = "keyshift@silkepilon.github.io";

fn shell_settings() -> Option<gio::Settings> {
    let source = gio::SettingsSchemaSource::default()?;
    source.lookup("org.gnome.shell", true)?;
    Some(gio::Settings::new("org.gnome.shell"))
}

pub fn extension_installed() -> bool {
    let local = crate::fsutil::home()
        .join(".local/share/gnome-shell/extensions")
        .join(EXTENSION_UUID)
        .join("metadata.json");
    local.exists()
        || std::path::Path::new("/usr/share/gnome-shell/extensions")
            .join(EXTENSION_UUID)
            .exists()
}

pub fn indicator_enabled() -> bool {
    shell_settings().is_some_and(|s| {
        let on = s
            .strv("enabled-extensions")
            .iter()
            .any(|e| e == EXTENSION_UUID);
        let off = s
            .strv("disabled-extensions")
            .iter()
            .any(|e| e == EXTENSION_UUID);
        on && !off && !s.boolean("disable-user-extensions")
    })
}

pub fn set_indicator_enabled(enable: bool) -> Result<(), glib::BoolError> {
    let Some(s) = shell_settings() else {
        return Ok(());
    };
    let edit = |key: &str, add: bool| -> Result<(), glib::BoolError> {
        let mut list: Vec<String> = s.strv(key).iter().map(|g| g.to_string()).collect();
        list.retain(|e| e != EXTENSION_UUID);
        if add {
            list.push(EXTENSION_UUID.to_owned());
        }
        let refs: Vec<&str> = list.iter().map(String::as_str).collect();
        s.set_strv(key, refs)
    };
    edit("enabled-extensions", enable)?;
    edit("disabled-extensions", !enable)?;
    Ok(())
}

use gtk::glib;
