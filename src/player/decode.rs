//! Декодирование потока в интерлив-сэмплы f32 (symphonia).

use std::io::Read;

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions, ReadOnlySource};
use symphonia::core::meta::MetadataOptions;

pub type Source = Box<dyn Read + Send + Sync>;

pub struct Decoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    rate: u32,
    channels: u16,
    buf: Vec<f32>,
}

impl Decoder {
    /// `mime` — тип из транскодинга (`audio/mpeg`, `audio/mp4; ...`).
    pub fn new(source: Source, mime: &str) -> Result<Self, String> {
        let mss = MediaSourceStream::new(Box::new(ReadOnlySource::new(source)), MediaSourceStreamOptions::default());
        let mut hint = Hint::new();
        if mime.starts_with("audio/mpeg") {
            hint.with_extension("mp3");
        } else if mime.starts_with("audio/mp4") {
            hint.with_extension("m4a");
        }
        let format = symphonia::default::get_probe()
            .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
            .map_err(|e| format!("формат не распознан: {e}"))?;
        let track = format.default_track(TrackType::Audio).ok_or("нет звуковой дорожки")?;
        let Some(CodecParameters::Audio(params)) = &track.codec_params else {
            return Err("нет параметров кодека".into());
        };
        let track_id = track.id;
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| format!("кодек не поддерживается: {e}"))?;
        let rate = params.sample_rate.unwrap_or(44_100);
        let channels = params.channels.as_ref().map(|c| c.count() as u16).unwrap_or(2);
        Ok(Self { format, decoder, track_id, rate, channels, buf: Vec::new() })
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Следующая порция интерлив-сэмплов; `None` — конец потока.
    pub fn next_chunk(&mut self) -> Result<Option<&[f32]>, String> {
        Ok(if self.advance()? { Some(&self.buf) } else { None })
    }

    /// Последняя декодированная порция.
    pub fn samples(&self) -> &[f32] {
        &self.buf
    }

    /// Декодирует следующую порцию в `samples()`; `false` — конец потока.
    pub fn advance(&mut self) -> Result<bool, String> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(false),
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
                Err(e) => return Err(e.to_string()),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(audio) => {
                    let spec = audio.spec();
                    self.rate = spec.rate();
                    self.channels = spec.channels().count() as u16;
                    self.buf.clear();
                    audio.copy_to_vec_interleaved(&mut self.buf);
                    return Ok(true);
                }
                // Битый кадр пропускаем, как делают обычные плееры.
                Err(SymError::DecodeError(e)) => tracing::debug!("пропущен кадр: {e}"),
                Err(e) => return Err(e.to_string()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::source::open_progressive;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test(flavor = "multi_thread")]
    async fn progressive_decodes_fixture() {
        let mp3 = std::fs::read(format!("{}/tests/fixtures/tone.mp3", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let s = MockServer::start().await;
        Mock::given(method("GET")).and(path("/tone.mp3")).respond_with(ResponseTemplate::new(200).set_body_bytes(mp3)).mount(&s).await;
        let url = url::Url::parse(&format!("{}/tone.mp3", s.uri())).unwrap();
        let stream = open_progressive(&tokio::runtime::Handle::current(), reqwest::Client::new(), url, 0);
        let (frames, rate, channels) = tokio::task::spawn_blocking(move || {
            let mut d = Decoder::new(Box::new(stream), "audio/mpeg").unwrap();
            let mut frames = 0usize;
            let ch = d.channels() as usize;
            while let Some(chunk) = d.next_chunk().unwrap() {
                frames += chunk.len() / ch;
            }
            (frames, d.sample_rate(), d.channels())
        })
        .await
        .unwrap();
        assert_eq!(rate, 44_100);
        assert_eq!(channels, 2);
        let diff = (frames as i64 - 44_100).abs();
        assert!(diff <= 2_205, "декодировано {frames} кадров, ожидалось ~44100");
    }
}
