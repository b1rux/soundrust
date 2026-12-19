//! Звуковой движок: отдельный поток, команды и события через каналы.
//!
//! Поток плеера принимает команды и следит за состоянием; каждый трек
//! декодируется в своём потоке, чтобы ожидание сети не задерживало паузу и перемотку.

pub mod decode;
pub mod hls;
pub mod output;
pub mod source;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use url::Url;

use decode::{Decoder, Source};
use output::{CpalBackend, Format, Output, OutputBackend, Shared};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Progressive,
    Hls,
}

impl Protocol {
    pub fn from_api(protocol: &str) -> Self {
        if protocol == "hls" { Protocol::Hls } else { Protocol::Progressive }
    }
}

#[derive(Debug, Clone)]
pub enum PlayerCommand {
    Load { track_id: u64, url: String, protocol: Protocol, mime: String, duration_ms: u64, start_ms: u64, autoplay: bool },
    Play,
    Pause,
    Seek(u64),
    SetVolume(f32),
    Preload { track_id: u64, url: String, protocol: Protocol, mime: String },
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Loading,
    Playing,
    Paused,
    Stopped,
}

#[derive(Debug, Clone)]
pub enum PlayerEvent {
    Position { track_id: u64, ms: u64 },
    State(PlaybackState),
    Ended { track_id: u64 },
    Error { track_id: u64, message: String },
    DeviceChanged,
}

/// Ручка управления плеером; поток плеера завершается, когда все ручки уничтожены.
#[derive(Clone)]
pub struct Player {
    tx: Sender<PlayerCommand>,
}

impl Player {
    pub fn spawn(rt: Handle, http: reqwest::Client) -> (Player, Receiver<PlayerEvent>) {
        Self::spawn_with(rt, http, Box::new(CpalBackend))
    }

    pub fn spawn_with(rt: Handle, http: reqwest::Client, backend: Box<dyn OutputBackend>) -> (Player, Receiver<PlayerEvent>) {
        let (tx, rx) = mpsc::channel();
        let (etx, erx) = mpsc::channel();
        std::thread::Builder::new()
            .name("soundrust-player".into())
            .spawn(move || Engine::new(rt, http, backend, etx).run(rx))
            .expect("поток плеера");
        (Player { tx }, erx)
    }

    pub fn send(&self, cmd: PlayerCommand) {
        let _ = self.tx.send(cmd);
    }
}

#[derive(Clone)]
struct Media {
    track_id: u64,
    url: String,
    protocol: Protocol,
    mime: String,
    duration_ms: u64,
}

/// Открытый источник: байты, время начала и (для progressive) длина ресурса.
struct Opened {
    source: Source,
    begin_ms: u64,
    total_len: Option<Arc<AtomicU64>>,
}

/// Поток декодирования одного трека.
struct DecodeJob {
    cancel: Arc<AtomicBool>,
    eof: Arc<AtomicBool>,
    failed: Arc<Mutex<Option<String>>>,
    format: Arc<Mutex<Option<Format>>>,
    total_len: Arc<Mutex<Option<Arc<AtomicU64>>>>,
}

impl Drop for DecodeJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

struct Session {
    media: Media,
    base_ms: u64,
    job: DecodeJob,
    playing: bool,
    announced: bool,
    failed: bool,
}

struct Preloaded {
    track_id: u64,
    slot: Arc<Mutex<Option<Opened>>>,
}

const POSITION_EVERY: Duration = Duration::from_millis(250);
/// Декодер подкладывает данные, когда в очереди есть место хотя бы на столько сэмплов.
const MIN_FREE: usize = 8_192;
const UNKNOWN_LEN: u64 = u64::MAX;

struct Engine {
    rt: Handle,
    http: reqwest::Client,
    output: Output,
    events: Sender<PlayerEvent>,
    session: Option<Session>,
    preloaded: Option<Preloaded>,
}

impl Engine {
    fn new(rt: Handle, http: reqwest::Client, backend: Box<dyn OutputBackend>, events: Sender<PlayerEvent>) -> Self {
        Self { rt, http, output: Output::new(backend), events, session: None, preloaded: None }
    }

    fn emit(&self, e: PlayerEvent) {
        let _ = self.events.send(e);
    }

    fn run(mut self, rx: Receiver<PlayerCommand>) {
        let mut last_position = Instant::now();
        loop {
            let busy = self.session.as_ref().is_some_and(|s| s.playing);
            let wait = Duration::from_millis(if busy { 20 } else { 250 });
            match rx.recv_timeout(wait) {
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.tick();
            if last_position.elapsed() >= POSITION_EVERY {
                last_position = Instant::now();
                if let Some(s) = &self.session
                    && s.playing
                {
                    self.emit(PlayerEvent::Position { track_id: s.media.track_id, ms: self.position_ms() });
                }
            }
        }
    }

    fn position_ms(&self) -> u64 {
        let Some(s) = &self.session else { return 0 };
        let rate = s.job.format.lock().unwrap().map(|f| f.rate).unwrap_or(44_100) as u64;
        s.base_ms + self.output.shared().played_frames() * 1000 / rate.max(1)
    }

    fn handle(&mut self, cmd: PlayerCommand) {
        match cmd {
            PlayerCommand::Load { track_id, url, protocol, mime, duration_ms, start_ms, autoplay } => {
                self.start(Media { track_id, url, protocol, mime, duration_ms }, start_ms, autoplay);
            }
            PlayerCommand::Play => {
                let retry = self.session.as_ref().filter(|s| s.failed).map(|s| s.media.clone());
                if let Some(media) = retry {
                    let pos = self.position_ms();
                    self.start(media, pos, true);
                } else if let Some(s) = &mut self.session {
                    s.playing = true;
                    s.announced = true;
                    self.output.shared().set_paused(false);
                    self.emit(PlayerEvent::State(PlaybackState::Playing));
                }
            }
            PlayerCommand::Pause => {
                if let Some(s) = &mut self.session {
                    s.playing = false;
                    self.output.shared().set_paused(true);
                    self.emit(PlayerEvent::State(PlaybackState::Paused));
                }
            }
            PlayerCommand::Seek(ms) => {
                if let Some(s) = &self.session {
                    let (media, playing) = (s.media.clone(), s.playing);
                    self.start(media, ms, playing);
                }
            }
            PlayerCommand::SetVolume(v) => self.output.shared().set_volume(v),
            PlayerCommand::Preload { track_id, url, protocol, mime } => {
                self.preload(Media { track_id, url, protocol, mime, duration_ms: 0 });
            }
            PlayerCommand::Stop => {
                self.session = None;
                self.output.shared().clear();
                self.emit(PlayerEvent::State(PlaybackState::Stopped));
            }
        }
    }

    fn start(&mut self, media: Media, start_ms: u64, autoplay: bool) {
        // Длина progressive-ресурса переживает перемотку внутри трека.
        let known_len = match &self.session {
            Some(s) if s.media.track_id == media.track_id => s.job.total_len.lock().unwrap().clone(),
            _ => None,
        };
        self.session = None;
        let shared = self.output.shared().clone();
        let generation = shared.clear();
        shared.set_paused(!autoplay);

        let preloaded = match self.preloaded.take() {
            Some(p) if p.track_id == media.track_id && start_ms == 0 => p.slot.lock().unwrap().take(),
            Some(p) if p.track_id == media.track_id => None,
            other => {
                self.preloaded = other;
                None
            }
        };
        let job = spawn_decode(self.rt.clone(), self.http.clone(), media.clone(), start_ms, preloaded, known_len, shared, generation);
        self.emit(PlayerEvent::State(PlaybackState::Loading));
        if !autoplay {
            self.emit(PlayerEvent::State(PlaybackState::Paused));
        }
        self.session = Some(Session { media, base_ms: start_ms, job, playing: autoplay, announced: false, failed: false });
    }

    fn preload(&mut self, media: Media) {
        let slot = Arc::new(Mutex::new(None));
        let (rt, http, slot2, id) = (self.rt.clone(), self.http.clone(), slot.clone(), media.track_id);
        std::thread::spawn(move || {
            if let Ok(opened) = open_source(&rt, &http, &media, 0, None) {
                *slot2.lock().unwrap() = Some(opened);
            }
        });
        self.preloaded = Some(Preloaded { track_id: id, slot });
    }

    fn tick(&mut self) {
        if self.output.recover_if_failed() {
            self.emit(PlayerEvent::DeviceChanged);
        }
        let Some(s) = &mut self.session else { return };
        let format = *s.job.format.lock().unwrap();
        if let Some(f) = format
            && let Err(e) = self.output.ensure(f)
        {
            s.job.failed.lock().unwrap().get_or_insert(format!("устройство вывода: {e}"));
        }
        let failure = s.job.failed.lock().unwrap().take();
        if let Some(message) = failure {
            s.failed = true;
            s.playing = false;
            let id = s.media.track_id;
            self.output.shared().set_paused(true);
            self.emit(PlayerEvent::Error { track_id: id, message });
            self.emit(PlayerEvent::State(PlaybackState::Paused));
            return;
        }
        if !s.playing || format.is_none() {
            return;
        }
        let queued = self.output.shared().queued();
        let announce = !s.announced && queued > 0;
        s.announced |= announce;
        let ended = s.job.eof.load(Ordering::SeqCst) && queued == 0;
        let id = s.media.track_id;
        if announce {
            self.emit(PlayerEvent::State(PlaybackState::Playing));
        }
        if ended {
            self.session = None;
            self.emit(PlayerEvent::Ended { track_id: id });
        }
    }
}

/// Запускает поток декодирования с позиции `start_ms`.
#[allow(clippy::too_many_arguments)]
fn spawn_decode(
    rt: Handle,
    http: reqwest::Client,
    media: Media,
    start_ms: u64,
    preloaded: Option<Opened>,
    known_len: Option<Arc<AtomicU64>>,
    shared: Arc<Shared>,
    generation: u64,
) -> DecodeJob {
    let job = DecodeJob {
        cancel: Arc::new(AtomicBool::new(false)),
        eof: Arc::new(AtomicBool::new(false)),
        failed: Arc::new(Mutex::new(None)),
        format: Arc::new(Mutex::new(None)),
        total_len: Arc::new(Mutex::new(known_len.clone())),
    };
    let (cancel, eof, failed, format, total_len) =
        (job.cancel.clone(), job.eof.clone(), job.failed.clone(), job.format.clone(), job.total_len.clone());
    std::thread::spawn(move || {
        let result = (|| -> Result<(), String> {
            let opened = match preloaded {
                Some(o) => o,
                None => open_source(&rt, &http, &media, start_ms, known_len)?,
            };
            *total_len.lock().unwrap() = opened.total_len.clone();
            let mut decoder = Decoder::new(opened.source, &media.mime)?;
            // Точная позиция: отбрасываем сэмплы от начала источника до start_ms.
            let mut skip = (start_ms.saturating_sub(opened.begin_ms) as u128 * decoder.sample_rate() as u128 / 1000) as u64
                * decoder.channels() as u64;
            loop {
                if cancel.load(Ordering::SeqCst) {
                    return Ok(());
                }
                if shared.free() < MIN_FREE {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                if !decoder.advance()? {
                    break;
                }
                let fmt = Format { rate: decoder.sample_rate(), channels: decoder.channels() };
                *format.lock().unwrap() = Some(fmt);
                let chunk = decoder.samples();
                let drop_n = (skip as usize).min(chunk.len());
                skip -= drop_n as u64;
                shared.push(&chunk[drop_n..], generation);
            }
            Ok(())
        })();
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        if let Err(e) = result {
            *failed.lock().unwrap() = Some(e);
        }
        eof.store(true, Ordering::SeqCst);
    });
    job
}

/// Открывает источник с позиции `start_ms` (для progressive — примерно, по доле длины).
fn open_source(rt: &Handle, http: &reqwest::Client, m: &Media, start_ms: u64, known_len: Option<Arc<AtomicU64>>) -> Result<Opened, String> {
    let url = Url::parse(&m.url).map_err(|e| e.to_string())?;
    match m.protocol {
        Protocol::Progressive => {
            let mut len = known_len.as_ref().map(|l| l.load(Ordering::Relaxed)).filter(|l| *l != UNKNOWN_LEN);
            if start_ms > 0 && len.is_none() {
                len = rt.block_on(probe_len(http, &url));
            }
            let byte = match len {
                Some(l) if start_ms > 0 && m.duration_ms > 0 => start_ms.min(m.duration_ms) * l / m.duration_ms,
                _ => 0,
            };
            let stream = source::open_progressive(rt, http.clone(), url, byte);
            let total_len = Some(stream.total_len_handle());
            Ok(Opened { source: Box::new(stream), begin_ms: if byte > 0 { start_ms } else { 0 }, total_len })
        }
        Protocol::Hls => {
            let text = rt.block_on(source::fetch_with_retry(http, &url, &source::RETRY_DELAYS)).map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&text);
            let segments = hls::parse_media_playlist(&text, &url);
            if segments.is_empty() {
                return Err("пустой плейлист HLS".into());
            }
            let init = hls::init_segment(&text, &url);
            let (index, begin_ms) = hls::segment_for(&segments, start_ms);
            let stream = source::open_hls(rt, http.clone(), init, segments, index, source::RETRY_DELAYS);
            Ok(Opened { source: Box::new(stream), begin_ms, total_len: None })
        }
    }
}

/// Длина progressive-ресурса запросом `Range: bytes=0-0`.
async fn probe_len(http: &reqwest::Client, url: &Url) -> Option<u64> {
    let r = http.get(url.clone()).header("Range", "bytes=0-0").send().await.ok()?;
    r.headers().get("content-range")?.to_str().ok()?.rsplit('/').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::output::{Format, OutputBackend, Shared};
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// «Устройство», которое забирает сэмплы вдвое быстрее реального времени.
    struct FastDrain;

    impl OutputBackend for FastDrain {
        fn open(&mut self, f: Format, shared: Arc<Shared>, _e: Arc<AtomicBool>) -> Result<Box<dyn std::any::Any>, String> {
            let stop = Arc::new(AtomicBool::new(false));
            let s2 = stop.clone();
            std::thread::spawn(move || {
                let mut buf = vec![0.0f32; (f.rate as usize / 1000) * 50 * f.channels as usize];
                while !s2.load(std::sync::atomic::Ordering::Relaxed) {
                    shared.fill(&mut buf, f.channels);
                    std::thread::sleep(Duration::from_millis(25));
                }
            });
            struct Guard(Arc<AtomicBool>);
            impl Drop for Guard {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            Ok(Box::new(Guard(stop)))
        }
    }

    async fn tone_server() -> (MockServer, String) {
        let mp3 = std::fs::read(format!("{}/tests/fixtures/tone.mp3", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let s = MockServer::start().await;
        Mock::given(method("GET")).and(path("/tone.mp3")).respond_with(ResponseTemplate::new(200).set_body_bytes(mp3)).mount(&s).await;
        let url = format!("{}/tone.mp3", s.uri());
        (s, url)
    }

    fn wait_for(rx: &std::sync::mpsc::Receiver<PlayerEvent>, pred: impl Fn(&PlayerEvent) -> bool) -> Vec<PlayerEvent> {
        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if let Ok(e) = rx.recv_timeout(Duration::from_millis(100)) {
                let hit = pred(&e);
                seen.push(e);
                if hit {
                    return seen;
                }
            }
        }
        panic!("событие не дождались, получено: {seen:?}");
    }

    fn load(url: &str, autoplay: bool) -> PlayerCommand {
        PlayerCommand::Load {
            track_id: 1,
            url: url.into(),
            protocol: Protocol::Progressive,
            mime: "audio/mpeg".into(),
            duration_ms: 1000,
            start_ms: 0,
            autoplay,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn player_plays_to_end() {
        let (_s, url) = tone_server().await;
        let (player, rx) = Player::spawn_with(tokio::runtime::Handle::current(), reqwest::Client::new(), Box::new(FastDrain));
        player.send(load(&url, true));
        let seen = tokio::task::spawn_blocking(move || wait_for(&rx, |e| matches!(e, PlayerEvent::Ended { track_id: 1 })))
            .await
            .unwrap();
        assert!(seen.iter().any(|e| matches!(e, PlayerEvent::State(PlaybackState::Playing))));
        assert!(seen.iter().any(|e| matches!(e, PlayerEvent::Position { track_id: 1, .. })));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn load_without_autoplay_stays_paused() {
        let (_s, url) = tone_server().await;
        let (player, rx) = Player::spawn_with(tokio::runtime::Handle::current(), reqwest::Client::new(), Box::new(FastDrain));
        player.send(load(&url, false));
        let seen = tokio::task::spawn_blocking(move || {
            let seen = wait_for(&rx, |e| matches!(e, PlayerEvent::State(PlaybackState::Paused)));
            std::thread::sleep(Duration::from_millis(500));
            (seen, rx.try_iter().collect::<Vec<_>>())
        })
        .await
        .unwrap();
        assert!(!seen.1.iter().any(|e| matches!(e, PlayerEvent::Ended { .. })), "на паузе трек не доигрывается");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn network_error_reports_and_pauses() {
        let s = MockServer::start().await;
        Mock::given(method("GET")).and(path("/bad.mp3")).respond_with(ResponseTemplate::new(404)).mount(&s).await;
        let (player, rx) = Player::spawn_with(tokio::runtime::Handle::current(), reqwest::Client::new(), Box::new(FastDrain));
        player.send(load(&format!("{}/bad.mp3", s.uri()), true));
        let seen = tokio::task::spawn_blocking(move || wait_for(&rx, |e| matches!(e, PlayerEvent::State(PlaybackState::Paused))))
            .await
            .unwrap();
        assert!(seen.iter().any(|e| matches!(e, PlayerEvent::Error { track_id: 1, .. })), "{seen:?}");
    }
}
