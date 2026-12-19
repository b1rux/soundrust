//! Каталоги данных приложения: %LOCALAPPDATA%\SoundRust.

use std::path::{Path, PathBuf};

fn local_base() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| directories::BaseDirs::new().map(|d| d.data_local_dir().to_path_buf()))
        .expect("не найден каталог локальных данных")
}

/// Корень данных приложения. Каталог создаётся при вызове.
pub fn data_dir() -> PathBuf {
    let dir = local_base().join("SoundRust");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Перенос данных со старого названия (Volna); вызывать при запуске до логов.
pub fn migrate_legacy() {
    let base = local_base();
    migrate_dir(&base.join("Volna"), &base.join("SoundRust"));
}

/// Перенести содержимое `old` в `new`: только то, чего в `new` ещё нет.
/// Занятые файлы (например, лог работающей старой версии) пропускаются.
fn migrate_dir(old: &Path, new: &Path) {
    if !old.is_dir() {
        return;
    }
    if !new.exists() && std::fs::rename(old, new).is_ok() {
        return;
    }
    let _ = std::fs::create_dir_all(new);
    if let Ok(entries) = std::fs::read_dir(old) {
        for e in entries.flatten() {
            let target = new.join(e.file_name());
            if !target.exists() {
                let _ = std::fs::rename(e.path(), target);
            }
        }
    }
    let _ = std::fs::remove_dir(old);
}

pub fn cache_dir() -> PathBuf {
    data_dir().join("cache")
}

pub fn state_file() -> PathBuf {
    data_dir().join("state.json")
}

pub fn logs_dir() -> PathBuf {
    data_dir().join("logs")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_under_localappdata() {
        let data = data_dir();
        assert!(data.ends_with("SoundRust"), "{data:?}");
        let local = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap());
        assert!(data.starts_with(&local), "{data:?} not under {local:?}");
        assert!(data.is_dir());
        for p in [cache_dir(), state_file(), logs_dir()] {
            assert!(p.starts_with(&data), "{p:?}");
            assert_ne!(p, data);
        }
    }

    #[test]
    fn migrate_moves_old_dir_once() {
        let t = tempfile::tempdir().unwrap();
        let (old, new) = (t.path().join("Volna"), t.path().join("SoundRust"));
        std::fs::create_dir_all(old.join("cache")).unwrap();
        std::fs::write(old.join("state.json"), "{}").unwrap();
        migrate_dir(&old, &new);
        assert!(!old.exists());
        assert!(new.join("state.json").is_file() && new.join("cache").is_dir());
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("state.json"), "old").unwrap();
        migrate_dir(&old, &new);
        assert_eq!(std::fs::read_to_string(new.join("state.json")).unwrap(), "{}", "новое не перезаписывается");
    }

    #[test]
    fn migrate_fills_new_dir_created_early() {
        let t = tempfile::tempdir().unwrap();
        let (old, new) = (t.path().join("Volna"), t.path().join("SoundRust"));
        std::fs::create_dir_all(old.join("webview")).unwrap();
        std::fs::write(old.join("state.json"), "{}").unwrap();
        std::fs::create_dir_all(new.join("logs")).unwrap();
        migrate_dir(&old, &new);
        assert!(new.join("state.json").is_file(), "состояние перенесено, хотя новая папка уже была");
        assert!(new.join("webview").is_dir());
    }
}
