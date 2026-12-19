//! Хранение токена: Диспетчер учётных данных Windows (keyring).

use std::sync::Mutex;

pub type Result<T> = std::result::Result<T, String>;

pub trait TokenStore: Send + Sync {
    fn load(&self) -> Option<String>;
    fn save(&self, token: &str) -> Result<()>;
    fn clear(&self) -> Result<()>;
}

/// Перенести токен из старого хранилища, если в новом пусто.
pub fn migrate_token(old: &dyn TokenStore, new: &dyn TokenStore) {
    if new.load().is_none()
        && let Some(t) = old.load()
        && new.save(&t).is_ok()
    {
        let _ = old.clear();
    }
}

/// Токен в Диспетчере учётных данных Windows: служба `soundrust`, пользователь `soundcloud`.
pub struct KeyringStore {
    service: String,
}

impl KeyringStore {
    pub fn new() -> Self {
        Self::with_service("soundrust")
    }

    /// Хранилище под прежним названием приложения (Volna).
    pub fn legacy() -> Self {
        Self::with_service("volna")
    }

    pub fn with_service(service: &str) -> Self {
        Self { service: service.to_string() }
    }

    fn entry(&self) -> Result<keyring::Entry> {
        keyring::Entry::new(&self.service, "soundcloud").map_err(|e| e.to_string())
    }
}

impl Default for KeyringStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TokenStore for KeyringStore {
    fn load(&self) -> Option<String> {
        self.entry().ok()?.get_password().ok().filter(|t| !t.is_empty())
    }

    fn save(&self, token: &str) -> Result<()> {
        self.entry()?.set_password(token).map_err(|e| e.to_string())
    }

    fn clear(&self) -> Result<()> {
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Хранилище в памяти — для тестов.
#[derive(Default)]
pub struct MemoryStore(Mutex<Option<String>>);

impl TokenStore for MemoryStore {
    fn load(&self) -> Option<String> {
        self.0.lock().unwrap().clone()
    }

    fn save(&self, token: &str) -> Result<()> {
        *self.0.lock().unwrap() = Some(token.to_string());
        Ok(())
    }

    fn clear(&self) -> Result<()> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_roundtrip() {
        let s = MemoryStore::default();
        assert_eq!(s.load(), None);
        s.save("2-abc").unwrap();
        assert_eq!(s.load().as_deref(), Some("2-abc"));
        s.clear().unwrap();
        assert_eq!(s.load(), None);
    }

    #[test]
    #[ignore = "пишет в Диспетчер учётных данных Windows"]
    fn keyring_store_roundtrip() {
        let s = KeyringStore::with_service("soundrust-test");
        s.save("2-test").unwrap();
        assert_eq!(s.load().as_deref(), Some("2-test"));
        s.clear().unwrap();
        assert_eq!(s.load(), None);
    }

    #[test]
    fn migrate_token_moves_once() {
        let (old, new) = (MemoryStore::default(), MemoryStore::default());
        old.save("2-old").unwrap();
        migrate_token(&old, &new);
        assert_eq!(new.load().as_deref(), Some("2-old"));
        assert_eq!(old.load(), None);
        old.save("2-stale").unwrap();
        migrate_token(&old, &new);
        assert_eq!(new.load().as_deref(), Some("2-old"), "новый токен не перезаписывается");
    }
}
