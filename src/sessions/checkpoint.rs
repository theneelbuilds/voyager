//! Atomic checkpoints for conversation state.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

use crate::providers::Message;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    pub session_id: String,
    pub messages: Vec<Message>,
    pub created_at: u64,
}

pub struct CheckpointStore {
    dir: PathBuf,
}

impl CheckpointStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
    pub fn save(&self, cp: &Checkpoint) -> anyhow::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(format!("{}.json", cp.id));
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_vec_pretty(cp)?;
        fs::write(&tmp, &json)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }
    pub fn load(&self, id: &str) -> anyhow::Result<Checkpoint> {
        let raw = fs::read_to_string(self.dir.join(format!("{id}.json")))?;
        Ok(serde_json::from_str(&raw)?)
    }
    pub fn list(&self) -> anyhow::Result<Vec<Checkpoint>> {
        let mut out = Vec::new();
        if !self.dir.is_dir() {
            return Ok(out);
        }
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(cp) = serde_json::from_str::<Checkpoint>(&fs::read_to_string(&path)?) {
                out.push(cp);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    #[test]
    fn save_load_roundtrip() {
        let dir = TempDir::new("ckpt");
        let store = CheckpointStore::new(dir.path().to_path_buf());
        let cp = Checkpoint {
            id: "1".into(),
            session_id: "s".into(),
            messages: vec![Message::user("hi")],
            created_at: 0,
        };
        store.save(&cp).unwrap();
        let loaded = store.load("1").unwrap();
        assert_eq!(loaded, cp);
    }
    #[test]
    fn rewind_does_not_touch_filesystem() {
        let dir = TempDir::new("ckpt-fs");
        let file = dir.path().join("data.txt");
        std::fs::write(&file, "original").unwrap();
        let store = CheckpointStore::new(dir.path().join("ckpts"));
        let cp = Checkpoint {
            id: "1".into(),
            session_id: "s".into(),
            messages: vec![],
            created_at: 0,
        };
        store.save(&cp).unwrap();
        let _ = store.load("1").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
    }
}
