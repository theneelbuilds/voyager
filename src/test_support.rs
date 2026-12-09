//! Test support utilities.

use std::fs;
use std::path::PathBuf;

/// A temporary directory that cleans up on drop.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Create a new temporary directory with the given prefix.
    pub fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("voyager_test_{}_{}", prefix, uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    /// Get the directory path.
    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    /// Write a file in the temporary directory.
    pub fn write(&self, relative_path: &str, content: &str) {
        let full_path = self.path.join(relative_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full_path, content).expect("write file");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// Simple UUID generation for test directories
mod uuid {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    pub fn new_v4() -> String {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        format!("{:x}{:x}", timestamp, counter)
    }
}
