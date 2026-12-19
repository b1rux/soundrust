//! Модели ответов внутреннего API SoundCloud (api-v2).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserShort {
    pub id: u64,
    pub username: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub permalink_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: u64,
    pub username: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub followers_count: u64,
    #[serde(default)]
    pub track_count: u64,
    #[serde(default)]
    pub permalink_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Format {
    /// `progressive` или `hls`.
    pub protocol: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transcoding {
    pub url: String,
    #[serde(default)]
    pub preset: String,
    pub format: Format,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Media {
    #[serde(default)]
    pub transcodings: Vec<Transcoding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Track {
    pub id: u64,
    pub title: String,
    pub user: UserShort,
    #[serde(rename = "duration")]
    pub duration_ms: u64,
    #[serde(default)]
    pub artwork_url: Option<String>,
    #[serde(default)]
    pub waveform_url: Option<String>,
    #[serde(default)]
    pub permalink_url: String,
    #[serde(default)]
    pub policy: Option<String>,
    #[serde(default)]
    pub media: Media,
    /// Нужен для получения URL потока.
    #[serde(default)]
    pub track_authorization: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtSize {
    /// 67×67 — строки списков.
    Small,
    /// 300×300 — экран «Сейчас играет».
    Large,
}

impl Track {
    /// Обложка нужного размера; без обложки — аватар автора.
    pub fn artwork(&self, size: ArtSize) -> Option<String> {
        let url = self.artwork_url.as_ref().or(self.user.avatar_url.as_ref())?;
        let suffix = match size {
            ArtSize::Small => "-t67x67.",
            ArtSize::Large => "-t300x300.",
        };
        Some(url.replacen("-large.", suffix, 1))
    }

    /// Поток для воспроизведения: progressive MP3 → HLS MP3 → HLS AAC.
    /// Opus и треки с политикой SNIP/BLOCK не воспроизводятся.
    pub fn select_transcoding(&self) -> Option<&Transcoding> {
        if matches!(self.policy.as_deref(), Some("SNIP" | "BLOCK")) {
            return None;
        }
        // Сравнивается тип без параметров: `audio/mpegurl` (abr) не равен `audio/mpeg`.
        let find = |protocol: &str, mime: &str| {
            self.media.transcodings.iter().find(|t| {
                t.format.protocol == protocol && t.format.mime_type.split(';').next().map(str::trim) == Some(mime)
            })
        };
        find("progressive", "audio/mpeg")
            .or_else(|| find("hls", "audio/mpeg"))
            .or_else(|| find("hls", "audio/mp4"))
    }

    pub fn is_playable(&self) -> bool {
        self.select_transcoding().is_some()
    }
}

/// В плейлистах api-v2 часть треков приходит только с `id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
#[allow(clippy::large_enum_variant)] // заглушки короткоживущие, Box лишний
pub enum TrackOrStub {
    Full(Track),
    Stub { id: u64 },
}

impl TrackOrStub {
    pub fn id(&self) -> u64 {
        match self {
            TrackOrStub::Full(t) => t.id,
            TrackOrStub::Stub { id } => *id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playlist {
    pub id: u64,
    pub title: String,
    pub user: UserShort,
    #[serde(default)]
    pub artwork_url: Option<String>,
    #[serde(default)]
    pub track_count: u32,
    #[serde(default)]
    pub tracks: Vec<TrackOrStub>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "RawFeedItem")]
pub enum FeedItem {
    Track { track: Track, reposted_by: Option<UserShort> },
    Playlist { playlist: Playlist, reposted_by: Option<UserShort> },
    /// Неизвестный тип элемента ленты — пропускается интерфейсом.
    Other,
}

#[derive(Deserialize)]
struct RawFeedItem {
    #[serde(rename = "type")]
    kind: String,
    user: Option<UserShort>,
    track: Option<Track>,
    playlist: Option<Playlist>,
}

impl From<RawFeedItem> for FeedItem {
    fn from(r: RawFeedItem) -> Self {
        let repost = r.kind.ends_with("-repost");
        let reposted_by = if repost { r.user } else { None };
        match (r.track, r.playlist) {
            (Some(track), _) => FeedItem::Track { track, reposted_by },
            (None, Some(playlist)) => FeedItem::Playlist { playlist, reposted_by },
            _ => FeedItem::Other,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page<T> {
    pub collection: Vec<T>,
    #[serde(default)]
    pub next_href: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    fn track() -> Track {
        serde_json::from_str(&fixture("track.json")).unwrap()
    }

    #[test]
    fn parse_track() {
        let t = track();
        assert_eq!(t.id, 123);
        assert_eq!(t.title, "Deep Blue");
        assert_eq!(t.duration_ms, 302_000);
        assert_eq!(t.user.username, "Ambient Set");
        assert_eq!(t.media.transcodings.len(), 4);
    }

    #[test]
    fn select_transcoding_prefers_progressive_mp3() {
        let t = track();
        let tr = t.select_transcoding().unwrap();
        assert_eq!(tr.format.protocol, "progressive");
        assert_eq!(tr.format.mime_type, "audio/mpeg");
    }

    #[test]
    fn select_transcoding_falls_back_to_hls_mp3() {
        let mut t = track();
        t.media.transcodings.retain(|x| x.format.protocol != "progressive");
        let tr = t.select_transcoding().unwrap();
        assert_eq!(tr.format.protocol, "hls");
        assert_eq!(tr.format.mime_type, "audio/mpeg");
    }

    #[test]
    fn select_transcoding_then_hls_aac() {
        let mut t = track();
        t.media.transcodings.retain(|x| x.format.mime_type != "audio/mpeg");
        let tr = t.select_transcoding().unwrap();
        assert!(tr.format.mime_type.starts_with("audio/mp4"));
    }

    #[test]
    fn select_transcoding_ignores_abr_mpegurl() {
        // Реальный набор SoundCloud (декабрь 2026): только AAC и адаптивный abr_sq.
        let mut t = track();
        let abr: Transcoding = serde_json::from_str(
            r#"{"url":"https://x/abr","preset":"abr_sq","format":{"protocol":"hls","mime_type":"audio/mpegurl"}}"#,
        )
        .unwrap();
        t.media.transcodings.retain(|x| x.format.mime_type.starts_with("audio/mp4"));
        t.media.transcodings.insert(0, abr);
        let tr = t.select_transcoding().unwrap();
        assert!(tr.format.mime_type.starts_with("audio/mp4"), "выбран {}", tr.preset);
    }

    #[test]
    fn select_transcoding_none_for_opus_only() {
        let mut t = track();
        t.media.transcodings.retain(|x| x.format.mime_type.contains("opus"));
        assert!(t.select_transcoding().is_none());
    }

    #[test]
    fn select_transcoding_none_for_snip_or_block() {
        for p in ["SNIP", "BLOCK"] {
            let mut t = track();
            t.policy = Some(p.into());
            assert!(t.select_transcoding().is_none(), "{p}");
        }
    }

    #[test]
    fn parse_feed_kinds() {
        let page: Page<FeedItem> = serde_json::from_str(&fixture("feed.json")).unwrap();
        assert_eq!(page.collection.len(), 4);
        assert!(page.next_href.is_some());
        match &page.collection[0] {
            FeedItem::Track { track, reposted_by } => {
                assert_eq!(track.id, 1);
                assert!(reposted_by.is_none());
            }
            other => panic!("{other:?}"),
        }
        match &page.collection[1] {
            FeedItem::Track { reposted_by, .. } => assert_eq!(reposted_by.as_ref().unwrap().username, "Friend"),
            other => panic!("{other:?}"),
        }
        match &page.collection[2] {
            FeedItem::Playlist { playlist, reposted_by } => {
                assert_eq!(playlist.id, 50);
                assert!(reposted_by.is_none());
            }
            other => panic!("{other:?}"),
        }
        match &page.collection[3] {
            FeedItem::Playlist { reposted_by, .. } => assert!(reposted_by.is_some()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parse_playlist_with_stubs() {
        let p: Playlist = serde_json::from_str(&fixture("playlist.json")).unwrap();
        assert_eq!(p.tracks.len(), 3);
        assert!(matches!(&p.tracks[0], TrackOrStub::Full(t) if t.id == 1));
        assert!(matches!(p.tracks[1], TrackOrStub::Stub { id: 2 }));
        assert!(matches!(p.tracks[2], TrackOrStub::Stub { id: 3 }));
    }

    #[test]
    fn artwork_size_substitution() {
        let t = track();
        assert_eq!(t.artwork(ArtSize::Large).unwrap(), "https://i1.sndcdn.com/artworks-abc-t300x300.jpg");
        assert_eq!(t.artwork(ArtSize::Small).unwrap(), "https://i1.sndcdn.com/artworks-abc-t67x67.jpg");
        let mut t = t;
        t.artwork_url = None;
        assert_eq!(t.artwork(ArtSize::Small).unwrap(), "https://i1.sndcdn.com/avatars-x-t67x67.jpg");
    }
}
