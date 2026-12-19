//! Вывод звука (cpal). Частоту дискретизации приводит WASAPI (AUTOCONVERTPCM).

use std::any::Any;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub rate: u32,
    pub channels: u16,
}

/// Очередь сэмплов между декодером и звуковым callback-ом.
pub struct Shared {
    queue: Mutex<VecDeque<f32>>,
    capacity: usize,
    played_frames: AtomicU64,
    generation: AtomicU64,
    volume: AtomicU32,
    paused: AtomicBool,
}

impl Shared {
    pub fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(VecDeque::with_capacity(capacity)),
            capacity,
            played_frames: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            volume: AtomicU32::new(0.8f32.to_bits()),
            paused: AtomicBool::new(false),
        })
    }

    /// Свободное место в сэмплах.
    pub fn free(&self) -> usize {
        self.capacity.saturating_sub(self.queue.lock().unwrap().len())
    }

    pub fn queued(&self) -> usize {
        self.queue.lock().unwrap().len()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Добавляет сэмплы, если очередь не очищалась после получения `generation`
    /// (иначе это остатки прошлого трека или позиции).
    pub fn push(&self, samples: &[f32], generation: u64) {
        let mut q = self.queue.lock().unwrap();
        if self.generation.load(Ordering::SeqCst) == generation {
            q.extend(samples.iter().copied());
        }
    }

    /// Заполняет буфер устройства; недостающее — тишина.
    pub fn fill(&self, out: &mut [f32], channels: u16) {
        if self.paused.load(Ordering::Relaxed) {
            out.fill(0.0);
            return;
        }
        let vol = self.volume();
        let mut taken = 0;
        if let Ok(mut q) = self.queue.try_lock() {
            let n = out.len().min(q.len());
            for (o, s) in out.iter_mut().zip(q.drain(..n)) {
                *o = s * vol;
            }
            taken = n;
        }
        out[taken..].fill(0.0);
        self.played_frames.fetch_add((taken / channels.max(1) as usize) as u64, Ordering::Relaxed);
    }

    /// Очищает очередь и возвращает новое поколение.
    pub fn clear(&self) -> u64 {
        let mut q = self.queue.lock().unwrap();
        q.clear();
        self.played_frames.store(0, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn played_frames(&self) -> u64 {
        self.played_frames.load(Ordering::Relaxed)
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub fn set_volume(&self, v: f32) {
        self.volume.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn set_paused(&self, p: bool) {
        self.paused.store(p, Ordering::Relaxed);
    }
}

/// Открывает поток устройства; возвращённое значение держит поток живым.
pub trait OutputBackend: Send {
    fn open(&mut self, format: Format, shared: Arc<Shared>, errored: Arc<AtomicBool>) -> Result<Box<dyn Any>, String>;
}

/// Устройство вывода по умолчанию через cpal.
pub struct CpalBackend;

impl OutputBackend for CpalBackend {
    fn open(&mut self, format: Format, shared: Arc<Shared>, errored: Arc<AtomicBool>) -> Result<Box<dyn Any>, String> {
        let device = cpal::default_host().default_output_device().ok_or("нет устройства вывода")?;
        let config = cpal::StreamConfig {
            channels: format.channels,
            sample_rate: format.rate,
            buffer_size: cpal::BufferSize::Default,
        };
        let channels = format.channels;
        let stream = device
            .build_output_stream::<f32, _, _>(
                config,
                move |out, _| shared.fill(out, channels),
                move |e| {
                    tracing::warn!("ошибка устройства вывода: {e}");
                    errored.store(true, Ordering::SeqCst);
                },
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Box::new(stream))
    }
}

pub struct Output {
    backend: Box<dyn OutputBackend>,
    shared: Arc<Shared>,
    errored: Arc<AtomicBool>,
    format: Option<Format>,
    stream: Option<Box<dyn Any>>,
}

/// Очередь ~0.5 с стерео 48 кГц.
const QUEUE_SAMPLES: usize = 48_000;

impl Output {
    pub fn new(backend: Box<dyn OutputBackend>) -> Self {
        Self {
            backend,
            shared: Shared::new(QUEUE_SAMPLES),
            errored: Arc::new(AtomicBool::new(false)),
            format: None,
            stream: None,
        }
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Открывает поток, если он закрыт или формат сменился.
    pub fn ensure(&mut self, format: Format) -> Result<(), String> {
        if self.format == Some(format) && self.stream.is_some() {
            return Ok(());
        }
        self.reopen(format)
    }

    fn reopen(&mut self, format: Format) -> Result<(), String> {
        self.stream = None;
        self.errored.store(false, Ordering::SeqCst);
        self.stream = Some(self.backend.open(format, self.shared.clone(), self.errored.clone())?);
        self.format = Some(format);
        Ok(())
    }

    /// После ошибки устройства (отключили наушники) открывает устройство по умолчанию заново.
    pub fn recover_if_failed(&mut self) -> bool {
        if !self.errored.load(Ordering::SeqCst) {
            return false;
        }
        let Some(format) = self.format else { return false };
        match self.reopen(format) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("не удалось переоткрыть устройство: {e}");
                self.stream = None;
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct FakeBackend {
        opens: Arc<AtomicUsize>,
        fail_first: bool,
    }

    impl OutputBackend for FakeBackend {
        fn open(&mut self, _format: Format, _shared: Arc<Shared>, errored: Arc<AtomicBool>) -> Result<Box<dyn std::any::Any>, String> {
            let n = self.opens.fetch_add(1, Ordering::SeqCst);
            if self.fail_first && n == 0 {
                errored.store(true, Ordering::SeqCst); // как будто callback ошибки сработал
            }
            Ok(Box::new(()))
        }
    }

    #[test]
    fn output_reopen_on_error() {
        let opens = Arc::new(AtomicUsize::new(0));
        let mut out = Output::new(Box::new(FakeBackend { opens: opens.clone(), fail_first: true }));
        out.ensure(Format { rate: 44_100, channels: 2 }).unwrap();
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert!(out.recover_if_failed(), "ошибка устройства → переоткрытие");
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        assert!(!out.recover_if_failed(), "повторно не переоткрывается без ошибки");
    }

    #[test]
    fn same_format_does_not_reopen() {
        let opens = Arc::new(AtomicUsize::new(0));
        let mut out = Output::new(Box::new(FakeBackend { opens: opens.clone(), fail_first: false }));
        out.ensure(Format { rate: 44_100, channels: 2 }).unwrap();
        out.ensure(Format { rate: 44_100, channels: 2 }).unwrap();
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        out.ensure(Format { rate: 48_000, channels: 2 }).unwrap();
        assert_eq!(opens.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn shared_queue_counts_played_frames() {
        let sh = Shared::new(1024);
        sh.push(&[0.5; 200], sh.generation());
        let mut out = [0.0f32; 100];
        sh.fill(&mut out, 2);
        assert_eq!(sh.played_frames(), 50);
        assert!(out.iter().all(|v| (*v - 0.5 * sh.volume()).abs() < 1e-6));
        sh.clear();
        let mut out = [1.0f32; 10];
        sh.fill(&mut out, 2);
        assert!(out.iter().all(|v| *v == 0.0), "пустая очередь → тишина");
        assert_eq!(sh.played_frames(), 0, "clear сбрасывает счётчик");
        let old = sh.generation() - 1;
        sh.push(&[0.5; 10], old);
        assert_eq!(sh.queued(), 0, "устаревшее поколение не принимается");
    }
}
