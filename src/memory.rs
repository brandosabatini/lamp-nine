//! Long-term caller memory: the Keeper's logbook.
//!
//! One small JSON file per pseudonymous caller id. Writes are atomic
//! (temp file + rename) so a crash never corrupts a caller's history.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::sync::Mutex;

use crate::security::now_secs;

pub const MAX_FACTS: usize = 12;
pub const MAX_LOG_ENTRIES: usize = 6;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LogEntry {
    pub at: u64,
    pub summary: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CallerRecord {
    pub id: String,
    pub calls: u32,
    pub first_call: u64,
    pub last_call: u64,
    pub name: Option<String>,
    /// What the Keeper calls this caller ("the sailor with the cough").
    pub nickname: Option<String>,
    pub facts: Vec<String>,
    /// Story fragments of the Marigold mystery this caller has uncovered.
    pub fragments: Vec<u8>,
    pub logbook: Vec<LogEntry>,
    pub solved: bool,
}

impl CallerRecord {
    pub fn is_returning(&self) -> bool {
        self.calls > 0
    }

    pub fn remember_fact(&mut self, fact: &str) {
        let fact = fact.trim();
        if fact.is_empty() || self.facts.iter().any(|f| f.eq_ignore_ascii_case(fact)) {
            return;
        }
        let fact: String = fact.chars().take(160).collect();
        self.facts.push(fact);
        if self.facts.len() > MAX_FACTS {
            self.facts.remove(0);
        }
    }

    pub fn add_fragment(&mut self, id: u8) -> bool {
        if self.fragments.contains(&id) {
            return false;
        }
        self.fragments.push(id);
        self.fragments.sort_unstable();
        true
    }

    pub fn add_log(&mut self, summary: &str) {
        let summary: String = summary.trim().chars().take(300).collect();
        if summary.is_empty() {
            return;
        }
        self.logbook.push(LogEntry {
            at: now_secs(),
            summary,
        });
        if self.logbook.len() > MAX_LOG_ENTRIES {
            self.logbook.remove(0);
        }
    }

    /// Human-readable "days since last call", used to colour the greeting.
    pub fn days_since_last_call(&self) -> Option<u64> {
        (self.last_call > 0).then(|| now_secs().saturating_sub(self.last_call) / 86_400)
    }
}

pub struct MemoryStore {
    dir: PathBuf,
    write_lock: Mutex<()>,
}

impl MemoryStore {
    pub fn new(dir: impl AsRef<Path>) -> std::io::Result<Self> {
        let dir = dir.as_ref().join("callers");
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            write_lock: Mutex::new(()),
        })
    }

    fn path(&self, id: &str) -> PathBuf {
        // ids are hex, but never trust input when building paths
        let safe: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(64)
            .collect();
        self.dir.join(format!("{safe}.json"))
    }

    pub async fn load(&self, id: &str) -> CallerRecord {
        match tokio::fs::read(self.path(id)).await {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "corrupt caller record, starting fresh");
                CallerRecord {
                    id: id.to_string(),
                    ..Default::default()
                }
            }),
            Err(_) => CallerRecord {
                id: id.to_string(),
                ..Default::default()
            },
        }
    }

    pub async fn save(&self, record: &CallerRecord) -> std::io::Result<()> {
        let _guard = self.write_lock.lock().await;
        let path = self.path(&record.id);
        let tmp = path.with_extension("json.tmp");
        tokio::fs::write(&tmp, serde_json::to_vec_pretty(record)?).await?;
        tokio::fs::rename(&tmp, &path).await
    }

    /// Load, apply `f`, save. Returns the updated record.
    pub async fn update<F: FnOnce(&mut CallerRecord)>(
        &self,
        id: &str,
        f: F,
    ) -> std::io::Result<CallerRecord> {
        let mut rec = self.load(id).await;
        f(&mut rec);
        self.save(&rec).await?;
        Ok(rec)
    }

    /// Right to be forgotten.
    pub async fn forget(&self, id: &str) -> std::io::Result<()> {
        match tokio::fs::remove_file(self.path(id)).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn roundtrip_and_update() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path()).unwrap();
        let fresh = store.load("abc123").await;
        assert_eq!(fresh.calls, 0);
        assert!(!fresh.is_returning());

        let rec = store
            .update("abc123", |r| {
                r.calls += 1;
                r.name = Some("Marta".into());
                r.remember_fact("keeps bees");
                r.remember_fact("Keeps bees"); // duplicate ignored
                assert!(r.add_fragment(3));
                assert!(!r.add_fragment(3));
            })
            .await
            .unwrap();
        assert_eq!(rec.facts.len(), 1);

        let again = store.load("abc123").await;
        assert_eq!(again, rec);
        assert!(again.is_returning());

        store.forget("abc123").await.unwrap();
        assert_eq!(store.load("abc123").await.calls, 0);
    }

    #[test]
    fn bounded_lists() {
        let mut r = CallerRecord::default();
        for i in 0..30 {
            r.remember_fact(&format!("fact {i}"));
            r.add_log(&format!("call {i}"));
        }
        assert_eq!(r.facts.len(), MAX_FACTS);
        assert_eq!(r.logbook.len(), MAX_LOG_ENTRIES);
        assert_eq!(r.facts.last().unwrap(), "fact 29");
    }

    #[test]
    fn path_is_sanitized() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path()).unwrap();
        let p = store.path("../../etc/passwd");
        assert!(p.starts_with(dir.path()));
        assert!(p.ends_with("etcpasswd.json"));
    }
}
