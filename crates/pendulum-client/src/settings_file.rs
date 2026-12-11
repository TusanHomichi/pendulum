//! Reading and writing the player's `settings.json` without ever losing it.
//!
//! A missing file means first run and yields defaults. Any other file that this
//! build cannot use is either moved aside intact (damaged JSON) or left untouched
//! with saving locked for the session (unreadable, or written by a newer build),
//! and the caller gets a notice to show the player. Saves go through a sibling
//! temporary file and a rename, so a failed or interrupted write cannot truncate
//! the existing file.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pendulum_schema::{PLAYER_SETTINGS_VERSION, PlayerSettings};
use serde::Deserialize;

/// Why a settings file could not be used or saved.
#[derive(Debug, thiserror::Error)]
pub enum SettingsFileError {
    #[error("could not read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} is not valid settings JSON: {source}", path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error(
        "{} was written by a newer Pendulum (settings version {found}; this build reads up to {supported})",
        path.display()
    )]
    NewerVersion {
        path: PathBuf,
        found: u32,
        supported: u32,
    },
    #[error("could not move damaged {} aside to {}: {source}", path.display(), backup.display())]
    Backup {
        path: PathBuf,
        backup: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not encode settings: {source}")]
    Encode {
        #[source]
        source: serde_json::Error,
    },
    #[error("could not save {}: {source}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Whether this session may write the settings file.
#[derive(Debug, Clone)]
pub enum Persistence {
    Writable,
    /// The file on disk must stay as it is; changes live only in memory.
    Locked(Arc<SettingsFileError>),
}

/// What [`load`] found, ready for the client to use.
#[derive(Debug)]
pub struct LoadedSettings {
    pub settings: PlayerSettings,
    /// True when `settings` came from the player's file rather than defaults.
    pub from_file: bool,
    pub persistence: Persistence,
    /// A message the player should see, when the file could not be used as is.
    pub notice: Option<String>,
}

/// Only the version, so a newer build's file is recognised before the full layout
/// is checked against this build's.
#[derive(Deserialize)]
struct VersionProbe {
    #[serde(default)]
    version: u32,
}

/// Loads `path`, never discarding a file it cannot use.
pub fn load(path: &Path) -> LoadedSettings {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return LoadedSettings {
                settings: PlayerSettings::default(),
                from_file: false,
                persistence: Persistence::Writable,
                notice: None,
            };
        }
        Err(source) => {
            let error = SettingsFileError::Read {
                path: path.to_path_buf(),
                source,
            };
            return locked_defaults(error, "Pendulum started with default settings");
        }
    };

    if let Ok(probe) = serde_json::from_str::<VersionProbe>(&text)
        && probe.version > PLAYER_SETTINGS_VERSION
    {
        let error = SettingsFileError::NewerVersion {
            path: path.to_path_buf(),
            found: probe.version,
            supported: PLAYER_SETTINGS_VERSION,
        };
        return match serde_json::from_str::<PlayerSettings>(&text) {
            Ok(settings) => LoadedSettings {
                notice: Some(format!(
                    "{error}. Using the settings this build understands; changes this session will not be saved."
                )),
                settings,
                from_file: true,
                persistence: Persistence::Locked(Arc::new(error)),
            },
            Err(_) => locked_defaults(error, "Pendulum started with default settings"),
        };
    }

    match serde_json::from_str::<PlayerSettings>(&text) {
        Ok(settings) => LoadedSettings {
            settings,
            from_file: true,
            persistence: Persistence::Writable,
            notice: None,
        },
        Err(source) => {
            let damaged = SettingsFileError::Parse {
                path: path.to_path_buf(),
                source,
            };
            set_aside_damaged(path, &damaged)
        }
    }
}

/// Moves a damaged file to a backup that never overwrites an earlier one, then
/// starts from defaults. If the move fails, the file stays and saving is locked.
fn set_aside_damaged(path: &Path, damaged: &SettingsFileError) -> LoadedSettings {
    let backup = free_backup_path(path);
    match fs::rename(path, &backup) {
        Ok(()) => LoadedSettings {
            settings: PlayerSettings::default(),
            from_file: false,
            persistence: Persistence::Writable,
            notice: Some(format!(
                "{damaged}. It was kept as {} and Pendulum started with default settings.",
                backup.display()
            )),
        },
        Err(source) => {
            let error = SettingsFileError::Backup {
                path: path.to_path_buf(),
                backup,
                source,
            };
            locked_defaults(
                error,
                &format!("{damaged}. Pendulum started with default settings"),
            )
        }
    }
}

fn locked_defaults(error: SettingsFileError, what_happened: &str) -> LoadedSettings {
    LoadedSettings {
        notice: Some(format!(
            "{what_happened}; {error}. Changes this session will not be saved."
        )),
        settings: PlayerSettings::default(),
        from_file: false,
        persistence: Persistence::Locked(Arc::new(error)),
    }
}

/// `settings.json.damaged`, or `.damaged-2`, `.damaged-3`, ... if taken.
fn free_backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".damaged");
    let first = path.with_file_name(&name);
    if !first.exists() {
        return first;
    }
    (2_u32..)
        .map(|n| {
            let mut numbered = name.clone();
            numbered.push(format!("-{n}"));
            path.with_file_name(numbered)
        })
        .find(|candidate| !candidate.exists())
        .expect("an unused backup name exists")
}

/// Writes `settings` to `path` atomically: a sibling temporary file is written and
/// synced, then renamed over `path`.
pub fn save(path: &Path, settings: &PlayerSettings) -> Result<(), SettingsFileError> {
    let json = serde_json::to_string_pretty(settings)
        .map_err(|source| SettingsFileError::Encode { source })?;
    let write_error = |source| SettingsFileError::Write {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(write_error)?;
    }
    let mut temp_name = path.file_name().unwrap_or_default().to_os_string();
    temp_name.push(".tmp");
    let temp = path.with_file_name(temp_name);
    let written = File::create(&temp).and_then(|mut file| {
        file.write_all(json.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()
    });
    let result = written.and_then(|()| fs::rename(&temp, path));
    if result.is_err() && temp.is_file() {
        // The original file is untouched; drop the partial copy. If even that
        // fails, the stray `.tmp` is harmless and the write error is what matters.
        let _ = fs::remove_file(&temp);
    }
    result.map_err(write_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pendulum-settings-file-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_file_gives_defaults_without_creating_it() {
        let dir = temp_dir("missing");
        let path = dir.join("settings.json");
        let loaded = load(&path);
        assert_eq!(loaded.settings, PlayerSettings::default());
        assert!(!loaded.from_file);
        assert!(matches!(loaded.persistence, Persistence::Writable));
        assert!(loaded.notice.is_none());
        assert!(!path.exists());
    }

    #[test]
    fn damaged_file_is_kept_byte_for_byte_and_named_in_the_notice() {
        let dir = temp_dir("damaged");
        let path = dir.join("settings.json");
        let bytes = b"{ \"version\": 1, \"audio\": { \"master_volume\": 40, }";
        fs::write(&path, bytes).unwrap();

        let loaded = load(&path);
        let backup = dir.join("settings.json.damaged");
        assert_eq!(fs::read(&backup).unwrap(), bytes);
        assert!(!path.exists());
        assert_eq!(loaded.settings, PlayerSettings::default());
        assert!(!loaded.from_file);
        assert!(matches!(loaded.persistence, Persistence::Writable));
        let notice = loaded.notice.expect("player is told");
        assert!(notice.contains("settings.json.damaged"), "{notice}");
        assert!(notice.contains("line 1"), "{notice}");

        save(&path, &loaded.settings).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), bytes);
    }

    #[test]
    fn a_second_damaged_file_does_not_replace_the_first_backup() {
        let dir = temp_dir("damaged-twice");
        let path = dir.join("settings.json");
        fs::write(&path, b"first damage").unwrap();
        let _ = load(&path);
        fs::write(&path, b"second damage").unwrap();
        let _ = load(&path);
        assert_eq!(
            fs::read(dir.join("settings.json.damaged")).unwrap(),
            b"first damage"
        );
        assert_eq!(
            fs::read(dir.join("settings.json.damaged-2")).unwrap(),
            b"second damage"
        );
    }

    #[test]
    fn newer_version_is_used_in_memory_but_locked() {
        let dir = temp_dir("newer");
        let path = dir.join("settings.json");
        let text = format!(
            "{{\"version\": {}, \"audio\": {{\"master_volume\": 33}}, \"future_field\": true}}",
            PLAYER_SETTINGS_VERSION + 1
        );
        fs::write(&path, &text).unwrap();

        let loaded = load(&path);
        assert_eq!(loaded.settings.audio.master_volume, 33);
        assert!(loaded.from_file);
        let Persistence::Locked(error) = &loaded.persistence else {
            panic!("a newer file must lock saving");
        };
        assert!(matches!(**error, SettingsFileError::NewerVersion { .. }));
        assert!(loaded.notice.is_some());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn failed_save_leaves_the_existing_file_intact() {
        let dir = temp_dir("failed-save");
        let path = dir.join("settings.json");
        fs::write(&path, b"{\"version\": 1}").unwrap();
        // A directory where the temporary file must go makes the write fail.
        fs::create_dir(dir.join("settings.json.tmp")).unwrap();

        let err = save(&path, &PlayerSettings::default()).unwrap_err();
        assert!(matches!(err, SettingsFileError::Write { .. }), "{err}");
        assert_eq!(fs::read(&path).unwrap(), b"{\"version\": 1}");
    }

    #[test]
    fn save_round_trips() {
        let dir = temp_dir("round-trip");
        let path = dir.join("nested").join("settings.json");
        let mut settings = PlayerSettings::default();
        settings.audio.master_volume = 12;
        save(&path, &settings).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.settings, settings);
        assert!(loaded.from_file);
        assert!(!dir.join("nested").join("settings.json.tmp").exists());
    }
}
