//! Attachment processing: SHA-256 hashing, bounded TXT/MD text extraction
//! and safe ZIP inspection, plus the uploader bridge that turns source
//! bytes into bot-scoped `file_id` references for the catalog.
//!
//! Safety model (AGENTS.md §7 extended for the importer):
//! - original documents are never modified; content is processed in memory
//!   with hard caps, so no temporary files are ever created (nothing to
//!   clean up, nothing left on disk);
//! - attachment content is NEVER executed and never sent to AI providers;
//! - TXT/MD text may feed the deterministic template parser only;
//! - ZIPs are inspected without extraction: Zip Slip paths, symlinks,
//!   encrypted entries, nested archives, entry-count/size/ratio bombs are
//!   rejected with a machine-readable reason;
//! - every processed file is hashed (SHA-256) and the verdict is persisted.

use std::future::Future;
use std::io::Cursor;
use std::pin::Pin;

use sha2::Digest;
use tokio_util::sync::CancellationToken;

use crate::error::Result;
use crate::modules::importer::sources::SourceAttachment;

/// Default processing limits (overridable per instance via settings).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// Attachment cap per imported group (one group = one catalog material,
/// which allows at most 10 files).
pub const MAX_ATTACHMENTS_PER_GROUP: usize = 10;
pub const MAX_TEXT_EXTRACT_BYTES: usize = 64 * 1024;
pub const MAX_TOTAL_TEXT_BYTES: usize = 256 * 1024;

// ZIP inspection bounds.
pub const ZIP_MAX_ENTRIES: usize = 500;
pub const ZIP_MAX_TOTAL_UNCOMPRESSED: u64 = 100 * 1024 * 1024;
pub const ZIP_MAX_ENTRY_UNCOMPRESSED: u64 = 50 * 1024 * 1024;
pub const ZIP_MAX_COMPRESSION_RATIO: u64 = 100;
pub const ZIP_MAX_NESTED: usize = 0; // nested archives are rejected outright

/// Processing limits for one instance.
#[derive(Debug, Clone, Copy)]
pub struct AttachmentLimits {
    pub max_file_bytes: u64,
    pub max_attachments: usize,
    pub max_text_extract_bytes: usize,
    pub max_total_text_bytes: usize,
}

impl Default for AttachmentLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_attachments: MAX_ATTACHMENTS_PER_GROUP,
            max_text_extract_bytes: MAX_TEXT_EXTRACT_BYTES,
            max_total_text_bytes: MAX_TOTAL_TEXT_BYTES,
        }
    }
}

/// SHA-256 of bytes, lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = sha2::Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// What the inspector decided about one attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentVerdict {
    /// TXT/MD: text extracted for the template parser (never for AI).
    AcceptText(String),
    /// Any other allowed type: attach as a file, content not inspected.
    AcceptBinary,
    /// ZIP passed the safety inspection; attach as a file.
    AcceptZip,
    /// Rejected with a machine-readable reason key.
    Reject(&'static str),
}

/// The inspection result persisted per item file.
#[derive(Debug, Clone)]
pub struct ProcessedAttachment {
    pub sha256: String,
    pub size_bytes: u64,
    pub verdict: AttachmentVerdict,
}

impl ProcessedAttachment {
    /// The `import_item_files.safety` value (`ok` or `rejected:<reason>`).
    pub fn safety_str(&self) -> String {
        match &self.verdict {
            AttachmentVerdict::Reject(reason) => format!("rejected:{reason}"),
            _ => "ok".to_string(),
        }
    }

    pub fn is_rejected(&self) -> bool {
        matches!(self.verdict, AttachmentVerdict::Reject(_))
    }

    /// Text extracted for the template parser, when this is a TXT/MD file.
    pub fn extracted_text(&self) -> Option<&str> {
        match &self.verdict {
            AttachmentVerdict::AcceptText(text) => Some(text),
            _ => None,
        }
    }
}

/// Detect the processing category of an attachment from mime + file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentClass {
    Text,
    Zip,
    Binary,
}

pub fn classify(meta: &SourceAttachment) -> AttachmentClass {
    let mime = meta.mime_type.as_deref().unwrap_or("").to_ascii_lowercase();
    let name = meta.file_name.as_deref().unwrap_or("").to_ascii_lowercase();
    if mime == "application/zip" || mime == "application/x-zip-compressed" || name.ends_with(".zip")
    {
        return AttachmentClass::Zip;
    }
    if matches!(
        mime.as_str(),
        "text/plain" | "text/markdown" | "text/x-markdown" | "text/md"
    ) || name.ends_with(".txt")
        || name.ends_with(".md")
        || name.ends_with(".markdown")
    {
        return AttachmentClass::Text;
    }
    AttachmentClass::Binary
}

/// Inspect one downloaded attachment. `bytes` must already be bounded by
/// the downloader; the size is re-checked here as defense in depth.
pub fn inspect_attachment(
    meta: &SourceAttachment,
    bytes: &[u8],
    limits: &AttachmentLimits,
) -> ProcessedAttachment {
    let sha256 = sha256_hex(bytes);
    let size_bytes = bytes.len() as u64;
    if size_bytes > limits.max_file_bytes {
        return ProcessedAttachment {
            sha256,
            size_bytes,
            verdict: AttachmentVerdict::Reject("too_large"),
        };
    }
    let verdict = match classify(meta) {
        AttachmentClass::Text => extract_text(bytes, limits),
        AttachmentClass::Zip => match inspect_zip(bytes) {
            Ok(()) => AttachmentVerdict::AcceptZip,
            Err(reason) => AttachmentVerdict::Reject(reason),
        },
        AttachmentClass::Binary => AttachmentVerdict::AcceptBinary,
    };
    ProcessedAttachment {
        sha256,
        size_bytes,
        verdict,
    }
}

/// Extract UTF-8 text from a TXT/MD attachment, capped at
/// `max_text_extract_bytes`. Invalid UTF-8 inside the extracted window is
/// rejected (no lossy guessing, no silent truncation of corrupt content);
/// the only accepted truncation is a multi-byte char split by the cap itself.
fn extract_text(bytes: &[u8], limits: &AttachmentLimits) -> AttachmentVerdict {
    let cap = limits.max_text_extract_bytes.min(bytes.len());
    let capped = &bytes[..cap];
    match std::str::from_utf8(capped) {
        Ok(text) => accept_text(text),
        Err(err) => {
            let valid_up_to = err.valid_up_to();
            // An invalid sequence starting well before the cap end means the
            // content itself is corrupt: reject rather than truncate silently.
            if valid_up_to + 3 < capped.len() {
                return AttachmentVerdict::Reject("invalid_text_encoding");
            }
            // Only a multi-byte char split by the cap itself may be truncated.
            if bytes.len() > cap
                && let Some(width) = utf8_char_width(bytes[valid_up_to])
            {
                let end = valid_up_to + width;
                if width > 1
                    && end > cap
                    && end <= bytes.len()
                    && std::str::from_utf8(&bytes[valid_up_to..end]).is_ok()
                {
                    let text = std::str::from_utf8(&bytes[..valid_up_to]).unwrap_or("");
                    return accept_text(text);
                }
            }
            AttachmentVerdict::Reject("invalid_text_encoding")
        }
    }
}

/// UTF-8 char width from its lead byte (`None` for invalid lead bytes).
fn utf8_char_width(lead: u8) -> Option<usize> {
    match lead {
        0x00..=0x7F => Some(1),
        0xC2..=0xDF => Some(2),
        0xE0..=0xEF => Some(3),
        0xF0..=0xF4 => Some(4),
        _ => None,
    }
}

fn accept_text(text: &str) -> AttachmentVerdict {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        AttachmentVerdict::AcceptText(String::new())
    } else {
        AttachmentVerdict::AcceptText(trimmed.to_string())
    }
}

/// Inspect a ZIP archive in memory without extracting anything.
/// Returns Err(reason_key) when the archive violates a safety bound.
pub fn inspect_zip(bytes: &[u8]) -> std::result::Result<(), &'static str> {
    let cursor = Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|_| "invalid_zip")?;
    let entry_count = archive.len();
    if entry_count > ZIP_MAX_ENTRIES {
        return Err("too_many_entries");
    }
    let mut total_uncompressed: u64 = 0;
    let mut nested = 0usize;
    for index in 0..entry_count {
        let entry = archive.by_index(index).map_err(|_| "invalid_zip")?;
        let name_raw = entry.name().map_err(|_| "invalid_zip")?;
        let name = name_raw.as_ref();
        // Zip Slip: absolute paths, drive letters, parent traversal and
        // backslash paths (dangerous on Windows extractors) are rejected.
        if name.is_empty()
            || name.starts_with('/')
            || name.starts_with('\\')
            || name.contains('\\')
            || name.as_bytes().get(1) == Some(&b':')
            || name.split('/').any(|component| component == "..")
        {
            return Err("unsafe_path");
        }
        // Symlinks (and other non-regular files) are rejected.
        if let Some(mode) = entry.unix_mode() {
            let file_type = mode & 0o170000;
            if file_type == 0o120000 {
                return Err("symlink_entry");
            }
            if file_type != 0 && file_type != 0o100000 && file_type != 0o040000 {
                return Err("special_entry");
            }
        }
        if entry.is_dir() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".zip") {
            nested += 1;
            if nested > ZIP_MAX_NESTED {
                return Err("nested_zip");
            }
        }
        let uncompressed = entry.size();
        let compressed = entry.compressed_size();
        total_uncompressed = total_uncompressed.saturating_add(uncompressed);
        if total_uncompressed > ZIP_MAX_TOTAL_UNCOMPRESSED {
            return Err("zip_bomb_total");
        }
        if uncompressed > ZIP_MAX_ENTRY_UNCOMPRESSED {
            return Err("entry_too_large");
        }
        if compressed > 0 && uncompressed / compressed > ZIP_MAX_COMPRESSION_RATIO {
            return Err("zip_bomb_ratio");
        }
    }
    Ok(())
}

/// The result of re-uploading one attachment through the bot to obtain
/// bot-scoped file references for the catalog.
#[derive(Debug, Clone)]
pub struct UploadedFile {
    pub file_id: String,
    pub file_unique_id: String,
}

pub type UploadFuture<'a> = Pin<Box<dyn Future<Output = Result<UploadedFile>> + Send + 'a>>;

/// Bridge from source bytes to bot-scoped `file_id` values.
///
/// Telegram binds `file_id` to the bot that received the file, so files
/// fetched through the MTProto user client must be re-uploaded via the Bot
/// API (to the configured storage chat) before the catalog can send them.
/// Implementations must honor `cancel` and never log file contents.
pub trait AttachmentUploader: Send + Sync {
    fn upload<'a>(
        &'a self,
        chat_id: i64,
        meta: &'a SourceAttachment,
        bytes: &'a [u8],
        cancel: &'a CancellationToken,
    ) -> UploadFuture<'a>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn meta(name: &str, mime: &str) -> SourceAttachment {
        SourceAttachment {
            file_name: Some(name.to_string()),
            mime_type: Some(mime.to_string()),
            size_bytes: None,
            kind: "document".to_string(),
        }
    }

    fn limits() -> AttachmentLimits {
        AttachmentLimits::default()
    }

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, content) in entries {
            writer.start_file(name, options).expect("start file");
            writer.write_all(content).expect("write");
        }
        writer.finish().expect("finish").into_inner()
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn classify_by_mime_and_extension() {
        assert_eq!(
            classify(&meta("a.txt", "text/plain")),
            AttachmentClass::Text
        );
        assert_eq!(classify(&meta("a.md", "")), AttachmentClass::Text);
        assert_eq!(
            classify(&meta("a.markdown", "text/markdown")),
            AttachmentClass::Text
        );
        assert_eq!(
            classify(&meta("a.zip", "application/zip")),
            AttachmentClass::Zip
        );
        assert_eq!(classify(&meta("a.ZIP", "")), AttachmentClass::Zip);
        assert_eq!(
            classify(&meta("a.pdf", "application/pdf")),
            AttachmentClass::Binary
        );
        assert_eq!(
            classify(&meta("photo.jpg", "image/jpeg")),
            AttachmentClass::Binary
        );
    }

    #[test]
    fn text_extraction_happy_path() {
        let processed = inspect_attachment(
            &meta("notes.txt", "text/plain"),
            "Название: Тест\nОписание: Текст".as_bytes(),
            &limits(),
        );
        assert_eq!(
            processed.extracted_text(),
            Some("Название: Тест\nОписание: Текст")
        );
        assert!(!processed.is_rejected());
        assert_eq!(processed.safety_str(), "ok");
        assert_eq!(processed.sha256.len(), 64);
    }

    #[test]
    fn text_extraction_rejects_invalid_utf8() {
        let processed = inspect_attachment(
            &meta("bad.txt", "text/plain"),
            &[0xff, 0xfe, 0x00],
            &limits(),
        );
        assert!(processed.is_rejected());
        assert_eq!(processed.safety_str(), "rejected:invalid_text_encoding");
    }

    #[test]
    fn text_extraction_rejects_corrupt_content_instead_of_truncating() {
        // Invalid byte in the MIDDLE of the content must not silently
        // truncate the text to the valid prefix.
        let mut bytes = b"Nazvanie: Test".to_vec();
        bytes.push(0xff);
        bytes.extend_from_slice(b"\nOpisanie: Text");
        let processed = inspect_attachment(&meta("bad.txt", "text/plain"), &bytes, &limits());
        assert!(processed.is_rejected());
        assert_eq!(processed.safety_str(), "rejected:invalid_text_encoding");
        // Invalid byte at the very end (no cap involved) is also rejected.
        let processed = inspect_attachment(&meta("bad.txt", "text/plain"), b"abc\xff", &limits());
        assert!(processed.is_rejected());
    }

    #[test]
    fn text_extraction_truncates_only_cap_split_char() {
        let mut limits = limits();
        limits.max_text_extract_bytes = 8;
        // 3-byte chars: cap 8 splits the third char (bytes 6..9).
        let text = "€€€€";
        let processed = inspect_attachment(&meta("a.txt", "text/plain"), text.as_bytes(), &limits);
        assert_eq!(processed.extracted_text(), Some("€€"));
        // A genuinely invalid lead byte at the cap boundary is NOT a split char.
        let mut bytes = b"abc".to_vec();
        bytes.push(0xff);
        bytes.extend_from_slice(b"defgh");
        let processed = inspect_attachment(&meta("a.txt", "text/plain"), &bytes, &limits);
        assert!(processed.is_rejected());
    }

    #[test]
    fn text_extraction_caps_size_at_char_boundary() {
        let mut limits = limits();
        limits.max_text_extract_bytes = 10;
        // 6 two-byte chars = 12 bytes; cap 10 splits the 5th char.
        let text = "яяяяяя";
        let processed = inspect_attachment(&meta("a.txt", "text/plain"), text.as_bytes(), &limits);
        let extracted = processed.extracted_text().expect("text");
        assert!(extracted.chars().count() <= 5);
        assert!(text.starts_with(extracted));
    }

    #[test]
    fn oversize_attachment_is_rejected() {
        let mut limits = limits();
        limits.max_file_bytes = 4;
        let processed = inspect_attachment(
            &meta("a.bin", "application/octet-stream"),
            &[1, 2, 3, 4, 5],
            &limits,
        );
        assert_eq!(processed.safety_str(), "rejected:too_large");
    }

    #[test]
    fn binary_attachments_pass_without_inspection() {
        let processed = inspect_attachment(
            &meta("model.bin", "application/octet-stream"),
            &[0x00, 0x01, 0x02],
            &limits(),
        );
        assert_eq!(processed.verdict, AttachmentVerdict::AcceptBinary);
    }

    #[test]
    fn valid_zip_passes() {
        let zip = make_zip(&[("docs/readme.txt", b"hello"), ("docs/a.md", b"world")]);
        let processed = inspect_attachment(&meta("pack.zip", "application/zip"), &zip, &limits());
        assert_eq!(processed.verdict, AttachmentVerdict::AcceptZip);
    }

    #[test]
    fn invalid_zip_is_rejected() {
        let processed = inspect_attachment(
            &meta("fake.zip", "application/zip"),
            b"not a zip",
            &limits(),
        );
        assert_eq!(processed.safety_str(), "rejected:invalid_zip");
    }

    #[test]
    fn zip_slip_paths_are_rejected() {
        for name in [
            "../evil.txt",
            "..\\evil.txt",
            "/etc/passwd",
            "C:/evil.txt",
            "a/../../evil.txt",
            "dir\\..\\evil.txt",
        ] {
            let zip = make_zip(&[(name, b"x")]);
            assert_eq!(
                inspect_zip(&zip),
                Err("unsafe_path"),
                "path {name:?} must be rejected"
            );
        }
    }

    #[test]
    fn symlink_entries_are_rejected() {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer
            .add_symlink("link", "/etc/passwd", options)
            .expect("symlink");
        let zip = writer.finish().expect("finish").into_inner();
        assert_eq!(inspect_zip(&zip), Err("symlink_entry"));
    }

    #[test]
    fn nested_zips_are_rejected() {
        let inner = make_zip(&[("a.txt", b"x")]);
        let outer = make_zip(&[("inner.zip", &inner)]);
        assert_eq!(inspect_zip(&outer), Err("nested_zip"));
    }

    #[test]
    fn compression_ratio_bomb_is_rejected() {
        // 1 MB of zeros compresses to ~1 KB: ratio far above 100.
        let bomb = vec![0u8; 1024 * 1024];
        let zip = make_zip(&[("bomb.txt", &bomb)]);
        assert_eq!(inspect_zip(&zip), Err("zip_bomb_ratio"));
    }

    #[test]
    fn too_many_entries_is_rejected() {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for index in 0..(ZIP_MAX_ENTRIES + 1) {
            writer
                .start_file(format!("f{index}.txt"), options)
                .expect("start");
            writer.write_all(b"x").expect("write");
        }
        let zip = writer.finish().expect("finish").into_inner();
        assert_eq!(inspect_zip(&zip), Err("too_many_entries"));
    }

    #[test]
    fn entry_size_bomb_is_rejected() {
        let mut limits_check = Vec::new();
        // Single entry just above ZIP_MAX_ENTRY_UNCOMPRESSED, stored (no
        // compression) so the ratio check does not fire first.
        let big = vec![1u8; (ZIP_MAX_ENTRY_UNCOMPRESSED + 1) as usize];
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.start_file("big.bin", options).expect("start");
        writer.write_all(&big).expect("write");
        limits_check.append(&mut writer.finish().expect("finish").into_inner());
        // Stored entries have ratio 1, so the entry size bound must fire.
        assert_eq!(inspect_zip(&limits_check), Err("entry_too_large"));
    }
}
