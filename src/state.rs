//! Состояние между запусками: `%LOCALAPPDATA%\SoundRust\state.json`.

use std::path::Path;

use serde::{Deserialize, Serialize};

pub use crate::queue::{QueueSource, Repeat};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppState {
    /// 0..=1.
    pub volume: f32,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub last_track_id: Option<u64>,
    pub last_position_ms: u64,
    pub queue_source: Option<QueueSource>,
}

impl Default for AppState {
    fn default() -> Self {
        Self { volume: 0.8, shuffle: false, repeat: Repeat::Off, last_track_id: None, last_position_ms: 0, queue_source: None }
    }
}

impl AppState {
    /// Нет файла или он битый — значения по умолчанию.
    pub fn load(path: &Path) -> Self {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Атомарная запись: временный файл и переименование.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("state.json");
        let s = AppState {
            volume: 0.5,
            shuffle: true,
            repeat: Repeat::All,
            last_track_id: Some(42),
            last_position_ms: 61_000,
            queue_source: Some(QueueSource::Playlist(7)),
        };
        s.save(&p).unwrap();
        assert_eq!(AppState::load(&p), s);
    }

    #[test]
    fn state_defaults_on_corrupt_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("state.json");
        assert_eq!(AppState::load(&p), AppState::default(), "файла нет");
        std::fs::write(&p, "{битый").unwrap();
        let s = AppState::load(&p);
        assert_eq!(s, AppState::default());
        assert_eq!(s.volume, 0.8);
    }
}
