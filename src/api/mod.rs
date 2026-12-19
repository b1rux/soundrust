//! Доступ к внутреннему API SoundCloud. Единственный модуль, знающий о SoundCloud.

pub mod client_id;
mod endpoints;
pub mod models;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use url::Url;

use models::Page;

pub const API_BASE: &str = "https://api-v2.soundcloud.com/";
pub const WEB_BASE: &str = "https://soundcloud.com/";
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("сессия истекла")]
    Unauthorized,
    #[error("не найдено")]
    NotFound,
    #[error("ошибка сети: {0}")]
    Network(String),
    #[error("ошибка разбора: {0}")]
    Parse(String),
    #[error("HTTP {0}")]
    Http(u16),
}

impl From<reqwest::Error> for ApiError {
    fn from(e: reqwest::Error) -> Self {
        match e.status() {
            Some(s) => ApiError::Http(s.as_u16()),
            None if e.is_decode() => ApiError::Parse(crate::logging::redact(&e.to_string())),
            None => ApiError::Network(crate::logging::redact(&e.to_string())),
        }
    }
}

struct Inner {
    http: reqwest::Client,
    base_api: Url,
    base_web: Url,
    token: RwLock<Option<String>>,
    client_id: tokio::sync::Mutex<Option<String>>,
    client_id_cache: Option<PathBuf>,
    me_id: std::sync::Mutex<Option<u64>>,
}

#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl Client {
    pub fn new(base_api: Url, base_web: Url, token: Option<String>) -> Self {
        Self::build(base_api, base_web, token, None)
    }

    /// Клиент для настоящего SoundCloud; client_id кэшируется в `cache_dir()\client_id`.
    pub fn production(token: Option<String>) -> Self {
        let cache = crate::paths::cache_dir();
        let _ = std::fs::create_dir_all(&cache);
        Self::build(
            Url::parse(API_BASE).unwrap(),
            Url::parse(WEB_BASE).unwrap(),
            token,
            Some(cache.join("client_id")),
        )
    }

    fn build(base_api: Url, base_web: Url, token: Option<String>, client_id_cache: Option<PathBuf>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(15))
            .build()
            .expect("HTTP-клиент");
        let cached = client_id_cache
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| s.len() == 32);
        Client {
            inner: Arc::new(Inner {
                http,
                base_api,
                base_web,
                token: RwLock::new(token),
                client_id: tokio::sync::Mutex::new(cached),
                client_id_cache,
                me_id: std::sync::Mutex::new(None),
            }),
        }
    }

    pub fn set_token(&self, token: Option<String>) {
        *self.inner.token.write().unwrap() = token;
    }

    pub fn has_token(&self) -> bool {
        self.inner.token.read().unwrap().is_some()
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.inner.http
    }

    pub(crate) fn cached_me_id(&self) -> Option<u64> {
        *self.inner.me_id.lock().unwrap()
    }

    pub(crate) fn remember_me_id(&self, id: u64) {
        *self.inner.me_id.lock().unwrap() = Some(id);
    }

    async fn client_id(&self, refresh: bool) -> Result<String, ApiError> {
        let mut guard = self.inner.client_id.lock().await;
        if let (false, Some(id)) = (refresh, guard.as_ref()) {
            return Ok(id.clone());
        }
        let id = client_id::fetch(&self.inner.http, &self.inner.base_web).await?;
        if let Some(p) = &self.inner.client_id_cache {
            let _ = std::fs::write(p, &id);
        }
        *guard = Some(id.clone());
        Ok(id)
    }

    fn resolve(&self, path_or_url: &str) -> Result<Url, ApiError> {
        if path_or_url.starts_with("http://") || path_or_url.starts_with("https://") {
            Url::parse(path_or_url).map_err(|e| ApiError::Parse(e.to_string()))
        } else {
            self.inner
                .base_api
                .join(path_or_url.trim_start_matches('/'))
                .map_err(|e| ApiError::Parse(e.to_string()))
        }
    }

    /// Запрос с client_id и токеном. При 401/403 client_id получается заново один раз.
    async fn request(
        &self,
        method: Method,
        path_or_url: &str,
        query: &[(&str, &str)],
    ) -> Result<reqwest::Response, ApiError> {
        self.request_with(method, path_or_url, query, None).await
    }

    async fn request_with(
        &self,
        method: Method,
        path_or_url: &str,
        query: &[(&str, &str)],
        body: Option<&serde_json::Value>,
    ) -> Result<reqwest::Response, ApiError> {
        let base = self.resolve(path_or_url)?;
        let mut refresh = false;
        loop {
            let cid = self.client_id(refresh).await?;
            let mut url = base.clone();
            {
                let existing: Vec<(String, String)> = url
                    .query_pairs()
                    .filter(|(k, _)| k != "client_id")
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let mut qp = url.query_pairs_mut();
                qp.clear();
                for (k, v) in &existing {
                    qp.append_pair(k, v);
                }
                for (k, v) in query {
                    qp.append_pair(k, v);
                }
                qp.append_pair("client_id", &cid);
            }
            let path = url.path().to_string();
            let mut req = self.inner.http.request(method.clone(), url);
            if let Some(b) = body {
                req = req.json(b);
            }
            let token = self.inner.token.read().unwrap().clone();
            if let Some(t) = &token {
                req = req.header("Authorization", format!("OAuth {t}"));
            }
            let resp = req.send().await?;
            match resp.status() {
                s if s.is_success() => return Ok(resp),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN if !refresh => {
                    tracing::info!("доступ отклонён ({}), обновляю client_id", resp.status());
                    refresh = true;
                }
                StatusCode::UNAUTHORIZED if token.is_some() => return Err(ApiError::Unauthorized),
                StatusCode::NOT_FOUND => return Err(ApiError::NotFound),
                s => {
                    tracing::warn!("{method} {path}: HTTP {}", s.as_u16());
                    return Err(ApiError::Http(s.as_u16()));
                }
            }
        }
    }

    pub async fn get_json<T: DeserializeOwned>(&self, path_or_url: &str, query: &[(&str, &str)]) -> Result<T, ApiError> {
        let resp = self.request(Method::GET, path_or_url, query).await?;
        let bytes = resp.bytes().await?;
        serde_json::from_slice(&bytes).map_err(|e| ApiError::Parse(e.to_string()))
    }

    pub async fn send(&self, method: Method, path: &str) -> Result<(), ApiError> {
        self.request(method, path, &[]).await.map(|_| ())
    }

    /// Запрос с JSON-телом; ответ разбирается, если тип не `()`.
    pub async fn send_json(&self, method: Method, path: &str, body: &serde_json::Value) -> Result<bytes::Bytes, ApiError> {
        Ok(self.request_with(method, path, &[], Some(body)).await?.bytes().await?)
    }

    /// Следующая страница по `next_href` (абсолютный URL без client_id).
    pub async fn page<T: DeserializeOwned>(&self, href: &str) -> Result<Page<T>, ApiError> {
        self.get_json(href, &[]).await
    }
}
