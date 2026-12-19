//! Медиаклавиши и плитка Windows (SMTC) через souvlaki.

use std::ffi::c_void;
use std::time::Duration;

use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, PlatformConfig};

use crate::player::PlaybackState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKey {
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
}

pub struct MediaKeys {
    controls: MediaControls,
}

/// Подключиться к системным медиаэлементам через окно `hwnd`.
pub fn attach(hwnd: *mut c_void, on_event: impl Fn(MediaKey) + Send + 'static) -> Option<MediaKeys> {
    let config = PlatformConfig { display_name: "SoundRust", dbus_name: "soundrust", hwnd: Some(hwnd) };
    let mut controls = MediaControls::new(config).map_err(|e| tracing::warn!("медиаклавиши: {e:?}")).ok()?;
    controls
        .attach(move |e| {
            let key = match e {
                MediaControlEvent::Play => MediaKey::Play,
                MediaControlEvent::Pause => MediaKey::Pause,
                MediaControlEvent::Toggle => MediaKey::Toggle,
                MediaControlEvent::Next => MediaKey::Next,
                MediaControlEvent::Previous => MediaKey::Previous,
                _ => return,
            };
            on_event(key);
        })
        .map_err(|e| tracing::warn!("медиаклавиши: {e:?}"))
        .ok()?;
    Some(MediaKeys { controls })
}

impl MediaKeys {
    pub fn set_metadata(&mut self, title: &str, artist: &str, cover_url: Option<&str>, duration: Duration) {
        let _ = self.controls.set_metadata(MediaMetadata {
            title: Some(title),
            artist: Some(artist),
            album: None,
            cover_url,
            duration: Some(duration),
        });
    }

    pub fn set_playback(&mut self, state: PlaybackState) {
        let p = match state {
            PlaybackState::Playing | PlaybackState::Loading => MediaPlayback::Playing { progress: None },
            PlaybackState::Paused => MediaPlayback::Paused { progress: None },
            _ => MediaPlayback::Stopped,
        };
        let _ = self.controls.set_playback(p);
    }
}
