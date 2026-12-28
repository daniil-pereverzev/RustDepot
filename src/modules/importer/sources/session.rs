//! File-backed MTProto session storage for the importer's Telegram user
//! client (feature `importer-telegram`).
//!
//! grammers' own persistent storage (SqliteSession) pulls in libsql; this
//! implementation keeps the session in a single file inside `DATA_DIR` instead:
//! - JSON snapshot of the session state (auth keys hex-encoded), written
//!   atomically (tmp file + rename) with 0600 permissions on Unix;
//! - auth-critical mutations (DC options / auth keys) persist immediately;
//! - high-frequency mutations (peer cache, update state) persist at most once
//!   every few seconds plus on explicit [`FileSession::flush`];
//! - the file lives under `DATA_DIR` (gitignored, never in release archives)
//!   and is never logged.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use grammers_client::session::storages::ErasedSession;
use grammers_client::session::types::{
    ChannelState, DcOption, PeerId, PeerInfo, UpdateState, UpdatesState,
};
use grammers_client::session::{BoxFuture, Session, SessionData};

/// Minimum interval between throttled persists.
const PERSIST_THROTTLE: Duration = Duration::from_secs(5);

/// Session file errors. Messages never contain session material.
#[derive(Debug)]
pub enum SessionFileError {
    Io(String),
    Corrupt(String),
    Poisoned,
}

impl std::fmt::Display for SessionFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionFileError::Io(msg) => write!(f, "session io error: {msg}"),
            SessionFileError::Corrupt(msg) => write!(f, "session file corrupt: {msg}"),
            SessionFileError::Poisoned => write!(f, "session lock poisoned"),
        }
    }
}

impl std::error::Error for SessionFileError {}

/// Serde mirror of [`SessionData`] (which itself is not serializable).
/// Vecs instead of maps so JSON keys stay simple.
#[derive(serde::Serialize, serde::Deserialize)]
struct Snapshot {
    home_dc: i32,
    dc_options: Vec<DcOption>,
    peer_infos: Vec<(PeerId, PeerInfo)>,
    updates_state: UpdatesState,
}

impl From<&SessionData> for Snapshot {
    fn from(data: &SessionData) -> Self {
        Self {
            home_dc: data.home_dc,
            dc_options: data.dc_options.values().cloned().collect(),
            peer_infos: data
                .peer_infos
                .iter()
                .map(|(id, info)| (*id, info.clone()))
                .collect(),
            updates_state: data.updates_state.clone(),
        }
    }
}

impl From<Snapshot> for SessionData {
    fn from(snapshot: Snapshot) -> Self {
        // Start from the statically-known DC options and overlay the cached
        // ones (which carry the auth keys) so a partial snapshot never loses
        // the built-in datacenter list.
        let mut dc_options = SessionData::default().dc_options;
        for option in snapshot.dc_options {
            dc_options.insert(option.id, option);
        }
        Self {
            home_dc: snapshot.home_dc,
            dc_options,
            peer_infos: snapshot.peer_infos.into_iter().collect(),
            updates_state: snapshot.updates_state,
        }
    }
}

/// A [`Session`] persisting to one JSON file.
pub struct FileSession {
    path: PathBuf,
    data: Mutex<SessionData>,
    last_persist: Mutex<Option<Instant>>,
    /// Whether the session file already existed when opened.
    existed: bool,
    /// Unique suffix for tmp files: grammers calls session mutations from
    /// several sender tasks concurrently, so flushes can overlap. A shared
    /// tmp name would let two flushes truncate/rename each other's file and
    /// corrupt the session; a unique tmp name per flush makes every rename
    /// an atomic last-writer-wins replace of a COMPLETE file.
    flush_seq: AtomicU64,
}

impl FileSession {
    /// Open (or create) the session file at `path`.
    /// Returns the session and whether a file already existed.
    pub async fn open(path: PathBuf) -> Result<(Arc<Self>, bool), SessionFileError> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| SessionFileError::Io(e.to_string()))?;
        }
        let (data, existed) = match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let snapshot: Snapshot = serde_json::from_slice(&bytes)
                    .map_err(|e| SessionFileError::Corrupt(e.to_string()))?;
                (SessionData::from(snapshot), true)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                (SessionData::default(), false)
            }
            Err(err) => return Err(SessionFileError::Io(err.to_string())),
        };
        Ok((
            Arc::new(Self {
                path,
                data: Mutex::new(data),
                last_persist: Mutex::new(None),
                existed,
                flush_seq: AtomicU64::new(0),
            }),
            existed,
        ))
    }

    /// Path of the session file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the file existed at open time (used to distinguish a fresh
    /// session from a revoked one).
    pub fn existed(&self) -> bool {
        self.existed
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, SessionData>, SessionFileError> {
        self.data.lock().map_err(|_| SessionFileError::Poisoned)
    }

    /// Persist the current state immediately (atomic tmp+rename, 0600).
    /// Safe under concurrent flushes: each flush writes its own uniquely
    /// named tmp file and atomically renames it over the destination, so
    /// the session file always holds one complete snapshot.
    pub fn flush(&self) -> Result<(), SessionFileError> {
        let snapshot = {
            let data = self.lock()?;
            Snapshot::from(&*data)
        };
        let bytes =
            serde_json::to_vec(&snapshot).map_err(|e| SessionFileError::Corrupt(e.to_string()))?;
        let seq = self.flush_seq.fetch_add(1, Ordering::Relaxed);
        let tmp = self.path.with_extension(format!("session.{seq}.tmp"));
        write_secret_file(&tmp, &bytes)?;
        if let Err(err) = replace_file(&tmp, &self.path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        *self
            .last_persist
            .lock()
            .map_err(|_| SessionFileError::Poisoned)? = Some(Instant::now());
        Ok(())
    }

    /// Persist immediately for auth-critical mutations.
    fn persist_now(&self) {
        if let Err(err) = self.flush() {
            tracing::warn!(%err, "session persist failed");
        }
    }

    /// Persist at most once per [`PERSIST_THROTTLE`] for frequent mutations.
    fn persist_throttled(&self) {
        let due = {
            let last = self.last_persist.lock().unwrap_or_else(|e| e.into_inner());
            last.is_none_or(|instant| instant.elapsed() >= PERSIST_THROTTLE)
        };
        if due {
            self.persist_now();
        }
    }

    /// Erase into the type-erased session handle grammers expects.
    pub fn erased(self: &Arc<Self>) -> Arc<ErasedSession> {
        grammers_client::session::storages::erase(self.clone())
    }
}

impl Session for FileSession {
    type Error = SessionFileError;

    fn home_dc_id(&self) -> Result<i32, Self::Error> {
        Ok(self.lock()?.home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            self.lock()?.home_dc = dc_id;
            self.persist_now();
            Ok(())
        })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, Self::Error> {
        Ok(self.lock()?.dc_options.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), Self::Error>> {
        let option = dc_option.clone();
        Box::pin(async move {
            self.lock()?.dc_options.insert(option.id, option);
            // Auth keys live here: always persist immediately.
            self.persist_now();
            Ok(())
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, Self::Error>> {
        Box::pin(async move { Ok(self.lock()?.peer_infos.get(&peer).cloned()) })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            {
                let mut data = self.lock()?;
                data.peer_infos
                    .entry(peer.id())
                    .or_insert_with(|| peer.clone())
                    .extend_info(&peer);
            }
            self.persist_throttled();
            Ok(())
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, Self::Error>> {
        Box::pin(async move { Ok(self.lock()?.updates_state.clone()) })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            {
                let mut data = self.lock()?;
                match update {
                    UpdateState::All(state) => data.updates_state = state,
                    UpdateState::Primary { pts, date, seq } => {
                        data.updates_state.pts = pts;
                        data.updates_state.date = date;
                        data.updates_state.seq = seq;
                    }
                    UpdateState::Secondary { qts } => data.updates_state.qts = qts,
                    UpdateState::Channel { id, pts } => {
                        let channels = &mut data.updates_state.channels;
                        match channels.iter_mut().find(|c| c.id == id) {
                            Some(existing) => existing.pts = pts,
                            None => channels.push(ChannelState { id, pts }),
                        }
                    }
                }
            }
            self.persist_throttled();
            Ok(())
        })
    }
}

/// Write a file containing session material with owner-only permissions
/// BEFORE any secret bytes reach disk (no world-readable window, including
/// for a tmp file left behind by a previous crash).
fn write_secret_file(path: &Path, bytes: &[u8]) -> Result<(), SessionFileError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| SessionFileError::Io(e.to_string()))?;
        // Also covers a pre-existing tmp file with wider permissions.
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| SessionFileError::Io(e.to_string()))?;
        std::io::Write::write_all(&mut file, bytes)
            .map_err(|e| SessionFileError::Io(e.to_string()))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        // Windows has no mode bits; DATA_DIR lives in the user profile.
        std::fs::write(path, bytes).map_err(|e| SessionFileError::Io(e.to_string()))
    }
}

/// Atomically replace `path` with `tmp` where the platform allows it.
///
/// Unix `rename(2)` replaces the destination atomically. Windows
/// `MoveFileEx` without `MOVEFILE_REPLACE_EXISTING` (what `std::fs::rename`
/// uses) fails when the destination exists, so the previous file is first
/// moved aside to a backup, the new file is renamed into place, and the
/// backup is removed. A crash between those steps still leaves a
/// recoverable `.bak` copy instead of no session at all.
fn replace_file(tmp: &Path, path: &Path) -> Result<(), SessionFileError> {
    #[cfg(unix)]
    {
        std::fs::rename(tmp, path).map_err(|e| SessionFileError::Io(e.to_string()))
    }
    #[cfg(windows)]
    {
        let backup = path.with_extension("session.bak");
        if path.exists() {
            let _ = std::fs::remove_file(&backup);
            std::fs::rename(path, &backup).map_err(|e| SessionFileError::Io(e.to_string()))?;
        }
        if let Err(err) = std::fs::rename(tmp, path) {
            // Best effort: put the previous session back.
            if backup.exists() {
                let _ = std::fs::rename(&backup, path);
            }
            return Err(SessionFileError::Io(err.to_string()));
        }
        let _ = std::fs::remove_file(&backup);
        Ok(())
    }
}

/// Default session file location inside the data directory.
pub fn session_path(data_dir: &Path) -> PathBuf {
    data_dir.join("importer").join("telegram.session")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fresh_session_reports_not_existing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("importer").join("telegram.session");
        let (session, existed) = FileSession::open(path).await.unwrap();
        assert!(!existed);
        assert!(!session.existed());
        assert!(!session.path().exists(), "no file until first persist");
    }

    #[tokio::test]
    async fn session_roundtrip_preserves_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("telegram.session");
        let (session, _) = FileSession::open(path.clone()).await.unwrap();

        session.set_home_dc_id(4).await.unwrap();
        let mut option = SessionData::default()
            .dc_options
            .values()
            .next()
            .unwrap()
            .clone();
        option.id = 4;
        option.auth_key = Some([7u8; 256]);
        session.set_dc_option(&option).await.unwrap();

        // Reopen: state must survive.
        let (reopened, existed) = FileSession::open(path.clone()).await.unwrap();
        assert!(existed);
        assert_eq!(reopened.home_dc_id().unwrap(), 4);
        let loaded = reopened.dc_option(4).unwrap().unwrap();
        assert_eq!(loaded.auth_key, Some([7u8; 256]));
    }

    #[tokio::test]
    async fn corrupt_session_file_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("telegram.session");
        std::fs::write(&path, b"not json").unwrap();
        match FileSession::open(path).await {
            Err(SessionFileError::Corrupt(_)) => {}
            Err(other) => panic!("unexpected error: {other}"),
            Ok(_) => panic!("corrupt file must not open"),
        }
    }

    #[tokio::test]
    async fn peer_cache_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("telegram.session");
        let (session, _) = FileSession::open(path.clone()).await.unwrap();
        let peer_id = PeerId::user(42).unwrap();
        let info = PeerInfo::User {
            id: 42,
            auth: None,
            bot: None,
            is_self: None,
        };
        session.cache_peer(info).await.unwrap();
        session.flush().unwrap();

        let (reopened, _) = FileSession::open(path).await.unwrap();
        let loaded = reopened.peer(peer_id).await.unwrap();
        assert!(loaded.is_some());
    }

    #[tokio::test]
    async fn repeated_flush_replaces_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("telegram.session");
        let (session, _) = FileSession::open(path.clone()).await.unwrap();
        // Each iteration persists twice over an already-existing file; this
        // is the case where a plain rename fails on Windows.
        for dc in 1..=3 {
            session.set_home_dc_id(dc).await.unwrap();
            session.flush().unwrap();
            let (reopened, existed) = FileSession::open(path.clone()).await.unwrap();
            assert!(existed);
            assert_eq!(reopened.home_dc_id().unwrap(), dc);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn session_file_is_owner_only_from_creation() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("telegram.session");
        let (session, _) = FileSession::open(path.clone()).await.unwrap();
        session.set_home_dc_id(2).await.unwrap(); // auth-critical: persists now
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "session file must be owner-only");
        // Flushes use unique tmp names and never leave them behind.
        session.flush().unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no tmp files left behind: {leftovers:?}"
        );
    }

    /// F9a regression: grammers mutates the session from several tasks at
    /// once. The old fixed tmp name let concurrent flushes rename over each
    /// other (on Windows a plain rename even fails when the target exists),
    /// which could corrupt the session file. Unique tmp names plus an
    /// atomic replace keep every flush one complete snapshot.
    #[tokio::test]
    async fn concurrent_flushes_never_corrupt_the_session_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("telegram.session");
        let (session, _) = FileSession::open(path.clone()).await.unwrap();
        let session = std::sync::Arc::new(session);
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for worker in 0..8i32 {
            let session = session.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                for round in 0..25i32 {
                    // set_home_dc_id persists immediately; the explicit
                    // flush doubles the write pressure.
                    session
                        .set_home_dc_id(worker + round % 4 + 1)
                        .await
                        .unwrap();
                    session.flush().unwrap();
                }
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        session.flush().unwrap();

        // The file is one complete, parseable snapshot.
        let (reopened, existed) = FileSession::open(path.clone()).await.unwrap();
        assert!(existed);
        let dc = reopened.home_dc_id().unwrap();
        assert!((1..=8).contains(&dc), "sane home dc: {dc}");

        // No tmp files left behind by any flush.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no tmp files left behind: {leftovers:?}"
        );
    }

    #[test]
    fn session_path_is_inside_data_dir() {
        let path = session_path(Path::new("/data"));
        assert_eq!(path, Path::new("/data/importer/telegram.session"));
    }
}
