use std::path::PathBuf;

/// Remove a temp directory tree on drop (panic-safe cleanup).
pub struct TempRoot(pub PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
