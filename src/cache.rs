//! Small per-window LRU. Fixed-size pixel surfaces make the entry limit a byte limit.
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileKey {
    pub path: PathBuf,
    pub size: u64,
    pub modified: SystemTime,
}
impl FileKey {
    pub fn read(path: &Path) -> Option<Self> {
        let m = path.metadata().ok()?;
        Some(Self {
            path: path.into(),
            size: m.len(),
            modified: m.modified().ok()?,
        })
    }
}

pub struct Cache<T, const N: usize>(VecDeque<(FileKey, T)>);
impl<T, const N: usize> Default for Cache<T, N> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}
impl<T: Clone, const N: usize> Cache<T, N> {
    pub fn get(&mut self, key: &FileKey) -> Option<T> {
        let i = self.0.iter().position(|(k, _)| k == key)?;
        let entry = self.0.remove(i)?;
        let value = entry.1.clone();
        self.0.push_front(entry);
        Some(value)
    }
    pub fn insert(&mut self, key: FileKey, value: T) {
        self.0.retain(|(k, _)| k.path != key.path);
        self.0.push_front((key, value));
        self.0.truncate(N);
    }
}

#[test]
fn recency_and_file_changes_invalidate_cached_images() {
    let mut c = Cache::<u32, 2>::default();
    let key = |p: &str| FileKey {
        path: p.into(),
        size: 1,
        modified: SystemTime::UNIX_EPOCH,
    };
    c.insert(key("a"), 1);
    c.insert(key("b"), 2);
    assert_eq!(c.get(&key("a")), Some(1));
    c.insert(key("c"), 3);
    assert_eq!(c.get(&key("b")), None);
    let mut changed = key("a");
    changed.size += 1;
    assert_eq!(c.get(&changed), None);
    changed.size -= 1;
    changed.modified += std::time::Duration::from_secs(1);
    assert_eq!(c.get(&changed), None);
    c.insert(changed, 4);
    assert_eq!(c.get(&key("a")), None);
}
