//! Local reserve copies of imported originals.
//!
//! Telegram remains the PRIMARY delivery mechanism (the catalog serves
//! bot-scoped `file_id` references re-uploaded to the storage chat). This
//! module additionally persists the ORIGINAL bytes of every accepted
//! imported attachment under `DATA_DIR/importer/files`, content-addressed by
//! SHA-256, so the instance keeps an independent reserve copy on the server
//! (requirement: local backup of imported files). Delivery architecture is
//! unchanged: nothing is ever served from disk.
//!
//! Guarantees:
//! - content-addressed names (`<sha256>__<sanitized original name>`), so
//!   re-imports and retries overwrite the same path idempotently and
//!   identical files imported twice share one copy;
//! - atomic writes (unique tmp name + rename), like the session store;
//! - only ACCEPTED attachments are backed up — rejected files (ZIP attacks,
//!   oversize, ...) never reach the disk;
//! - the original file name is sanitized (no path separators, bounded
//!   length) so a hostile source cannot escape the backup directory.

use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};

/// Directory name of the reserve store inside `DATA_DIR/importer`.
pub const BACKUP_DIR_NAME: &str = "files";

/// The local reserve store of imported originals.
#[derive(Debug, Clone)]
pub struct LocalBackup {
    dir: PathBuf,
}

impl LocalBackup {
    /// Store rooted at `data_dir/importer/files`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("importer").join(BACKUP_DIR_NAME),
        }
    }

    /// Test hook: an explicit directory.
    pub fn with_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The reserve path of one file (also used for existence checks on the
    /// upload-reuse path).
    pub fn path_for(&self, sha256: &str, file_name: Option<&str>) -> PathBuf {
        self.dir.join(file_name_for(sha256, file_name))
    }

    /// Whether a reserve copy of this content already exists on disk.
    pub async fn exists(&self, sha256: &str, file_name: Option<&str>) -> bool {
        tokio::fs::metadata(self.path_for(sha256, file_name))
            .await
            .is_ok()
    }

    /// Write one original's bytes to the reserve store (atomic, idempotent).
    pub async fn store(
        &self,
        sha256: &str,
        file_name: Option<&str>,
        bytes: &[u8],
    ) -> Result<PathBuf> {
        tokio::fs::create_dir_all(&self.dir).await.map_err(|err| {
            AppError::Internal(format!("local backup dir creation failed: {err}"))
        })?;
        let path = self.path_for(sha256, file_name);
        // Unique tmp name per write so concurrent groups never collide.
        let tmp = path.with_extension(format!(
            "tmp.{}.{}",
            std::process::id(),
            crate::domain::now_unix()
        ));
        tokio::fs::write(&tmp, bytes)
            .await
            .map_err(|err| AppError::Internal(format!("local backup write failed: {err}")))?;
        tokio::fs::rename(&tmp, &path)
            .await
            .map_err(|err| AppError::Internal(format!("local backup rename failed: {err}")))?;
        Ok(path)
    }
}

/// `<sha256>__<sanitized name>`; the hash guarantees uniqueness, the name
/// keeps the store browsable for a human. Sanitization strips anything that
/// could escape the directory or break filesystems.
fn file_name_for(sha256: &str, file_name: Option<&str>) -> String {
    let sanitized = file_name
        .map(sanitize_file_name)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "file".to_string());
    format!("{sha256}__{sanitized}")
}

/// Keep at most 120 chars of a plain file name: no separators, no drive or
/// control characters, no leading dots/underscores (hidden files, ".", "..",
/// or escape artifacts like ".._.._").
pub(crate) fn sanitize_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned
        .trim()
        .trim_start_matches(|c: char| c == '.' || c == '_' || c.is_whitespace());
    let capped: String = trimmed.chars().take(120).collect();
    capped.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_path_escape_and_caps_length() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "etc_passwd");
        assert_eq!(
            sanitize_file_name("a/b\\c:d*e?f\"g<h>i|j"),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(sanitize_file_name("...hidden"), "hidden");
        assert_eq!(sanitize_file_name("   "), "");
        let long = "x".repeat(500);
        assert_eq!(sanitize_file_name(&long).chars().count(), 120);
        // Cyrillic and spaces are preserved.
        assert_eq!(
            sanitize_file_name("промпт для Gemini 4.txt"),
            "промпт для Gemini 4.txt"
        );
    }

    #[test]
    fn path_is_content_addressed() {
        let backup = LocalBackup::with_dir(PathBuf::from("/tmp/rb-test"));
        let a = backup.path_for("abc123", Some("prompt.txt"));
        let b = backup.path_for("abc123", Some("prompt.txt"));
        assert_eq!(a, b, "same content+name maps to the same path");
        assert!(a.ends_with("abc123__prompt.txt"));
        let c = backup.path_for("abc123", None);
        assert!(c.ends_with("abc123__file"));
        let d = backup.path_for("zzz", Some("prompt.txt"));
        assert_ne!(a, d, "different content maps to a different path");
    }
}
