//! Лайки: одно состояние на трек для всех экранов.

use std::collections::HashSet;

use tokio::sync::watch;

pub struct LikeStore {
    liked: HashSet<u64>,
    version: watch::Sender<u64>,
}

impl Default for LikeStore {
    fn default() -> Self {
        Self { liked: HashSet::new(), version: watch::channel(0).0 }
    }
}

impl LikeStore {
    pub fn is_liked(&self, id: u64) -> bool {
        self.liked.contains(&id)
    }

    pub fn set_all(&mut self, ids: impl IntoIterator<Item = u64>) {
        self.liked = ids.into_iter().collect();
        self.bump();
    }

    /// Оптимистичное переключение; возвращает новое состояние.
    /// При ошибке сети интерфейс вызывает `toggle` ещё раз для отката.
    pub fn toggle(&mut self, id: u64) -> bool {
        let now = if self.liked.remove(&id) {
            false
        } else {
            self.liked.insert(id);
            true
        };
        self.bump();
        now
    }

    /// Версия меняется при каждом изменении — экраны перечитывают `liked`.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.version.subscribe()
    }

    fn bump(&self) {
        self.version.send_modify(|v| *v += 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_toggle_and_version_bumps() {
        let mut s = LikeStore::default();
        let rx = s.subscribe();
        let v0 = *rx.borrow();
        s.set_all([1, 2]);
        assert!(s.is_liked(1) && !s.is_liked(3));
        assert!(s.toggle(3), "лайк поставлен");
        assert!(s.is_liked(3));
        assert!(!s.toggle(3), "лайк снят");
        assert!(!s.is_liked(3));
        assert!(*rx.borrow() >= v0 + 3, "каждое изменение увеличивает версию");
    }
}
