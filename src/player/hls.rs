//! Разбор медиаплейлиста HLS (m3u8).

use url::Url;

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub url: Url,
    pub duration_ms: u64,
}

/// Сегменты медиаплейлиста с абсолютными URL.
pub fn parse_media_playlist(text: &str, base: &Url) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut pending: Option<u64> = None;
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let secs: f64 = rest.split(',').next().unwrap_or("0").trim().parse().unwrap_or(0.0);
            pending = Some((secs * 1000.0).round() as u64);
        } else if !line.is_empty() && !line.starts_with('#')
            && let (Some(duration_ms), Ok(url)) = (pending.take(), base.join(line)) {
                out.push(Segment { url, duration_ms });
            }
    }
    out
}

/// Инициализирующий сегмент (`#EXT-X-MAP:URI="..."`) для fMP4.
pub fn init_segment(text: &str, base: &Url) -> Option<Url> {
    let line = text.lines().find(|l| l.trim().starts_with("#EXT-X-MAP:"))?;
    let start = line.find("URI=\"")? + 5;
    let end = start + line[start..].find('"')?;
    base.join(&line[start..end]).ok()
}

/// Индекс сегмента, содержащего `ms`, и время его начала.
pub fn segment_for(segments: &[Segment], ms: u64) -> (usize, u64) {
    let mut start = 0;
    for (i, s) in segments.iter().enumerate() {
        if ms < start + s.duration_ms || i + 1 == segments.len() {
            return (i, start);
        }
        start += s.duration_ms;
    }
    (0, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playlist() -> String {
        std::fs::read_to_string(format!("{}/tests/fixtures/media.m3u8", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn parse_m3u8_segments() {
        let base = Url::parse("https://cf-hls-media.sndcdn.com/playlist/abc/x.m3u8").unwrap();
        let segs = parse_media_playlist(&playlist(), &base);
        assert_eq!(segs.len(), 3);
        assert_eq!(segs.iter().map(|s| s.duration_ms).collect::<Vec<_>>(), vec![10_000, 10_000, 4_500]);
        assert_eq!(segs[0].url.as_str(), "https://cf-hls-media.sndcdn.com/media/0/319999/abc.128.mp3?Policy=x");
        assert_eq!(segs[1].url.as_str(), "https://cf-hls-media.sndcdn.com/playlist/abc/seg/1.mp3");
        assert_eq!(segs[2].url.as_str(), "https://cf-hls-media.sndcdn.com/media/2.mp3");
    }

    #[test]
    fn parse_init_map() {
        let base = Url::parse("https://h.example/p/x.m3u8").unwrap();
        let text = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:5.0,\ns1.m4s\n";
        assert_eq!(init_segment(text, &base).unwrap().as_str(), "https://h.example/p/init.mp4");
        assert_eq!(init_segment(&playlist(), &base), None);
    }

    #[test]
    fn hls_seek_picks_segment() {
        let base = Url::parse("https://h.example/").unwrap();
        let segs = parse_media_playlist(&playlist(), &base);
        assert_eq!(segment_for(&segs, 0), (0, 0));
        assert_eq!(segment_for(&segs, 25_000), (2, 20_000));
        assert_eq!(segment_for(&segs, 10_000), (1, 10_000));
        assert_eq!(segment_for(&segs, 99_000), (2, 20_000), "за концом — последний сегмент");
    }
}
