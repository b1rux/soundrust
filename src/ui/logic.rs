//! Чистая логика экранов — отделена от Slint, чтобы её можно было тестировать.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::api::ApiError;
use crate::api::models::{ArtSize, FeedItem, Playlist, Track, User};
use crate::likes::LikeStore;
use crate::player::{PlayerCommand, Protocol};
use crate::ui::format::format_duration;

/// Строка списка без типов Slint (картинка приходит позже по `art_url`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Row {
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub artist_id: u64,
    pub duration: String,
    pub liked: bool,
    pub playable: bool,
    pub playing: bool,
    pub repost_by: String,
    pub playlist_id: u64,
    pub art_url: Option<String>,
}

/// Карточка плейлиста или исполнителя.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Card {
    pub id: u64,
    pub title: String,
    pub subtitle: String,
    pub art_url: Option<String>,
}

pub fn track_row(t: &Track, likes: &LikeStore, repost_by: Option<&str>, playing_id: Option<u64>) -> Row {
    Row {
        id: t.id,
        title: t.title.clone(),
        artist: t.user.username.clone(),
        artist_id: t.user.id,
        duration: format_duration(t.duration_ms),
        liked: likes.is_liked(t.id),
        playable: t.is_playable(),
        playing: playing_id == Some(t.id),
        repost_by: repost_by.unwrap_or_default().to_string(),
        playlist_id: 0,
        art_url: t.artwork(ArtSize::Small),
    }
}

fn plural_tracks(n: u32) -> String {
    let w = match (n % 10, n % 100) {
        (1, x) if x != 11 => "трек",
        (2..=4, x) if !(12..=14).contains(&x) => "трека",
        _ => "треков",
    };
    format!("{n} {w}")
}

pub fn playlist_card(p: &Playlist) -> Card {
    let art = p.artwork_url.clone().or_else(|| p.user.avatar_url.clone()).map(|u| u.replacen("-large.", "-t67x67.", 1));
    Card { id: p.id, title: p.title.clone(), subtitle: format!("{} · {}", p.user.username, plural_tracks(p.track_count)), art_url: art }
}

pub fn user_card(u: &User) -> Card {
    Card {
        id: u.id,
        title: u.username.clone(),
        subtitle: format!("{} подписчиков", u.followers_count),
        art_url: u.avatar_url.clone().map(|a| a.replacen("-large.", "-t67x67.", 1)),
    }
}

/// Строки ленты и треки, выровненные по строкам (`None` — карточка плейлиста).
pub fn feed_rows(items: &[FeedItem], likes: &LikeStore) -> (Vec<Row>, Vec<Option<Track>>) {
    let mut rows = Vec::new();
    let mut tracks = Vec::new();
    for item in items {
        match item {
            FeedItem::Track { track, reposted_by } => {
                rows.push(track_row(track, likes, reposted_by.as_ref().map(|u| u.username.as_str()), None));
                tracks.push(Some(track.clone()));
            }
            FeedItem::Playlist { playlist, reposted_by } => {
                let card = playlist_card(playlist);
                rows.push(Row {
                    id: playlist.id,
                    title: card.title,
                    artist: playlist.user.username.clone(),
                    artist_id: playlist.user.id,
                    duration: plural_tracks(playlist.track_count),
                    playable: false,
                    repost_by: reposted_by.as_ref().map(|u| u.username.clone()).unwrap_or_default(),
                    playlist_id: playlist.id,
                    art_url: card.art_url,
                    ..Row::default()
                });
                tracks.push(None);
            }
            FeedItem::Other => {}
        }
    }
    (rows, tracks)
}

/// Треки для очереди и индекс старта по индексу строки (карточки пропускаются).
pub fn queue_from_rows(tracks: &[Option<Track>], row: usize) -> (Vec<Track>, usize) {
    let start = tracks.iter().take(row).filter(|t| t.is_some()).count();
    (tracks.iter().flatten().cloned().collect(), start)
}

/// Команда загрузки трека в плеер.
pub fn load_command(t: &Track, url: String, start_ms: u64, autoplay: bool) -> Option<PlayerCommand> {
    let tr = t.select_transcoding()?;
    Some(PlayerCommand::Load {
        track_id: t.id,
        url,
        protocol: Protocol::from_api(&tr.format.protocol),
        mime: tr.format.mime_type.clone(),
        duration_ms: t.duration_ms,
        start_ms,
        autoplay,
    })
}

/// Цвет фона «Сейчас играет» по картинке обложки.
pub fn cover_color(px: &slint::SharedPixelBuffer<slint::Rgba8Pixel>) -> [u8; 3] {
    image::RgbaImage::from_raw(px.width(), px.height(), px.as_bytes().to_vec())
        .filter(|i| i.width() > 0 && i.height() > 0)
        .map(|i| crate::color::dominant_color(&i))
        .unwrap_or(crate::color::FALLBACK)
}

/// Пора догружать: до конца списка меньше ~10 строк (по 52 px).
pub fn near_end(pos: f32, max: f32) -> bool {
    max - pos < 520.0
}

/// Откладывает действие, пока поток вызовов не стихнет на `delay`.
#[derive(Clone)]
pub struct Debouncer {
    delay: Duration,
    generation: Arc<AtomicU64>,
}

impl Debouncer {
    pub fn new(delay: Duration) -> Self {
        Self { delay, generation: Arc::new(AtomicU64::new(0)) }
    }

    pub fn trigger(&self, f: impl FnOnce() + Send + 'static) {
        let gen_now = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (delay, generation) = (self.delay, self.generation.clone());
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if generation.load(Ordering::SeqCst) == gen_now {
                f();
            }
        });
    }
}

/// Оптимистичный лайк: сразу меняет состояние, при ошибке API откатывает.
/// `api(liked)` — запрос на постановку (`true`) или снятие (`false`).
pub async fn apply_like<F, Fut>(store: Arc<Mutex<LikeStore>>, id: u64, api: F) -> Result<bool, ApiError>
where
    F: FnOnce(bool) -> Fut,
    Fut: Future<Output = Result<(), ApiError>>,
{
    let liked = store.lock().unwrap().toggle(id);
    match api(liked).await {
        Ok(()) => Ok(liked),
        Err(e) => {
            store.lock().unwrap().toggle(id);
            Err(e)
        }
    }
}

/// Номер SoundCloud для интерфейса: в Slint `int` — это i32, а номера уже больше 2^31.
/// Храним младшие 32 бита; обратно — через u32, без знакового расширения.
pub fn ui_id(id: u64) -> i32 {
    id as u32 as i32
}

pub fn from_ui(id: i32) -> u64 {
    id as u32 as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::models::*;
    use crate::state::AppState;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn feed_item_to_track_item_repost_label() {
        let page: Page<FeedItem> = serde_json::from_str(&fixture("feed.json")).unwrap();
        let likes = crate::likes::LikeStore::default();
        let (rows, tracks) = feed_rows(&page.collection, &likes);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].repost_by, "");
        assert_eq!(rows[1].repost_by, "Friend");
        assert_eq!(rows[2].playlist_id, 50, "плейлист — карточка");
        assert_eq!(rows[2].title, "P1");
        assert_eq!(rows[3].repost_by, "Friend");
        assert_eq!(tracks.iter().map(|t| t.as_ref().map(|t| t.id)).collect::<Vec<_>>(), vec![Some(1), Some(2), None, None]);
    }

    #[test]
    fn queue_start_skips_playlist_rows() {
        let page: Page<FeedItem> = serde_json::from_str(&fixture("feed.json")).unwrap();
        let (_, tracks) = feed_rows(&page.collection, &crate::likes::LikeStore::default());
        let (list, start) = queue_from_rows(&tracks, 1);
        assert_eq!(list.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(start, 1);
    }

    #[test]
    fn track_row_fields() {
        let t: Track = serde_json::from_str(&fixture("track.json")).unwrap();
        let mut likes = crate::likes::LikeStore::default();
        likes.set_all([123]);
        let r = track_row(&t, &likes, None, Some(123));
        assert_eq!(r.duration, "5:02");
        assert!(r.liked && r.playable && r.playing);
        assert_eq!(r.artist_id, 7);
        assert_eq!(r.art_url.as_deref(), Some("https://i1.sndcdn.com/artworks-abc-t67x67.jpg"));
    }

    #[tokio::test(start_paused = true)]
    async fn search_debounce_300ms() {
        let calls = Arc::new(AtomicUsize::new(0));
        let last = Arc::new(std::sync::Mutex::new(String::new()));
        let d = Debouncer::new(Duration::from_millis(300));
        for q in ["d", "de", "dee", "deep"] {
            let (calls, last) = (calls.clone(), last.clone());
            d.trigger(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                *last.lock().unwrap() = q.to_string();
            });
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0, "пока печатают — не ищем");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(*last.lock().unwrap(), "deep");
    }

    #[tokio::test]
    async fn like_rollback_on_error() {
        let store = Arc::new(std::sync::Mutex::new(crate::likes::LikeStore::default()));
        let ok = apply_like(store.clone(), 5, |_liked| async { Ok(()) }).await;
        assert!(ok.is_ok());
        assert!(store.lock().unwrap().is_liked(5));
        let err = apply_like(store.clone(), 5, |liked| async move {
            assert!(!liked, "запрос на снятие лайка");
            Err(crate::api::ApiError::Network("нет сети".into()))
        })
        .await;
        assert!(err.is_err());
        assert!(store.lock().unwrap().is_liked(5), "откат: лайк остался");
    }

    #[test]
    fn restore_state_loads_paused() {
        let t: Track = serde_json::from_str(&fixture("track.json")).unwrap();
        let st = AppState { last_track_id: Some(123), last_position_ms: 61_000, ..AppState::default() };
        let cmd = load_command(&t, "https://x/s.m3u8".into(), st.last_position_ms, false).unwrap();
        match cmd {
            crate::player::PlayerCommand::Load { autoplay, start_ms, track_id, protocol, .. } => {
                assert!(!autoplay);
                assert_eq!(start_ms, 61_000);
                assert_eq!(track_id, 123);
                assert_eq!(protocol, crate::player::Protocol::Progressive);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn np_color_computed_from_cover_pixels() {
        let img = image::RgbaImage::from_pixel(30, 30, image::Rgba([40, 80, 230, 255]));
        let px = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), 30, 30);
        let [r, _, b] = cover_color(&px);
        assert!(b > 180 && r < 80);
        let empty = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(0, 0);
        assert_eq!(cover_color(&empty), crate::color::FALLBACK);
    }

    #[test]
    fn near_end_detection() {
        assert!(near_end(950.0, 1000.0));
        assert!(!near_end(100.0, 2000.0));
        assert!(near_end(0.0, 0.0), "короткий список — сразу догружаем");
    }

    #[test]
    fn ids_above_i32_survive_ui_roundtrip() {
        for id in [1u64, 2_147_483_647, 2_234_102_660, 4_294_967_294] {
            assert_eq!(from_ui(ui_id(id)), id, "{id}");
        }
    }
}
