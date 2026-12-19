//! Дисковый кэш с вытеснением давно неиспользуемого (LRU).
//!
//! Файлы `<хэш ключа>.bin`, индекс `index.json` хранит размер и счётчик
//! последнего доступа. Битый индекс восстанавливается по файлам каталога.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Лимит кэша приложения — 300 МБ.
pub const DEFAULT_LIMIT: u64 = 300 * 1024 * 1024;

#[derive(Default, Serialize, Deserialize)]
struct Index {
    clock: u64,
    entries: HashMap<String, Entry>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Entry {
    size: u64,
    used: u64,
}

pub struct DiskCache {
    dir: PathBuf,
    limit: u64,
    index: Mutex<Index>,
}

fn hash(key: &str) -> String {
    // FNV-1a 64: стабилен между версиями Rust, в отличие от DefaultHasher.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

impl DiskCache {
    pub fn open(dir: PathBuf, limit_bytes: u64) -> io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let index = std::fs::read(dir.join("index.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Index>(&b).ok())
            .unwrap_or_else(|| Self::rebuild(&dir));
        Ok(Self { dir, limit: limit_bytes, index: Mutex::new(index) })
    }

    /// Индекс по файлам каталога; порядок доступа — по времени изменения.
    fn rebuild(dir: &PathBuf) -> Index {
        let mut files: Vec<(String, u64, std::time::SystemTime)> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let id = name.strip_suffix(".bin")?.to_string();
                let meta = e.metadata().ok()?;
                Some((id, meta.len(), meta.modified().ok()?))
            })
            .collect();
        files.sort_by_key(|f| f.2);
        let mut index = Index::default();
        for (id, size, _) in files {
            index.clock += 1;
            index.entries.insert(id, Entry { size, used: index.clock });
        }
        index
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.bin"))
    }

    fn save_index(&self, index: &Index) {
        if let Ok(bytes) = serde_json::to_vec(index) {
            let tmp = self.dir.join("index.json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(tmp, self.dir.join("index.json"));
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        let id = hash(key);
        let mut index = self.index.lock().unwrap();
        index.entries.get(&id)?;
        match std::fs::read(self.path(&id)) {
            Ok(bytes) => {
                index.clock += 1;
                let clock = index.clock;
                if let Some(e) = index.entries.get_mut(&id) {
                    e.used = clock;
                }
                Some(bytes)
            }
            Err(_) => {
                index.entries.remove(&id);
                None
            }
        }
    }

    pub fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        let id = hash(key);
        let mut index = self.index.lock().unwrap();
        std::fs::write(self.path(&id), bytes)?;
        index.clock += 1;
        let used = index.clock;
        index.entries.insert(id.clone(), Entry { size: bytes.len() as u64, used });

        let mut total: u64 = index.entries.values().map(|e| e.size).sum();
        if total > self.limit {
            let mut by_age: Vec<(String, Entry)> = index.entries.iter().map(|(k, e)| (k.clone(), *e)).collect();
            by_age.sort_by_key(|(_, e)| e.used);
            for (victim, e) in by_age {
                if total <= self.limit {
                    break;
                }
                if victim == id {
                    continue;
                }
                let _ = std::fs::remove_file(self.path(&victim));
                index.entries.remove(&victim);
                total -= e.size;
            }
        }
        self.save_index(&index);
        Ok(())
    }

    pub fn get_json<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_slice(&self.get(key)?).ok()
    }

    pub fn put_json<T: Serialize>(&self, key: &str, value: &T) -> io::Result<()> {
        let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
        self.put(key, &bytes)
    }
}

impl Drop for DiskCache {
    fn drop(&mut self) {
        if let Ok(index) = self.index.lock() {
            self.save_index(&index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_get_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let c = DiskCache::open(d.path().into(), 1000).unwrap();
        assert_eq!(c.get("a"), None);
        c.put("a", b"hello").unwrap();
        assert_eq!(c.get("a").as_deref(), Some(&b"hello"[..]));
    }

    #[test]
    fn json_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let c = DiskCache::open(d.path().into(), 1000).unwrap();
        c.put_json("screen:likes", &vec![1u64, 2, 3]).unwrap();
        assert_eq!(c.get_json::<Vec<u64>>("screen:likes"), Some(vec![1, 2, 3]));
    }

    #[test]
    fn evicts_lru_over_limit() {
        let d = tempfile::tempdir().unwrap();
        let c = DiskCache::open(d.path().into(), 100).unwrap();
        c.put("1", &[0; 40]).unwrap();
        c.put("2", &[0; 40]).unwrap();
        c.put("3", &[0; 40]).unwrap();
        assert_eq!(c.get("1"), None, "первая вытеснена");
        assert!(c.get("2").is_some() && c.get("3").is_some());

        let d = tempfile::tempdir().unwrap();
        let c = DiskCache::open(d.path().into(), 100).unwrap();
        c.put("1", &[0; 40]).unwrap();
        c.put("2", &[0; 40]).unwrap();
        c.get("1"); // 1 стала свежее 2
        c.put("3", &[0; 40]).unwrap();
        assert!(c.get("1").is_some());
        assert_eq!(c.get("2"), None, "вытеснена давно не читанная");
    }

    #[test]
    fn survives_reopen() {
        let d = tempfile::tempdir().unwrap();
        {
            let c = DiskCache::open(d.path().into(), 1000).unwrap();
            c.put("k", b"v").unwrap();
        }
        let c = DiskCache::open(d.path().into(), 1000).unwrap();
        assert_eq!(c.get("k").as_deref(), Some(&b"v"[..]));
    }

    #[test]
    fn corrupt_index_is_rebuilt() {
        let d = tempfile::tempdir().unwrap();
        {
            let c = DiskCache::open(d.path().into(), 1000).unwrap();
            c.put("k", b"v").unwrap();
        }
        std::fs::write(d.path().join("index.json"), "{не json").unwrap();
        let c = DiskCache::open(d.path().into(), 1000).unwrap();
        assert_eq!(c.get("k").as_deref(), Some(&b"v"[..]), "данные находятся по файлам");
        c.put("k2", b"v2").unwrap();
    }
}
