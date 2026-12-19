//! Методы внутреннего API SoundCloud.

use std::collections::HashMap;

use reqwest::Method;
use serde::Deserialize;

use super::models::*;
use super::{ApiError, Client};

const LIMIT: &str = "50";
const WAVEFORM_POINTS: usize = 120;

#[derive(Deserialize)]
struct LikeItem {
    track: Option<Track>,
}

#[derive(Deserialize)]
struct LibraryItem {
    playlist: Option<Playlist>,
}

#[derive(Deserialize)]
struct StreamUrl {
    url: String,
}

#[derive(Deserialize)]
struct Waveform {
    height: f32,
    samples: Vec<f32>,
}

impl Client {
    /// Первая страница по пути или следующая по `next_href`.
    async fn list<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        next: Option<&str>,
        query: &[(&str, &str)],
    ) -> Result<Page<T>, ApiError> {
        match next {
            Some(href) => self.page(href).await,
            None => {
                let mut q = vec![("limit", LIMIT)];
                q.extend_from_slice(query);
                self.get_json(path, &q).await
            }
        }
    }

    pub async fn me(&self) -> Result<User, ApiError> {
        let me: User = self.get_json("me", &[]).await?;
        self.remember_me_id(me.id);
        Ok(me)
    }

    async fn me_id(&self) -> Result<u64, ApiError> {
        match self.cached_me_id() {
            Some(id) => Ok(id),
            None => Ok(self.me().await?.id),
        }
    }

    pub async fn feed(&self, next: Option<&str>) -> Result<Page<FeedItem>, ApiError> {
        self.list("stream", next, &[]).await
    }

    pub async fn likes(&self, user_id: u64, next: Option<&str>) -> Result<Page<Track>, ApiError> {
        let p: Page<LikeItem> = self.list(&format!("users/{user_id}/track_likes"), next, &[]).await?;
        Ok(Page { collection: p.collection.into_iter().filter_map(|i| i.track).collect(), next_href: p.next_href })
    }

    /// Свои плейлисты и альбомы плюс лайкнутые (библиотека пользователя).
    pub async fn my_playlists(&self, next: Option<&str>) -> Result<Page<Playlist>, ApiError> {
        let p: Page<LibraryItem> = self.list("me/library/all", next, &[]).await?;
        let mut seen = std::collections::HashSet::new();
        let collection = p.collection.into_iter().filter_map(|i| i.playlist).filter(|pl| seen.insert(pl.id)).collect();
        Ok(Page { collection, next_href: p.next_href })
    }

    /// Плейлист с догруженными треками-заглушками; порядок сохраняется.
    pub async fn playlist(&self, id: u64) -> Result<Playlist, ApiError> {
        let mut p: Playlist = self.get_json(&format!("playlists/{id}"), &[]).await?;
        let stubs: Vec<u64> = p
            .tracks
            .iter()
            .filter(|&t| matches!(t, TrackOrStub::Stub { .. })).map(|t| t.id())
            .collect();
        if !stubs.is_empty() {
            let mut full: HashMap<u64, Track> = self.tracks(&stubs).await?.into_iter().map(|t| (t.id, t)).collect();
            for slot in &mut p.tracks {
                if let TrackOrStub::Stub { id } = slot
                    && let Some(t) = full.remove(id)
                {
                    *slot = TrackOrStub::Full(t);
                }
            }
        }
        Ok(p)
    }

    pub async fn tracks(&self, ids: &[u64]) -> Result<Vec<Track>, ApiError> {
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(50) {
            let joined = chunk.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
            let batch: Vec<Track> = self.get_json("tracks", &[("ids", &joined)]).await?;
            out.extend(batch);
        }
        Ok(out)
    }

    pub async fn search_tracks(&self, q: &str, next: Option<&str>) -> Result<Page<Track>, ApiError> {
        self.list("search/tracks", next, &[("q", q)]).await
    }

    pub async fn search_users(&self, q: &str, next: Option<&str>) -> Result<Page<User>, ApiError> {
        self.list("search/users", next, &[("q", q)]).await
    }

    pub async fn user(&self, id: u64) -> Result<User, ApiError> {
        self.get_json(&format!("users/{id}"), &[]).await
    }

    pub async fn user_tracks(&self, id: u64, next: Option<&str>) -> Result<Page<Track>, ApiError> {
        self.list(&format!("users/{id}/tracks"), next, &[]).await
    }

    pub async fn user_playlists(&self, id: u64, next: Option<&str>) -> Result<Page<Playlist>, ApiError> {
        self.list(&format!("users/{id}/playlists_without_albums"), next, &[]).await
    }

    pub async fn like(&self, track_id: u64) -> Result<(), ApiError> {
        let me = self.me_id().await?;
        self.send(Method::PUT, &format!("users/{me}/track_likes/{track_id}")).await
    }

    pub async fn unlike(&self, track_id: u64) -> Result<(), ApiError> {
        let me = self.me_id().await?;
        self.send(Method::DELETE, &format!("users/{me}/track_likes/{track_id}")).await
    }

    /// Новый приватный плейлист.
    pub async fn create_playlist(&self, title: &str, tracks: &[u64]) -> Result<Playlist, ApiError> {
        let body = serde_json::json!({"playlist": {"title": title, "sharing": "private", "tracks": tracks}});
        let bytes = self.send_json(Method::POST, "playlists", &body).await?;
        serde_json::from_slice(&bytes).map_err(|e| ApiError::Parse(e.to_string()))
    }

    pub async fn rename_playlist(&self, id: u64, title: &str) -> Result<(), ApiError> {
        let body = serde_json::json!({"playlist": {"title": title}});
        self.send_json(Method::PUT, &format!("playlists/{id}"), &body).await.map(|_| ())
    }

    pub async fn delete_playlist(&self, id: u64) -> Result<(), ApiError> {
        self.send(Method::DELETE, &format!("playlists/{id}")).await
    }

    /// Порядок треков плейлиста целиком (SoundCloud заменяет список).
    pub async fn set_playlist_tracks(&self, id: u64, tracks: &[u64]) -> Result<(), ApiError> {
        let body = serde_json::json!({"playlist": {"tracks": tracks}});
        self.send_json(Method::PUT, &format!("playlists/{id}"), &body).await.map(|_| ())
    }

    async fn playlist_ids(&self, id: u64) -> Result<Vec<u64>, ApiError> {
        let p: Playlist = self.get_json(&format!("playlists/{id}"), &[]).await?;
        Ok(p.tracks.iter().map(|t| t.id()).collect())
    }

    /// Добавить трек в конец; `false`, если он уже там.
    pub async fn add_to_playlist(&self, id: u64, track: u64) -> Result<bool, ApiError> {
        let mut ids = self.playlist_ids(id).await?;
        if ids.contains(&track) {
            return Ok(false);
        }
        ids.push(track);
        self.set_playlist_tracks(id, &ids).await?;
        Ok(true)
    }

    pub async fn remove_from_playlist(&self, id: u64, track: u64) -> Result<(), ApiError> {
        let mut ids = self.playlist_ids(id).await?;
        ids.retain(|t| *t != track);
        self.set_playlist_tracks(id, &ids).await
    }

    pub async fn follow(&self, user_id: u64) -> Result<(), ApiError> {
        self.send(Method::POST, &format!("me/followings/{user_id}")).await
    }

    pub async fn unfollow(&self, user_id: u64) -> Result<(), ApiError> {
        self.send(Method::DELETE, &format!("me/followings/{user_id}")).await
    }

    pub async fn is_following(&self, user_id: u64) -> Result<bool, ApiError> {
        let mut next: Option<String> = None;
        loop {
            let p: Page<u64> = match &next {
                Some(h) => self.page(h).await?,
                None => self.get_json("me/followings/ids", &[("limit", "5000")]).await?,
            };
            if p.collection.contains(&user_id) {
                return Ok(true);
            }
            match p.next_href {
                Some(h) => next = Some(h),
                None => return Ok(false),
            }
        }
    }

    /// Итоговый URL потока для выбранного транскодинга.
    pub async fn stream_url(&self, track: &Track, t: &Transcoding) -> Result<String, ApiError> {
        let auth = track.track_authorization.as_deref().unwrap_or_default();
        let q: Vec<(&str, &str)> = if auth.is_empty() { vec![] } else { vec![("track_authorization", auth)] };
        let r: StreamUrl = self.get_json(&t.url, &q).await?;
        Ok(r.url)
    }

    /// Волна трека: 120 значений 0..=1 (максимум по окну).
    pub async fn waveform(&self, url: &str) -> Result<Vec<f32>, ApiError> {
        let w: Waveform = self.http().get(url).send().await?.error_for_status()?.json().await?;
        Ok(compress_waveform(&w.samples, w.height))
    }
}

pub fn compress_waveform(samples: &[f32], height: f32) -> Vec<f32> {
    if samples.is_empty() || height <= 0.0 {
        return vec![0.0; WAVEFORM_POINTS];
    }
    (0..WAVEFORM_POINTS)
        .map(|i| {
            let a = i * samples.len() / WAVEFORM_POINTS;
            let b = ((i + 1) * samples.len() / WAVEFORM_POINTS).max(a + 1).min(samples.len());
            let m = samples[a.min(samples.len() - 1)..b].iter().cloned().fold(0.0_f32, f32::max);
            (m / height).clamp(0.0, 1.0)
        })
        .collect()
}
