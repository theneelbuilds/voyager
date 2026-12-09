use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitContext {
    pub root: std::path::PathBuf,
}

impl GitContext {
    pub fn discover(_cwd: &Path) -> Option<Self> {
        None
    }
    pub fn summary(&self) -> String {
        String::new()
    }
}
