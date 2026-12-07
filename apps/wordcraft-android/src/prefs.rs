//! Android settings, user dictionary, and user font loading inside app-private storage.

use std::path::PathBuf;
use std::time::Duration;

use craft::settings::{LoadReport, Location, OpenOptions, SettingsStore, SharedSettings};
use wordcraft_ui_egui::prefs::Prefs;

/// Opens the settings store under `settings_dir`, flushing edits quickly because Android can
/// stop a backgrounded process without invoking exit hooks.
pub fn open(settings_dir: Option<PathBuf>) -> (SharedSettings<Prefs>, LoadReport) {
    let options = match settings_dir {
        Some(dir) => OpenOptions::new(Location::Dir(dir)).debounce(Duration::from_millis(250)),
        None => OpenOptions::new(Location::Memory),
    };
    let (store, report) = SettingsStore::<Prefs>::open_with(options);
    (SharedSettings::new(store), report)
}

/// Loads user-added fonts from `<settings_dir>/fonts`.
pub fn load_user_fonts() {
    let Some(dir) = wordcraft_control_key::settings_dir().map(|d| d.join("fonts")) else {
        return;
    };
    let (loaded, skipped) = wordcraft_fonts::FontDb::global().load_user_fonts(&dir);
    if !loaded.is_empty() || !skipped.is_empty() {
        log::info!("user fonts: {} loaded, {} skipped from {}", loaded.len(), skipped.len(), dir.display());
    }
}

/// Loads `custom-dictionary.txt` from `settings_dir` into `session` and `settings`.
pub fn load_user_dictionary(session: &mut wordcraft_engine::Session, settings: &SharedSettings<Prefs>) {
    let Some(default_path) = wordcraft_control_key::settings_dir().map(|b| b.join(wordcraft_engine::Session::USER_DICT_FILE)) else {
        return;
    };
    session.default_user_dict_path = Some(default_path.clone());
    session.user_dict_path = Some(default_path.clone());
    if !default_path.is_file() {
        return;
    }
    let words = wordcraft_proof::load_user_dictionary(&default_path);
    settings.lock().update(|prefs| {
        for word in words {
            if !prefs.dictionary.contains(&word) {
                prefs.dictionary.push(word);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_and_persists_prefs_in_app_dir() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, _report) = open(Some(dir.path().to_path_buf()));
        settings.lock().update(|p| p.author = Some("Android User".into()));
        settings.lock().flush().unwrap();

        let (reloaded, _) = open(Some(dir.path().to_path_buf()));
        assert_eq!(reloaded.lock().get().author.as_deref(), Some("Android User"));
    }
}
