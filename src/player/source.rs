//! Источники байтов для декодера: progressive (HTTP с Range) и HLS (сегменты).
//! Загрузка идёт в фоне в ограниченный канал — память не растёт с длиной трека.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use url::Url;

pub use super::hls::Segment;

/// Паузы между повторами загрузки сегмента: 0.5, 1, 2 с.
pub const RETRY_DELAYS: [Duration; 3] = [Duration::from_millis(500), Duration::from_secs(1), Duration::from_secs(2)];
/// Сколько кусков progressive держать впереди (~1 МБ).
const PROGRESSIVE_AHEAD: usize = 64;
/// Сколько сегментов HLS держать впереди (~20–30 с).
const HLS_AHEAD: usize = 2;
const UNKNOWN: u64 = u64::MAX;

/// Поток байтов из фоновой загрузки. Чтение блокирует, пока данных нет.
pub struct ByteStream {
    rx: mpsc::Receiver<io::Result<Bytes>>,
    current: Bytes,
    total_len: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl ByteStream {
    /// Полная длина ресурса (только progressive, после первого ответа).
    pub fn total_len_handle(&self) -> Arc<AtomicU64> {
        self.total_len.clone()
    }

    pub fn total_len(&self) -> Option<u64> {
        match self.total_len.load(Ordering::Relaxed) {
            UNKNOWN => None,
            n => Some(n),
        }
    }
}

impl Drop for ByteStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl io::Read for ByteStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.current.is_empty() {
            match self.rx.blocking_recv() {
                Some(Ok(b)) => self.current = b,
                Some(Err(e)) => return Err(e),
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.current.len());
        buf[..n].copy_from_slice(&self.current[..n]);
        self.current = self.current.slice(n..);
        Ok(n)
    }
}

fn http_err(e: reqwest::Error) -> io::Error {
    io::Error::other(crate::logging::redact(&e.to_string()))
}

/// Progressive: один запрос с `Range: bytes=<start>-`, тело читается потоком.
pub fn open_progressive(rt: &Handle, http: reqwest::Client, url: Url, start_byte: u64) -> ByteStream {
    let (tx, rx) = mpsc::channel(PROGRESSIVE_AHEAD);
    let total_len = Arc::new(AtomicU64::new(UNKNOWN));
    let total = total_len.clone();
    let task = rt.spawn(async move {
        let mut req = http.get(url);
        if start_byte > 0 {
            req = req.header("Range", format!("bytes={start_byte}-"));
        }
        let resp = match req.send().await.and_then(|r| r.error_for_status()) {
            Ok(r) => r,
            Err(e) => {
                let _ = tx.send(Err(http_err(e))).await;
                return;
            }
        };
        let full = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit('/').next())
            .and_then(|v| v.parse::<u64>().ok())
            .or_else(|| resp.content_length().map(|l| l + start_byte));
        if let Some(n) = full {
            total.store(n, Ordering::Relaxed);
        }
        let mut body = resp.bytes_stream();
        while let Some(chunk) = body.next().await {
            let item = chunk.map_err(http_err);
            let stop = item.is_err();
            if tx.send(item).await.is_err() || stop {
                return;
            }
        }
    });
    ByteStream { rx, current: Bytes::new(), total_len, task }
}

/// Загрузка с повторами: попытка + `delays.len()` повторов.
pub async fn fetch_with_retry(http: &reqwest::Client, url: &Url, delays: &[Duration]) -> io::Result<Bytes> {
    let mut attempt = 0;
    loop {
        let result = async { http.get(url.clone()).send().await?.error_for_status()?.bytes().await }.await;
        match result {
            Ok(b) => return Ok(b),
            Err(e) if attempt < delays.len() => {
                tracing::warn!("сегмент не загрузился ({}), повтор {}", crate::logging::redact(&e.to_string()), attempt + 1);
                tokio::time::sleep(delays[attempt]).await;
                attempt += 1;
            }
            Err(e) => return Err(http_err(e)),
        }
    }
}

/// HLS: init-сегмент (если есть) и сегменты начиная с `start_index`.
pub fn open_hls(
    rt: &Handle,
    http: reqwest::Client,
    init: Option<Url>,
    segments: Vec<Segment>,
    start_index: usize,
    delays: [Duration; 3],
) -> ByteStream {
    let (tx, rx) = mpsc::channel(HLS_AHEAD);
    let task = rt.spawn(async move {
        let urls = init.into_iter().chain(segments.into_iter().skip(start_index).map(|s| s.url));
        for url in urls {
            let item = fetch_with_retry(&http, &url, &delays).await;
            let stop = item.is_err();
            if tx.send(item).await.is_err() || stop {
                return;
            }
        }
    });
    ByteStream { rx, current: Bytes::new(), total_len: Arc::new(AtomicU64::new(UNKNOWN)), task }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test(flavor = "multi_thread")]
    async fn hls_source_retries_then_errors() {
        let s = MockServer::start().await;
        Mock::given(method("GET")).and(path("/seg0.mp3")).respond_with(ResponseTemplate::new(500)).mount(&s).await;
        let segs = vec![Segment { url: Url::parse(&format!("{}/seg0.mp3", s.uri())).unwrap(), duration_ms: 10_000 }];
        let delays = [Duration::from_millis(1); 3];
        let mut stream = open_hls(&tokio::runtime::Handle::current(), reqwest::Client::new(), None, segs, 0, delays);
        let err = tokio::task::spawn_blocking(move || {
            let mut buf = Vec::new();
            stream.read_to_end(&mut buf).unwrap_err()
        })
        .await
        .unwrap();
        assert!(err.to_string().contains("500"), "{err}");
        assert_eq!(s.received_requests().await.unwrap().len(), 4, "1 попытка + 3 повтора");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn hls_source_concatenates_init_and_segments() {
        let s = MockServer::start().await;
        for (p, body) in [("/init.mp4", "I"), ("/a", "A"), ("/b", "B")] {
            Mock::given(method("GET")).and(path(p)).respond_with(ResponseTemplate::new(200).set_body_string(body)).mount(&s).await;
        }
        let u = |p: &str| Url::parse(&format!("{}{p}", s.uri())).unwrap();
        let segs = vec![Segment { url: u("/a"), duration_ms: 1 }, Segment { url: u("/b"), duration_ms: 1 }];
        let mut stream = open_hls(&tokio::runtime::Handle::current(), reqwest::Client::new(), Some(u("/init.mp4")), segs, 1, RETRY_DELAYS);
        let out = tokio::task::spawn_blocking(move || {
            let mut buf = String::new();
            stream.read_to_string(&mut buf).unwrap();
            buf
        })
        .await
        .unwrap();
        assert_eq!(out, "IB", "init + сегменты начиная с индекса 1");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn progressive_reports_length_and_streams() {
        let s = MockServer::start().await;
        Mock::given(method("GET")).and(path("/t.mp3")).respond_with(ResponseTemplate::new(200).set_body_bytes(vec![7u8; 1000])).mount(&s).await;
        let url = Url::parse(&format!("{}/t.mp3", s.uri())).unwrap();
        let mut stream = open_progressive(&tokio::runtime::Handle::current(), reqwest::Client::new(), url, 0);
        let (n, len) = tokio::task::spawn_blocking(move || {
            let mut buf = Vec::new();
            stream.read_to_end(&mut buf).unwrap();
            (buf.len(), stream.total_len())
        })
        .await
        .unwrap();
        assert_eq!(n, 1000);
        assert_eq!(len, Some(1000));
    }
}
