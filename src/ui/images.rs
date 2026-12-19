//! Загрузка обложек: не больше 6 загрузок разом, отмена ушедших из вида,
//! дисковый кэш, уменьшение до размера показа до создания картинки.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use slint::{Rgba8Pixel, SharedPixelBuffer};
use tokio::runtime::Handle;
use tokio::sync::Semaphore;

use crate::cache::DiskCache;

pub const MAX_PARALLEL: usize = 6;

/// Картинка, готовая к показу (`slint::Image` не Send — создаётся в UI-потоке).
pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;

#[derive(Clone)]
pub struct ImageLoader {
    rt: Handle,
    http: reqwest::Client,
    cache: Arc<DiskCache>,
    sem: Arc<Semaphore>,
    in_flight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

/// Отмена запроса: строка ушла из видимой зоны.
pub struct LoadHandle {
    cancelled: Arc<AtomicBool>,
}

impl LoadHandle {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

impl ImageLoader {
    pub fn new(rt: Handle, http: reqwest::Client, cache: Arc<DiskCache>) -> Self {
        Self {
            rt,
            http,
            cache,
            sem: Arc::new(Semaphore::new(MAX_PARALLEL)),
            in_flight: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Наибольшее число одновременных загрузок (для проверки ограничения).
    pub fn peak_in_flight(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }

    pub fn request(&self, url: &str, size_px: u32, on_ready: impl FnOnce(Pixels) + Send + 'static) -> LoadHandle {
        let cancelled = Arc::new(AtomicBool::new(false));
        let me = self.clone();
        let (url, flag) = (url.to_string(), cancelled.clone());
        self.rt.spawn(async move {
            let key = format!("img:{url}");
            let bytes = match me.cache.get(&key) {
                Some(b) => b,
                None => {
                    let Ok(_permit) = me.sem.acquire().await else { return };
                    if flag.load(Ordering::SeqCst) {
                        return;
                    }
                    let now = me.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    me.peak.fetch_max(now, Ordering::SeqCst);
                    let got = async { me.http.get(&url).send().await?.error_for_status()?.bytes().await }.await;
                    me.in_flight.fetch_sub(1, Ordering::SeqCst);
                    let Ok(b) = got else { return };
                    let _ = me.cache.put(&key, &b);
                    b.to_vec()
                }
            };
            if flag.load(Ordering::SeqCst) {
                return;
            }
            let decoded = tokio::task::spawn_blocking(move || decode(&bytes, size_px)).await;
            if let Ok(Some(px)) = decoded
                && !flag.load(Ordering::SeqCst)
            {
                on_ready(px);
            }
        });
        LoadHandle { cancelled }
    }
}

/// Декодирует и уменьшает до квадрата `size_px`.
pub fn decode(bytes: &[u8], size_px: u32) -> Option<Pixels> {
    let img = image::load_from_memory(bytes).ok()?;
    let small = img.resize_to_fill(size_px, size_px, image::imageops::FilterType::Triangle).to_rgba8();
    Some(SharedPixelBuffer::clone_from_slice(small.as_raw(), small.width(), small.height()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn png() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(100, 100, image::Rgba([200, 30, 40, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    async fn loader(delay_ms: u64) -> (MockServer, ImageLoader, tempfile::TempDir) {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(png()).set_delay(Duration::from_millis(delay_ms)))
            .mount(&s)
            .await;
        let d = tempfile::tempdir().unwrap();
        let cache = Arc::new(DiskCache::open(d.path().into(), 10_000_000).unwrap());
        let l = ImageLoader::new(tokio::runtime::Handle::current(), reqwest::Client::new(), cache);
        (s, l, d)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn image_loader_limits_concurrency() {
        let (s, l, _d) = loader(200).await;
        let done = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for i in 0..20 {
            let done = done.clone();
            handles.push(l.request(&format!("{}/img{i}.png", s.uri()), 40, move |buf| {
                assert_eq!((buf.width(), buf.height()), (40, 40), "уменьшено до размера показа");
                done.fetch_add(1, Ordering::SeqCst);
            }));
        }
        let t0 = std::time::Instant::now();
        while done.load(Ordering::SeqCst) < 20 && t0.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(done.load(Ordering::SeqCst), 20);
        assert!(l.peak_in_flight() <= MAX_PARALLEL, "одновременно {}", l.peak_in_flight());
        assert!(t0.elapsed() >= Duration::from_millis(600), "20 запросов по 200 мс при 6 параллельных — минимум 4 волны");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn image_loader_cancel_skips_callback() {
        let (s, l, _d) = loader(300).await;
        let called = Arc::new(AtomicUsize::new(0));
        let c = called.clone();
        let h = l.request(&format!("{}/a.png", s.uri()), 40, move |_| {
            c.fetch_add(1, Ordering::SeqCst);
        });
        h.cancel();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(called.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn image_loader_uses_disk_cache() {
        let (s, l, _d) = loader(0).await;
        let url = format!("{}/c.png", s.uri());
        for _ in 0..2 {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _h = l.request(&url, 20, move |_| {
                let _ = tx.send(());
            });
            rx.await.unwrap();
        }
        assert_eq!(s.received_requests().await.unwrap().len(), 1, "второй раз — из кэша");
    }
}
