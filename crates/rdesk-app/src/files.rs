use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use directories::UserDirs;
use rdesk_core::protocol::{FileEntry, FileMessage, SessionMessage, TransferDirection};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};

pub const FILE_CHUNK_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferState {
    Hashing,
    Active,
    Completed,
    Cancelled(String),
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct TransferStatus {
    pub transfer_id: u64,
    pub file_name: String,
    pub direction: TransferDirection,
    pub total_size: u64,
    pub bytes_done: u64,
    pub resumed_from: u64,
    pub state: TransferState,
    pub speed_bps: u64,
    pub started_at: Instant,
}

impl TransferStatus {
    pub fn progress_fraction(&self) -> f32 {
        if self.total_size == 0 {
            if self.state == TransferState::Completed {
                1.0
            } else {
                0.0
            }
        } else {
            (self.bytes_done as f64 / self.total_size as f64).clamp(0.0, 1.0) as f32
        }
    }
}

#[cfg(windows)]
fn active_console_user_downloads_dir() -> Option<PathBuf> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};

    unsafe {
        let session_id = WTSGetActiveConsoleSessionId();
        if session_id == 0xFFFF_FFFF {
            return None;
        }
        let mut token = HANDLE::default();
        if WTSQueryUserToken(session_id, &mut token).is_err() {
            return None;
        }
        let result = SHGetKnownFolderPath(&FOLDERID_Downloads, KNOWN_FOLDER_FLAG(0), token);
        let _ = CloseHandle(token);
        let raw = result.ok()?;
        let path_str = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const _));
        let path = PathBuf::from(path_str?);
        if path.as_os_str().is_empty() {
            None
        } else {
            Some(path)
        }
    }
}

pub fn default_download_dir() -> PathBuf {
    #[cfg(windows)]
    if let Some(dir) = active_console_user_downloads_dir() {
        return dir;
    }
    UserDirs::new()
        .and_then(|u| {
            u.download_dir()
                .map(|p| p.to_path_buf())
                .or_else(|| u.desktop_dir().map(|p| p.to_path_buf()))
                .or_else(|| Some(u.home_dir().to_path_buf()))
        })
        .unwrap_or_else(std::env::temp_dir)
}

pub fn list_directory(path: Option<&str>) -> (String, Vec<FileEntry>, Option<String>) {
    let normalized = normalize_remote_path(path.unwrap_or("").trim());
    let trimmed = normalized.as_ref();
    if trimmed.is_empty() {
        #[allow(unused_mut)]
        let mut entries: Vec<FileEntry> = Vec::new();
        #[cfg(windows)]
        {
            for letter in b'A'..=b'Z' {
                let root = format!("{}:\\", letter as char);
                if Path::new(&root).exists() {
                    entries.push(FileEntry {
                        name: root.clone(),
                        full_path: root,
                        is_dir: true,
                        size: 0,
                        modified_unix_secs: 0,
                    });
                }
            }
            return ("".into(), entries, None);
        }
        #[cfg(not(windows))]
        {
            return list_directory(Some("/"));
        }
    }

    let p = Path::new(trimmed);
    let Ok(rd) = fs::read_dir(p) else {
        return (
            trimmed.to_string(),
            Vec::new(),
            Some(format!("Unable to open directory: {trimmed}")),
        );
    };

    let mut entries = Vec::new();
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().to_string();
        let full_path = item.path().to_string_lossy().to_string();
        if let Ok(meta) = item.metadata() {
            let is_dir = meta.is_dir();
            let size = if is_dir { 0 } else { meta.len() };
            let modified_unix_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            entries.push(FileEntry {
                name,
                full_path,
                is_dir,
                size,
                modified_unix_secs,
            });
        }
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    (trimmed.to_string(), entries, None)
}

pub fn parent_directory(current: &str) -> Option<String> {
    if current.is_empty() {
        return None;
    }
    let p = Path::new(current);
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            Some(parent.to_string_lossy().to_string())
        }
        _ => Some(String::new()),
    }
}

pub fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file.bin".into());
    let clean: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            _ => c,
        })
        .collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        "file.bin".into()
    } else {
        clean
    }
}

pub fn compute_file_sha256(path: &Path) -> Result<(u64, [u8; 32])> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let total_size = file.metadata()?.len();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 128 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok((total_size, hasher.finalize().into()))
}

/// Viewers (e.g. the PWA) may build host paths with Windows `\` separators. On
/// macOS/Linux hosts, turn `/Users/me/Downloads\file.png` into `/Users/me/Downloads/file.png`
/// instead of creating a file literally named `Downloads\file.png`.
fn normalize_remote_path(raw: &str) -> std::borrow::Cow<'_, str> {
    if !cfg!(windows) && raw.starts_with('/') && raw.contains('\\') {
        std::borrow::Cow::Owned(raw.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(raw)
    }
}

pub fn resolve_target_path(raw: &str) -> PathBuf {
    let raw = normalize_remote_path(raw);
    let p = Path::new(raw.as_ref());
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        default_download_dir().join(sanitize_filename(&raw))
    }
}

fn part_paths(target: &Path) -> (PathBuf, PathBuf) {
    let mut part = target.as_os_str().to_os_string();
    part.push(".rdeskpart");
    let mut meta = target.as_os_str().to_os_string();
    meta.push(".rdeskpart.meta");
    (PathBuf::from(part), PathBuf::from(meta))
}

fn write_part_meta(meta_path: &Path, total_size: u64, sha256: &[u8; 32]) -> Result<()> {
    let mut buf = Vec::with_capacity(40);
    buf.extend_from_slice(&total_size.to_le_bytes());
    buf.extend_from_slice(sha256);
    fs::write(meta_path, &buf)?;
    Ok(())
}

fn read_part_meta(meta_path: &Path) -> Option<(u64, [u8; 32])> {
    let data = fs::read(meta_path).ok()?;
    if data.len() != 40 {
        return None;
    }
    let total_size = u64::from_le_bytes(data[0..8].try_into().ok()?);
    let sha: [u8; 32] = data[8..40].try_into().ok()?;
    Some((total_size, sha))
}

struct IncomingFile {
    target_path: PathBuf,
    part_path: PathBuf,
    meta_path: PathBuf,
    file: File,
    total_size: u64,
    expected_sha256: [u8; 32],
    written: u64,
    chunks_since_ack: u32,
}

#[derive(Clone)]
pub struct FileTransferManager {
    inner: Arc<Mutex<ManagerInner>>,
}

struct ManagerInner {
    next_id: u64,
    incoming: HashMap<u64, IncomingFile>,
    resume_waiters: HashMap<u64, oneshot::Sender<(u64, bool, Option<String>)>>,
    cancel_flags: HashMap<u64, Arc<AtomicBool>>,
    statuses: HashMap<u64, TransferStatus>,
}

impl Default for FileTransferManager {
    fn default() -> Self {
        Self::new()
    }
}

impl FileTransferManager {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ManagerInner {
                next_id: 1,
                incoming: HashMap::new(),
                resume_waiters: HashMap::new(),
                cancel_flags: HashMap::new(),
                statuses: HashMap::new(),
            })),
        }
    }

    pub fn alloc_id(&self) -> u64 {
        let mut g = self.inner.lock().unwrap();
        let id = g.next_id;
        g.next_id += 1;
        id
    }

    pub fn statuses_snapshot(&self) -> Vec<TransferStatus> {
        let g = self.inner.lock().unwrap();
        let mut list: Vec<TransferStatus> = g.statuses.values().cloned().collect();
        list.sort_by(|a, b| b.transfer_id.cmp(&a.transfer_id));
        list
    }

    pub fn cancel_transfer(&self, transfer_id: u64, out_tx: &mpsc::Sender<SessionMessage>) {
        let mut g = self.inner.lock().unwrap();
        if let Some(flag) = g.cancel_flags.get(&transfer_id) {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(st) = g.statuses.get_mut(&transfer_id) {
            st.state = TransferState::Cancelled("cancelled by user".into());
        }
        g.incoming.remove(&transfer_id);
        let _ = out_tx.try_send(SessionMessage::File(FileMessage::Cancel {
            transfer_id,
            reason: "cancelled by user".into(),
        }));
    }

    /// Handles an incoming `FileMessage` on either Host or Viewer, returning replies to send.
    pub fn handle_message(
        &self,
        msg: FileMessage,
        allow_file_transfer: bool,
        outbound_tx: mpsc::Sender<SessionMessage>,
    ) {
        if !allow_file_transfer {
            match msg {
                FileMessage::ListDirRequest { req_id, .. } => {
                    let _ = outbound_tx.try_send(SessionMessage::File(FileMessage::ListDirResponse {
                        req_id,
                        current_path: String::new(),
                        entries: Vec::new(),
                        error: Some("file transfer disabled by host permissions".into()),
                    }));
                }
                FileMessage::QueryResume { transfer_id, .. } => {
                    let _ = outbound_tx.try_send(SessionMessage::File(FileMessage::ResumeStatus {
                        transfer_id,
                        existing_offset: 0,
                        accepted: false,
                        error: Some("file transfer disabled".into()),
                    }));
                }
                FileMessage::DownloadRequest { transfer_id, .. }
                | FileMessage::Offer { transfer_id, .. } => {
                    let _ = outbound_tx.try_send(SessionMessage::File(FileMessage::Cancel {
                        transfer_id,
                        reason: "file transfer disabled".into(),
                    }));
                }
                _ => {}
            }
            return;
        }

        match msg {
            FileMessage::ListDirRequest { req_id, path } => {
                let (current_path, entries, error) = list_directory(path.as_deref());
                let _ = outbound_tx.try_send(SessionMessage::File(FileMessage::ListDirResponse {
                    req_id,
                    current_path,
                    entries,
                    error,
                }));
            }
            FileMessage::QueryResume {
                transfer_id,
                target_path,
                total_size,
                sha256,
                ..
            } => {
                let target = resolve_target_path(&target_path);
                let (part_path, meta_path) = part_paths(&target);
                let existing_offset = if let Some((m_size, m_sha)) = read_part_meta(&meta_path) {
                    if m_size == total_size && m_sha == sha256 {
                        fs::metadata(&part_path)
                            .map(|m| m.len().min(total_size))
                            .unwrap_or(0)
                    } else {
                        0
                    }
                } else {
                    0
                };
                let _ = outbound_tx.try_send(SessionMessage::File(FileMessage::ResumeStatus {
                    transfer_id,
                    existing_offset,
                    accepted: true,
                    error: None,
                }));
            }
            FileMessage::ResumeStatus {
                transfer_id,
                existing_offset,
                accepted,
                error,
            } => {
                let waiter = self.inner.lock().unwrap().resume_waiters.remove(&transfer_id);
                if let Some(tx) = waiter {
                    let _ = tx.send((existing_offset, accepted, error));
                }
            }
            FileMessage::DownloadRequest {
                transfer_id,
                remote_path,
                local_target_path,
            } => {
                let mgr = self.clone();
                let src = PathBuf::from(remote_path);
                let tx = outbound_tx.clone();
                tokio::spawn(async move {
                    if let Err(e) = mgr
                        .send_file_task(
                            Some(transfer_id),
                            src,
                            local_target_path,
                            TransferDirection::HostToViewer,
                            tx.clone(),
                        )
                        .await
                    {
                        let _ = tx
                            .send(SessionMessage::File(FileMessage::Cancel {
                                transfer_id,
                                reason: e.to_string(),
                            }))
                            .await;
                    }
                });
            }
            FileMessage::Offer {
                transfer_id,
                direction,
                target_path,
                file_name,
                total_size,
                sha256,
                start_offset,
            } => {
                let target = resolve_target_path(&target_path);
                if let Some(parent) = target.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let (part_path, meta_path) = part_paths(&target);
                let open_res = OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .open(&part_path)
                    .and_then(|mut f| {
                        f.set_len(start_offset)?;
                        f.seek(SeekFrom::Start(start_offset))?;
                        Ok(f)
                    });

                match open_res {
                    Ok(file) => {
                        let _ = write_part_meta(&meta_path, total_size, &sha256);
                        let mut g = self.inner.lock().unwrap();
                        g.incoming.insert(
                            transfer_id,
                            IncomingFile {
                                target_path: target,
                                part_path,
                                meta_path,
                                file,
                                total_size,
                                expected_sha256: sha256,
                                written: start_offset,
                                chunks_since_ack: 0,
                            },
                        );
                        g.statuses.insert(
                            transfer_id,
                            TransferStatus {
                                transfer_id,
                                file_name,
                                direction,
                                total_size,
                                bytes_done: start_offset,
                                resumed_from: start_offset,
                                state: TransferState::Active,
                                speed_bps: 0,
                                started_at: Instant::now(),
                            },
                        );
                    }
                    Err(e) => {
                        let _ = outbound_tx.try_send(SessionMessage::File(FileMessage::Cancel {
                            transfer_id,
                            reason: format!("cannot open destination {}: {e}", target.display()),
                        }));
                    }
                }
            }
            FileMessage::Chunk {
                transfer_id,
                offset,
                data,
            } => {
                let mut g = self.inner.lock().unwrap();
                let Some(inc) = g.incoming.get_mut(&transfer_id) else {
                    return;
                };
                if offset != inc.written {
                    if let Err(e) = inc.file.seek(SeekFrom::Start(offset)) {
                        let reason = format!("seek error: {e}");
                        g.incoming.remove(&transfer_id);
                        if let Some(st) = g.statuses.get_mut(&transfer_id) {
                            st.state = TransferState::Failed(reason.clone());
                        }
                        let _ = outbound_tx.try_send(SessionMessage::File(FileMessage::Cancel {
                            transfer_id,
                            reason,
                        }));
                        return;
                    }
                }
                if let Err(e) = inc.file.write_all(&data) {
                    let reason = format!("write error: {e}");
                    g.incoming.remove(&transfer_id);
                    if let Some(st) = g.statuses.get_mut(&transfer_id) {
                        st.state = TransferState::Failed(reason.clone());
                    }
                    let _ = outbound_tx.try_send(SessionMessage::File(FileMessage::Cancel {
                        transfer_id,
                        reason,
                    }));
                    return;
                }
                inc.written = offset + data.len() as u64;
                inc.chunks_since_ack += 1;
                let written = inc.written;
                let should_ack = inc.chunks_since_ack >= 8 || written >= inc.total_size;
                if should_ack {
                    inc.chunks_since_ack = 0;
                    let _ = outbound_tx.try_send(SessionMessage::File(FileMessage::ChunkAck {
                        transfer_id,
                        acked_offset: written,
                    }));
                }
                if let Some(st) = g.statuses.get_mut(&transfer_id) {
                    st.bytes_done = written;
                    let secs = st.started_at.elapsed().as_secs_f64().max(0.05);
                    st.speed_bps =
                        ((written.saturating_sub(st.resumed_from)) as f64 / secs) as u64;
                }
            }
            FileMessage::Complete {
                transfer_id,
                sha256,
            } => {
                let inc_opt = self.inner.lock().unwrap().incoming.remove(&transfer_id);
                let Some(mut inc) = inc_opt else {
                    return;
                };
                let finish_res = (|| -> Result<()> {
                    inc.file.flush()?;
                    drop(inc.file);
                    let (actual_len, actual_sha) = compute_file_sha256(&inc.part_path)?;
                    if actual_len != inc.total_size {
                        bail!("size mismatch: got {actual_len}, expected {}", inc.total_size);
                    }
                    if actual_sha != sha256 || actual_sha != inc.expected_sha256 {
                        bail!("SHA-256 checksum mismatch");
                    }
                    if inc.target_path.exists() {
                        let _ = fs::remove_file(&inc.target_path);
                    }
                    fs::rename(&inc.part_path, &inc.target_path)?;
                    let _ = fs::remove_file(&inc.meta_path);
                    Ok(())
                })();

                let mut g = self.inner.lock().unwrap();
                if let Some(st) = g.statuses.get_mut(&transfer_id) {
                    match finish_res {
                        Ok(()) => {
                            st.bytes_done = st.total_size;
                            st.state = TransferState::Completed;
                        }
                        Err(e) => {
                            st.state = TransferState::Failed(e.to_string());
                        }
                    }
                }
            }
            FileMessage::Cancel {
                transfer_id,
                reason,
            } => {
                let mut g = self.inner.lock().unwrap();
                if let Some(flag) = g.cancel_flags.get(&transfer_id) {
                    flag.store(true, Ordering::Relaxed);
                }
                g.incoming.remove(&transfer_id);
                if let Some(st) = g.statuses.get_mut(&transfer_id) {
                    st.state = TransferState::Cancelled(reason);
                }
            }
            _ => {}
        }
    }

    pub fn spawn_upload(
        &self,
        local_path: PathBuf,
        remote_target_path: String,
        outbound_tx: mpsc::Sender<SessionMessage>,
    ) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let tid = mgr.alloc_id();
            if let Err(e) = mgr
                .send_file_task(
                    Some(tid),
                    local_path,
                    remote_target_path,
                    TransferDirection::ViewerToHost,
                    outbound_tx,
                )
                .await
            {
                let mut g = mgr.inner.lock().unwrap();
                if let Some(st) = g.statuses.get_mut(&tid) {
                    st.state = TransferState::Failed(e.to_string());
                }
            }
        });
    }

    pub fn request_download(
        &self,
        remote_path: String,
        local_target_path: String,
        outbound_tx: &mpsc::Sender<SessionMessage>,
    ) {
        let tid = self.alloc_id();
        let file_name = sanitize_filename(&remote_path);
        self.inner.lock().unwrap().statuses.insert(
            tid,
            TransferStatus {
                transfer_id: tid,
                file_name,
                direction: TransferDirection::HostToViewer,
                total_size: 0,
                bytes_done: 0,
                resumed_from: 0,
                state: TransferState::Active,
                speed_bps: 0,
                started_at: Instant::now(),
            },
        );
        let _ = outbound_tx.try_send(SessionMessage::File(FileMessage::DownloadRequest {
            transfer_id: tid,
            remote_path,
            local_target_path,
        }));
    }

    async fn send_file_task(
        &self,
        existing_tid: Option<u64>,
        src_path: PathBuf,
        target_path: String,
        direction: TransferDirection,
        outbound_tx: mpsc::Sender<SessionMessage>,
    ) -> Result<()> {
        let tid = existing_tid.unwrap_or_else(|| self.alloc_id());
        let file_name = src_path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "file.bin".into());

        let cancel_flag = Arc::new(AtomicBool::new(false));
        {
            let mut g = self.inner.lock().unwrap();
            g.cancel_flags.insert(tid, Arc::clone(&cancel_flag));
            g.statuses.insert(
                tid,
                TransferStatus {
                    transfer_id: tid,
                    file_name: file_name.clone(),
                    direction,
                    total_size: 0,
                    bytes_done: 0,
                    resumed_from: 0,
                    state: TransferState::Hashing,
                    speed_bps: 0,
                    started_at: Instant::now(),
                },
            );
        }

        let src_hash_path = src_path.clone();
        let (total_size, sha256) =
            tokio::task::spawn_blocking(move || compute_file_sha256(&src_hash_path)).await??;

        let (res_tx, res_rx) = oneshot::channel();
        {
            let mut g = self.inner.lock().unwrap();
            g.resume_waiters.insert(tid, res_tx);
            if let Some(st) = g.statuses.get_mut(&tid) {
                st.total_size = total_size;
            }
        }

        outbound_tx
            .send(SessionMessage::File(FileMessage::QueryResume {
                transfer_id: tid,
                direction,
                target_path: target_path.clone(),
                total_size,
                sha256,
            }))
            .await
            .map_err(|_| anyhow!("session outbound closed"))?;

        let (start_offset, accepted, err_opt) =
            tokio::time::timeout(Duration::from_secs(15), res_rx)
                .await
                .map_err(|_| anyhow!("resume query timed out"))?
                .map_err(|_| anyhow!("resume waiter cancelled"))?;

        if !accepted {
            bail!("{}", err_opt.unwrap_or_else(|| "transfer rejected".into()));
        }

        let start_offset = start_offset.min(total_size);
        {
            let mut g = self.inner.lock().unwrap();
            if let Some(st) = g.statuses.get_mut(&tid) {
                st.resumed_from = start_offset;
                st.bytes_done = start_offset;
                st.state = TransferState::Active;
                st.started_at = Instant::now();
            }
        }

        outbound_tx
            .send(SessionMessage::File(FileMessage::Offer {
                transfer_id: tid,
                direction,
                target_path,
                file_name,
                total_size,
                sha256,
                start_offset,
            }))
            .await
            .map_err(|_| anyhow!("session outbound closed"))?;

        let mut file = File::open(&src_path)?;
        file.seek(SeekFrom::Start(start_offset))?;
        let mut offset = start_offset;
        let mut buf = vec![0u8; FILE_CHUNK_SIZE];

        while offset < total_size {
            if cancel_flag.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            // Pace gently so video/input traffic stays responsive
            while outbound_tx.capacity() < 32 {
                tokio::time::sleep(Duration::from_millis(8)).await;
                if outbound_tx.is_closed() || cancel_flag.load(Ordering::Relaxed) {
                    bail!("transfer aborted");
                }
            }
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            outbound_tx
                .send(SessionMessage::File(FileMessage::Chunk {
                    transfer_id: tid,
                    offset,
                    data: buf[..n].to_vec(),
                }))
                .await
                .map_err(|_| anyhow!("session outbound closed"))?;
            offset += n as u64;

            let mut g = self.inner.lock().unwrap();
            if let Some(st) = g.statuses.get_mut(&tid) {
                st.bytes_done = offset;
                let secs = st.started_at.elapsed().as_secs_f64().max(0.05);
                st.speed_bps = ((offset.saturating_sub(start_offset)) as f64 / secs) as u64;
            }
        }

        outbound_tx
            .send(SessionMessage::File(FileMessage::Complete {
                transfer_id: tid,
                sha256,
            }))
            .await
            .map_err(|_| anyhow!("session outbound closed"))?;

        let mut g = self.inner.lock().unwrap();
        g.cancel_flags.remove(&tid);
        if let Some(st) = g.statuses.get_mut(&tid) {
            st.bytes_done = total_size;
            st.state = TransferState::Completed;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn backslash_paths_from_viewers_map_to_unix_dirs() {
        assert_eq!(
            resolve_target_path("/Users/me/Downloads\\IMG_1.png"),
            PathBuf::from("/Users/me/Downloads/IMG_1.png")
        );
        assert_eq!(normalize_remote_path("/Users\\me"), "/Users/me");
        // Relative names still land in the download dir.
        assert_eq!(resolve_target_path("a.txt"), default_download_dir().join("a.txt"));
    }

    #[tokio::test]
    async fn resumable_file_transfer_resumes_from_partial_offset() {
        let tmp = std::env::temp_dir().join(format!("rdesk_ft_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let src_path = tmp.join("source.bin");
        let dst_path = tmp.join("dest.bin");
        let payload: Vec<u8> = (0..(200 * 1024)).map(|i| (i % 251) as u8).collect();
        fs::write(&src_path, &payload).unwrap();

        let (total_size, sha) = compute_file_sha256(&src_path).unwrap();

        // Simulate an interrupted prior download with first 70KB already in .rdeskpart
        let (part_path, meta_path) = part_paths(&dst_path);
        fs::write(&part_path, &payload[..70_000]).unwrap();
        write_part_meta(&meta_path, total_size, &sha).unwrap();

        let (a_tx, mut a_rx) = mpsc::channel::<SessionMessage>(512);
        let (b_tx, mut b_rx) = mpsc::channel::<SessionMessage>(512);
        let recv_mgr = FileTransferManager::new();
        let send_mgr = FileTransferManager::new();

        let r2 = recv_mgr.clone();
        let b_tx2 = b_tx.clone();
        let rt_recv = tokio::spawn(async move {
            while let Some(SessionMessage::File(fm)) = a_rx.recv().await {
                let done = matches!(fm, FileMessage::Complete { .. });
                r2.handle_message(fm, true, b_tx2.clone());
                if done {
                    break;
                }
            }
        });

        let s2 = send_mgr.clone();
        let a_tx2 = a_tx.clone();
        let rt_send_rx = tokio::spawn(async move {
            while let Some(SessionMessage::File(fm)) = b_rx.recv().await {
                s2.handle_message(fm, true, a_tx2.clone());
            }
        });

        send_mgr
            .send_file_task(
                None,
                src_path.clone(),
                dst_path.to_string_lossy().to_string(),
                TransferDirection::ViewerToHost,
                a_tx,
            )
            .await
            .unwrap();

        rt_recv.await.unwrap();
        rt_send_rx.abort();

        let statuses = send_mgr.statuses_snapshot();
        assert_eq!(statuses[0].resumed_from, 70_000);
        assert_eq!(statuses[0].state, TransferState::Completed);

        let got = fs::read(&dst_path).unwrap();
        assert_eq!(got, payload);
        assert!(!part_path.exists());
        assert!(!meta_path.exists());
        let _ = fs::remove_dir_all(&tmp);
    }
}
