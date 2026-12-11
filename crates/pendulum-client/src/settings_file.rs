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
use std::sync::atomic::{AtomicU64, Ordering};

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
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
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

    // Strip an optional UTF-8 BOM (older editors on Windows write one) so valid
    // files load cleanly, while invalid UTF-8 still parses as damaged JSON.
    let slice = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);

    if let Ok(probe) = serde_json::from_slice::<VersionProbe>(slice)
        && probe.version > PLAYER_SETTINGS_VERSION
    {
        let error = SettingsFileError::NewerVersion {
            path: path.to_path_buf(),
            found: probe.version,
            supported: PLAYER_SETTINGS_VERSION,
        };
        return match serde_json::from_slice::<PlayerSettings>(slice) {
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

    match serde_json::from_slice::<PlayerSettings>(slice) {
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
    match move_to_backup(path) {
        Ok(backup) => LoadedSettings {
            settings: PlayerSettings::default(),
            from_file: false,
            persistence: Persistence::Writable,
            notice: Some(format!(
                "{damaged}. It was kept as {} and Pendulum started with default settings.",
                backup.display()
            )),
        },
        Err((backup, source)) => {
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

/// Moves `path` to `<name>.damaged`, `.damaged-2`, ... without overwriting an
/// existing backup (or dangling symlink) at the destination.
fn move_to_backup(path: &Path) -> Result<PathBuf, (PathBuf, io::Error)> {
    let base_name = path.file_name().unwrap_or_default().to_os_string();
    let mut first_name = base_name.clone();
    first_name.push(".damaged");

    for index in 1_u32.. {
        let candidate = if index == 1 {
            path.with_file_name(&first_name)
        } else {
            let mut numbered = first_name.clone();
            numbered.push(format!("-{index}"));
            path.with_file_name(numbered)
        };

        #[cfg(unix)]
        match fs::hard_link(path, &candidate) {
            Ok(()) => match fs::remove_file(path) {
                Ok(()) => return Ok(candidate),
                Err(err) => {
                    let _ = fs::remove_file(&candidate);
                    return Err((candidate, err));
                }
            },
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) if err.kind() == io::ErrorKind::Unsupported => {}
            Err(err) => return Err((candidate, err)),
        }

        match fs::symlink_metadata(&candidate) {
            Ok(_) => continue,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return match fs::rename(path, &candidate) {
                    Ok(()) => Ok(candidate),
                    Err(rename_err) => Err((candidate, rename_err)),
                };
            }
            Err(err) => return Err((candidate, err)),
        }
    }
    unreachable!("unbounded backup index exhausted")
}

static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn resolve_save_target(path: &Path) -> io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..32 {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = fs::read_link(&current)?;
                current = if link.is_absolute() {
                    link
                } else if let Some(parent) = current.parent().filter(|p| !p.as_os_str().is_empty())
                {
                    parent.join(link)
                } else {
                    link
                };
            }
            Ok(_) => return Ok(current),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("too many symlink levels resolving {}", path.display()),
    ))
}

fn create_unique_temp(target: &Path) -> io::Result<(PathBuf, File)> {
    let file_name = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "settings path has no file name",
        )
    })?;
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut temp_name = file_name.to_os_string();
        temp_name.push(format!(".{pid}-{seq}.tmp"));
        let candidate = target.with_file_name(temp_name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique temporary settings file",
    ))
}

/// Writes `settings` to `path` atomically: symlinks are followed, read-only targets
/// fail without being replaced, and a unique sibling temporary file is written,
/// synced, and renamed over the target.
pub fn save(path: &Path, settings: &PlayerSettings) -> Result<(), SettingsFileError> {
    let json = serde_json::to_string_pretty(settings)
        .map_err(|source| SettingsFileError::Encode { source })?;
    let write_error = |source| SettingsFileError::Write {
        path: path.to_path_buf(),
        source,
    };
    let target = resolve_save_target(path).map_err(write_error)?;
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(write_error)?;
    }
    let existing_perms = match fs::metadata(&target) {
        Ok(meta) => {
            if meta.is_dir() {
                return Err(write_error(io::Error::new(
                    io::ErrorKind::IsADirectory,
                    "settings path is a directory",
                )));
            }
            let perms = meta.permissions();
            if perms.readonly() {
                return Err(write_error(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "settings file is read-only",
                )));
            }
            Some(perms)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(write_error(err)),
    };
    let (temp, file) = create_unique_temp(&target).map_err(write_error)?;
    let write_and_rename = |mut temp_file: File| -> io::Result<()> {
        if let Some(perms) = existing_perms {
            temp_file.set_permissions(perms)?;
        }
        temp_file.write_all(json.as_bytes())?;
        temp_file.write_all(b"\n")?;
        temp_file.sync_all()?;
        drop(temp_file);
        fs::rename(&temp, &target)
    };
    let result = write_and_rename(file);
    if result.is_err() {
        // Drop the partial copy; the original file is untouched.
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
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&path, perms).unwrap();

        let err = save(&path, &PlayerSettings::default()).unwrap_err();
        assert!(matches!(err, SettingsFileError::Write { .. }), "{err}");
        assert_eq!(fs::read(&path).unwrap(), b"{\"version\": 1}");

        let mut rw = fs::metadata(&path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        rw.set_readonly(false);
        let _ = fs::set_permissions(&path, rw);
    }

    #[test]
    fn unreadable_file_locks_saving_and_leaves_bytes_untouched() {
        let dir = temp_dir("unreadable");
        let path = dir.join("settings.json");
        fs::create_dir(&path).unwrap();

        let loaded = load(&path);
        assert!(!loaded.from_file);
        assert_eq!(loaded.settings, PlayerSettings::default());
        assert!(loaded.notice.is_some());
        assert!(matches!(
            &loaded.persistence,
            Persistence::Locked(err) if matches!(**err, SettingsFileError::Read { .. })
        ));
        assert!(!dir.join("settings.json.damaged").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let file_dir = temp_dir("unreadable-perm");
            let file_path = file_dir.join("settings.json");
            let raw = b"{\"version\": 1, \"audio\": {\"master_volume\": 42}}";
            fs::write(&file_path, raw).unwrap();
            fs::set_permissions(&file_path, fs::Permissions::from_mode(0o000)).unwrap();

            let loaded = load(&file_path);
            fs::set_permissions(&file_path, fs::Permissions::from_mode(0o644)).unwrap();

            assert!(!loaded.from_file);
            assert_eq!(loaded.settings, PlayerSettings::default());
            assert!(loaded.notice.is_some());
            assert!(matches!(
                &loaded.persistence,
                Persistence::Locked(err) if matches!(**err, SettingsFileError::Read { .. })
            ));
            assert_eq!(fs::read(&file_path).unwrap(), raw);
            assert!(!file_dir.join("settings.json.damaged").exists());
        }
    }

    #[test]
    fn newer_unparseable_layout_locks_saving_and_leaves_bytes_untouched() {
        let dir = temp_dir("newer-unparseable");
        let path = dir.join("settings.json");
        let text = format!(
            "{{\"version\": {}, \"audio\": \"incompatible-future-shape\"}}",
            PLAYER_SETTINGS_VERSION + 1
        );
        fs::write(&path, &text).unwrap();

        let loaded = load(&path);
        assert!(!loaded.from_file);
        assert_eq!(loaded.settings, PlayerSettings::default());
        assert!(loaded.notice.is_some());
        assert!(matches!(
            &loaded.persistence,
            Persistence::Locked(err)
                if matches!(
                    **err,
                    SettingsFileError::NewerVersion {
                        found,
                        supported,
                        ..
                    } if found == PLAYER_SETTINGS_VERSION + 1 && supported == PLAYER_SETTINGS_VERSION
                )
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert!(!dir.join("settings.json.damaged").exists());
    }

    #[test]
    fn invalid_utf8_is_set_aside_as_damaged_instead_of_locking() {
        let dir = temp_dir("invalid-utf8");
        let path = dir.join("settings.json");
        let truncated = b"{\"audio\": \"caf\xc3";
        fs::write(&path, truncated).unwrap();

        let loaded = load(&path);
        assert!(!loaded.from_file);
        assert!(matches!(loaded.persistence, Persistence::Writable));
        assert!(loaded.notice.is_some());
        assert!(!path.exists());
        assert_eq!(
            fs::read(dir.join("settings.json.damaged")).unwrap(),
            truncated
        );
    }

    #[test]
    fn utf8_bom_valid_settings_loads_cleanly() {
        let dir = temp_dir("utf8-bom");
        let path = dir.join("settings.json");
        let mut bytes = b"\xEF\xBB\xBF".to_vec();
        bytes.extend_from_slice(br#"{"version": 1, "audio": {"master_volume": 27}}"#);
        fs::write(&path, &bytes).unwrap();

        let loaded = load(&path);
        assert!(loaded.from_file);
        assert!(matches!(loaded.persistence, Persistence::Writable));
        assert!(loaded.notice.is_none());
        assert_eq!(loaded.settings.audio.master_volume, 27);
        assert!(!dir.join("settings.json.damaged").exists());
    }

    #[cfg(unix)]
    #[test]
    fn save_follows_symlink_and_preserves_link() {
        use std::os::unix::fs::symlink;

        let dir = temp_dir("symlink-save");
        let real = dir.join("real_settings.json");
        let link = dir.join("settings.json");
        fs::write(&real, br#"{"version": 1, "audio": {"master_volume": 80}}"#).unwrap();
        symlink(&real, &link).unwrap();

        let mut settings = load(&link).settings;
        assert_eq!(settings.audio.master_volume, 80);
        settings.audio.master_volume = 11;
        save(&link, &settings).unwrap();

        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let saved: PlayerSettings =
            serde_json::from_str(&fs::read_to_string(&real).unwrap()).unwrap();
        assert_eq!(saved.audio.master_volume, 11);
    }

    #[test]
    fn save_ignores_stale_fixed_tmp_and_cleans_up_own_tmp() {
        let dir = temp_dir("stale-tmp");
        let path = dir.join("settings.json");
        fs::create_dir(dir.join("settings.json.tmp")).unwrap();

        let mut settings = PlayerSettings::default();
        settings.audio.master_volume = 65;
        save(&path, &settings).unwrap();

        assert!(dir.join("settings.json.tmp").is_dir());
        let loaded = load(&path);
        assert_eq!(loaded.settings.audio.master_volume, 65);
        let stray_tmps: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                let name = e.file_name();
                let s = name.to_string_lossy();
                s.starts_with("settings.json.") && s.ends_with(".tmp") && s != "settings.json.tmp"
            })
            .collect();
        assert!(stray_tmps.is_empty(), "{stray_tmps:?}");
    }

    #[cfg(unix)]
    #[test]
    fn save_preserves_existing_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("preserve-perms");
        let path = dir.join("settings.json");
        fs::write(&path, br#"{"version": 1}"#).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let mut settings = PlayerSettings::default();
        settings.audio.master_volume = 55;
        save(&path, &settings).unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn damaged_backup_skips_dangling_symlink() {
        use std::os::unix::fs::symlink;

        let dir = temp_dir("dangling-backup");
        let path = dir.join("settings.json");
        let dangling = dir.join("settings.json.damaged");
        symlink(dir.join("missing-target"), &dangling).unwrap();
        fs::write(&path, b"{damaged").unwrap();

        let loaded = load(&path);
        assert!(!loaded.from_file);
        assert!(matches!(loaded.persistence, Persistence::Writable));
        assert!(
            fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read(dir.join("settings.json.damaged-2")).unwrap(),
            b"{damaged"
        );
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
