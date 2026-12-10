use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::atomic;

pub(crate) fn read(home: &Path, key: &str) -> Option<Value> {
    let text = std::fs::read_to_string(path(home)).ok()?;
    let mut value: Value = serde_json::from_str(&text).ok()?;
    value.get_mut(key).map(Value::take)
}

pub(crate) fn write(home: &Path, key: &str, value: Value) -> Option<String> {
    let file = path(home);
    atomic::update(&file, None, |current| {
        let mut config = match stored(current, &file)? {
            Some(config) => config,
            None => serde_json::json!({}),
        };
        config[key] = value;
        Ok(Some(text(config)?))
    })
    .err()
    .map(|error| error.to_string())
}

pub(crate) fn remove(home: &Path, key: &str) -> Option<String> {
    let file = path(home);
    atomic::update(&file, None, |current| {
        let Some(mut config) = stored(current, &file)? else {
            return Ok(None);
        };
        if let Some(map) = config.as_object_mut() {
            map.remove(key);
        }
        Ok(Some(text(config)?))
    })
    .err()
    .map(|error| error.to_string())
}

fn stored(current: Option<&[u8]>, file: &Path) -> std::io::Result<Option<Value>> {
    let Some(bytes) = current else {
        return Ok(None);
    };
    let value: Value = serde_json::from_slice(bytes).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not valid JSON: {error}", file.display()),
        )
    })?;
    if !value.is_object() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} does not hold a JSON object", file.display()),
        ));
    }
    Ok(Some(value))
}

fn text(config: Value) -> std::io::Result<Vec<u8>> {
    let mut text = serde_json::to_string_pretty(&config)?;
    text.push('\n');
    Ok(text.into_bytes())
}

fn path(home: &Path) -> PathBuf {
    home.join("config.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUNDS: usize = 8;
    const WRITERS: usize = 4;

    #[test]
    fn concurrent_writers_keep_every_key() {
        if crate::atomic::test_in_child() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        for round in 0..ROUNDS {
            let home = dir.path().join(format!("round-{round}"));
            std::thread::scope(|scope| {
                for writer in 0..WRITERS {
                    let home = home.clone();
                    scope.spawn(move || {
                        for value in 0..8 {
                            let key = format!("key{writer}");
                            assert_eq!(write(&home, &key, value.into()), None);
                        }
                    });
                }
            });
            let text = std::fs::read_to_string(path(&home)).unwrap();
            let config: Value = serde_json::from_str(&text).unwrap();
            for writer in 0..WRITERS {
                let key = format!("key{writer}");
                assert_eq!(config[&key], 7, "round {round} lost {key}: {text}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_write_that_cannot_replace_the_file_keeps_the_old_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        assert_eq!(write(home, "kept", true.into()), None);
        let before = std::fs::read(path(home)).unwrap();
        let writable = std::fs::metadata(home).unwrap().permissions();
        std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o500)).unwrap();
        let error = write(home, "lost", 1.into());
        std::fs::set_permissions(home, writable).unwrap();
        assert!(error.is_some(), "the write must report its failure");
        assert_eq!(std::fs::read(path(home)).unwrap(), before);
        assert_eq!(read(home, "kept"), Some(true.into()));
        assert_eq!(read(home, "lost"), None);
    }

    #[test]
    fn a_malformed_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        for malformed in [&b"{\"kept\": true, \"broken\": }"[..], b"[1, 2]"] {
            std::fs::write(path(home), malformed).unwrap();
            for error in [write(home, "lost", 1.into()), remove(home, "kept")] {
                let error = error.expect("a malformed file must be reported");
                assert!(error.contains("config.json"), "{error}");
                assert_eq!(std::fs::read(path(home)).unwrap(), malformed);
            }
            assert_eq!(read(home, "kept"), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_config_stays_a_link() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let linked = dir.path().join("dotfiles");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&linked).unwrap();
        let target = linked.join("config.json");
        std::fs::write(&target, "{\"kept\": true}\n").unwrap();
        symlink(&target, path(&home)).unwrap();
        assert_eq!(write(&home, "added", 1.into()), None);
        assert!(std::fs::symlink_metadata(path(&home)).unwrap().is_symlink());
        let config: Value = serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
        assert_eq!(config["kept"], true);
        assert_eq!(config["added"], 1);
        assert!(!linked.join("config.json.lock").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_write_keeps_the_files_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::write(path(home), "{}\n").unwrap();
        std::fs::set_permissions(path(home), std::fs::Permissions::from_mode(0o640)).unwrap();
        assert_eq!(write(home, "kept", true.into()), None);
        assert_eq!(
            std::fs::metadata(path(home)).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_is_left_alone() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        symlink(path(home), path(home)).unwrap();
        let error = write(home, "lost", 1.into());
        assert!(error.is_some(), "the read failure must be reported");
        assert!(
            std::fs::symlink_metadata(path(home)).unwrap().is_symlink(),
            "the unreadable path must not be replaced"
        );
    }
}
