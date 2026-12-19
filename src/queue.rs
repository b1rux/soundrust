//! Очередь воспроизведения: весь список, с которого запущен трек.

use serde::{Deserialize, Serialize};

use crate::api::models::{Page, Track};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueSource {
    Feed,
    Likes,
    Playlist(u64),
    Search(String),
    UserTracks(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

/// «Назад» в первые 3 секунды — предыдущий трек, позже — начало текущего.
const RESTART_AFTER_MS: u64 = 3_000;
/// Подгружать следующую страницу, когда впереди меньше стольких треков.
const PREFETCH_WHEN_LEFT: usize = 5;

pub struct Queue {
    source: QueueSource,
    items: Vec<Track>,
    /// Порядок проигрывания — индексы в `items`.
    order: Vec<usize>,
    pos: usize,
    next_href: Option<String>,
    shuffle: bool,
    repeat: Repeat,
    rng: u64,
}

impl Queue {
    pub fn from_list(source: QueueSource, tracks: Vec<Track>, next_href: Option<String>, start_index: usize) -> Self {
        let n = tracks.len();
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
        let mut q = Queue {
            source,
            items: tracks,
            order: (0..n).collect(),
            pos: start_index.min(n.saturating_sub(1)),
            next_href,
            shuffle: false,
            repeat: Repeat::Off,
            rng: seed | 1,
        };
        if q.current().is_some_and(|t| !t.is_playable()) {
            q.step(1, false);
        }
        q
    }

    pub fn source(&self) -> &QueueSource {
        &self.source
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    pub fn current(&self) -> Option<&Track> {
        self.order.get(self.pos).map(|&i| &self.items[i])
    }

    /// Сдвиг на ближайший играбельный трек; `wrap` — по кругу.
    fn step(&mut self, dir: isize, wrap: bool) -> bool {
        let n = self.order.len() as isize;
        let mut p = self.pos as isize;
        for _ in 0..n {
            p += dir;
            if p < 0 || p >= n {
                if !wrap {
                    return false;
                }
                p = p.rem_euclid(n);
            }
            if self.items[self.order[p as usize]].is_playable() {
                self.pos = p as usize;
                return true;
            }
        }
        false
    }

    #[allow(clippy::should_implement_trait)] // очередь с повтором — не итератор
    pub fn next(&mut self) -> Option<&Track> {
        match self.repeat {
            Repeat::One => {}
            Repeat::All => {
                self.step(1, true);
            }
            Repeat::Off => {
                if !self.step(1, false) {
                    return None;
                }
            }
        }
        self.current()
    }

    pub fn prev(&mut self, position_ms: u64) -> Option<&Track> {
        if position_ms <= RESTART_AFTER_MS {
            self.step(-1, self.repeat == Repeat::All);
        }
        self.current()
    }

    pub fn play_next(&mut self, t: Track) {
        self.items.push(t);
        let idx = self.items.len() - 1;
        let at = (self.pos + 1).min(self.order.len());
        self.order.insert(at, idx);
    }

    fn rand(&mut self) -> u64 {
        // xorshift64: перемешиванию криптостойкость не нужна.
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    pub fn set_shuffle(&mut self, on: bool) {
        if on == self.shuffle {
            return;
        }
        self.shuffle = on;
        let cur = self.order.get(self.pos).copied();
        if on {
            let mut rest: Vec<usize> = (0..self.items.len()).filter(|i| Some(*i) != cur).collect();
            for i in (1..rest.len()).rev() {
                let j = (self.rand() % (i as u64 + 1)) as usize;
                rest.swap(i, j);
            }
            self.order = cur.into_iter().chain(rest).collect();
            self.pos = 0;
        } else {
            self.order = (0..self.items.len()).collect();
            self.pos = cur.unwrap_or(0);
        }
    }

    /// Перемешать всё, включая текущий, и начать со случайного играбельного трека.
    pub fn shuffle_all(&mut self) {
        let mut all: Vec<usize> = (0..self.items.len()).collect();
        for i in (1..all.len()).rev() {
            let j = (self.rand() % (i as u64 + 1)) as usize;
            all.swap(i, j);
        }
        self.order = all;
        self.pos = 0;
        if self.current().is_some_and(|t| !t.is_playable()) {
            self.step(1, false);
        }
    }

    #[cfg(test)]
    pub(crate) fn reseed(&mut self, seed: u64) {
        self.rng = seed | 1;
    }

    pub fn set_repeat(&mut self, mode: Repeat) {
        self.repeat = mode;
    }

    /// `next_href`, если пора догрузить следующую страницу списка.
    pub fn needs_more(&self) -> Option<&str> {
        let left = self.order.len().saturating_sub(self.pos + 1);
        let href = self.next_href.as_deref()?;
        (self.shuffle || left < PREFETCH_WHEN_LEFT).then_some(href)
    }

    pub fn append_page(&mut self, page: Page<Track>) {
        self.next_href = page.next_href;
        for t in page.collection {
            self.items.push(t);
            let idx = self.items.len() - 1;
            if self.shuffle {
                let span = (self.order.len() - self.pos) as u64;
                let at = self.pos + 1 + (self.rand() % span) as usize;
                self.order.insert(at.min(self.order.len()), idx);
            } else {
                self.order.push(idx);
            }
        }
    }

    pub fn upcoming(&self, n: usize) -> Vec<&Track> {
        self.order.iter().skip(self.pos + 1).take(n).map(|&i| &self.items[i]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::models::*;

    fn t(id: u64, playable: bool) -> Track {
        let tr = Transcoding {
            url: "u".into(),
            preset: "aac_160k".into(),
            format: Format { protocol: "hls".into(), mime_type: "audio/mp4".into() },
        };
        Track {
            id,
            title: format!("T{id}"),
            user: UserShort { id: 1, username: "a".into(), avatar_url: None, permalink_url: String::new() },
            duration_ms: 1000,
            artwork_url: None,
            waveform_url: None,
            permalink_url: String::new(),
            policy: None,
            media: Media { transcodings: if playable { vec![tr] } else { vec![] } },
            track_authorization: None,
        }
    }

    fn q(ids: &[u64], start: usize) -> Queue {
        Queue::from_list(QueueSource::Likes, ids.iter().map(|i| t(*i, true)).collect(), None, start)
    }

    fn cur(q: &Queue) -> u64 {
        q.current().unwrap().id
    }

    #[test]
    fn next_prev_basic() {
        let mut q = q(&[1, 2, 3], 0);
        assert_eq!(cur(&q), 1);
        assert_eq!(q.next().unwrap().id, 2);
        assert_eq!(q.next().unwrap().id, 3);
        assert!(q.next().is_none(), "конец без повтора");
        assert_eq!(q.prev(0).unwrap().id, 2);
    }

    #[test]
    fn prev_restarts_after_3s() {
        let mut q = q(&[1, 2], 1);
        assert_eq!(q.prev(3_500).unwrap().id, 2, "позиция > 3 с — тот же трек");
        assert_eq!(q.prev(1_000).unwrap().id, 1);
    }

    #[test]
    fn queue_skips_unplayable() {
        let tracks = vec![t(1, true), t(2, false), t(3, true)];
        let mut q = Queue::from_list(QueueSource::Feed, tracks, None, 0);
        assert_eq!(q.next().unwrap().id, 3);
        assert_eq!(q.prev(0).unwrap().id, 1);
        let q = Queue::from_list(QueueSource::Feed, vec![t(1, false), t(2, true)], None, 0);
        assert_eq!(cur(&q), 2, "старт с неиграбельного — ближайший следующий");
    }

    #[test]
    fn repeat_one_returns_same() {
        let mut q = q(&[1, 2], 0);
        q.set_repeat(Repeat::One);
        assert_eq!(q.next().unwrap().id, 1);
    }

    #[test]
    fn repeat_all_wraps() {
        let mut q = q(&[1, 2], 1);
        q.set_repeat(Repeat::All);
        assert_eq!(q.next().unwrap().id, 1);
        assert_eq!(q.prev(0).unwrap().id, 2);
    }

    #[test]
    fn shuffle_keeps_current_and_all_items() {
        let ids: Vec<u64> = (1..=50).collect();
        let mut q = q(&ids, 10);
        q.set_shuffle(true);
        assert_eq!(cur(&q), 11);
        let mut seen = vec![cur(&q)];
        while let Some(t) = q.next() {
            seen.push(t.id);
        }
        let mut sorted = seen.clone();
        sorted.sort();
        assert_eq!(sorted, ids, "каждый трек ровно один раз");
        assert_ne!(seen[..], ids[10..], "порядок перемешан");
        q.set_shuffle(false);
        assert_eq!(q.upcoming(0).len(), 0);
    }

    #[test]
    fn unshuffle_restores_order_after_current() {
        let ids: Vec<u64> = (1..=10).collect();
        let mut q = q(&ids, 0);
        q.set_shuffle(true);
        let c = cur(&q);
        q.set_shuffle(false);
        assert_eq!(cur(&q), c);
        let up: Vec<u64> = q.upcoming(3).iter().map(|t| t.id).collect();
        assert_eq!(up, ((c + 1)..=(c + 3).min(10)).collect::<Vec<_>>());
    }

    #[test]
    fn play_next_inserts_after_current() {
        let mut q = q(&[1, 2, 3], 0);
        q.play_next(t(9, true));
        assert_eq!(q.next().unwrap().id, 9);
        assert_eq!(q.next().unwrap().id, 2);
    }

    #[test]
    fn needs_more_near_end() {
        let ids: Vec<u64> = (1..=10).collect();
        let mut q = Queue::from_list(QueueSource::Likes, ids.iter().map(|i| t(*i, true)).collect(), Some("next".into()), 0);
        assert_eq!(q.needs_more(), None, "до конца далеко");
        for _ in 0..5 {
            q.next();
        }
        assert_eq!(q.needs_more(), Some("next"), "осталось меньше 5");
        q.append_page(Page { collection: vec![t(11, true)], next_href: None });
        assert_eq!(q.needs_more(), None);
        assert_eq!(q.upcoming(10).last().unwrap().id, 11);
    }

    #[test]
    fn needs_more_when_shuffle_and_incomplete() {
        let ids: Vec<u64> = (1..=30).collect();
        let mut q = Queue::from_list(QueueSource::Likes, ids.iter().map(|i| t(*i, true)).collect(), Some("n".into()), 0);
        q.set_shuffle(true);
        assert_eq!(q.needs_more(), Some("n"));
        q.append_page(Page { collection: vec![t(31, true)], next_href: None });
        let mut n = 1;
        while q.next().is_some() {
            n += 1;
        }
        assert_eq!(n, 31, "догруженное тоже попало в перемешанную очередь");
    }

    #[test]
    fn shuffle_all_starts_anywhere() {
        let ids: Vec<u64> = (1..=20).collect();
        let mut starts = std::collections::HashSet::new();
        for seed in 1..=50u64 {
            let mut q = q(&ids, 0);
            q.reseed(seed * 7919);
            q.set_shuffle(true);
            q.shuffle_all();
            starts.insert(cur(&q));
            let mut seen = vec![cur(&q)];
            while let Some(t) = q.next() {
                seen.push(t.id);
            }
            seen.sort();
            assert_eq!(seen, ids, "каждый трек ровно один раз");
        }
        assert!(starts.len() > 5, "старт не всегда с первого: {starts:?}");
    }

    #[test]
    fn shuffle_all_skips_unplayable_start() {
        let mut q = Queue::from_list(QueueSource::Feed, vec![t(1, false), t(2, false), t(3, true)], None, 0);
        for seed in 1..=20u64 {
            q.reseed(seed);
            q.set_shuffle(true);
            q.shuffle_all();
            assert_eq!(cur(&q), 3);
        }
    }
}
