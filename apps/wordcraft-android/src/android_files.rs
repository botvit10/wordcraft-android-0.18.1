//! Android file service bridging WordCraft's `craft::host::Files` to Android Storage Access
//! Framework (SAF) through `MainActivity`.
//!
//! Requests are written atomically to `<ipc_dir>/req_<id>.json`, picked up by `MainActivity`
//! via `FileObserver`, executed with native Android SAF launchers (`ACTION_OPEN_DOCUMENT` /
//! `ACTION_CREATE_DOCUMENT`), and answered via `<ipc_dir>/res_<id>.json`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use craft::host::{FileError, Files, PickId, PickKind, PickRequest, Picked, Wake, WriteIntent};
use serde::{Deserialize, Serialize};

/// Largest file read back from SAF staging or inbox (512 MiB, matching the web host cap).
pub const MAX_STAGED_BYTES: u64 = 512 << 20;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct IpcRequest<'a> {
    id: u64,
    kind: &'static str,
    purpose: &'a str,
    multiple: bool,
    save_as: bool,
    file_name: Option<&'a str>,
    extensions: Vec<String>,
    bytes_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IpcResponse {
    status: String,
    #[serde(default)]
    files: Vec<IpcStagedFile>,
    #[serde(default)]
    file_name: Option<String>,
    #[serde(default)]
    local_path: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IpcStagedFile {
    name: String,
    path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingKind {
    save: bool,
    save_as: bool,
}

/// File service for Android: app-private documents folder plus SAF picker IPC with `MainActivity`.
pub struct AndroidFiles {
    ipc_dir: PathBuf,
    docs_dir: PathBuf,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, PendingKind>>,
    immediate: Mutex<HashMap<u64, Picked>>,
    wake: Wake,
}

impl AndroidFiles {
    /// Creates an Android file service using `ipc_dir` for SAF requests/responses and `docs_dir`
    /// as the default documents folder.
    pub fn new(ipc_dir: PathBuf, docs_dir: PathBuf, wake: Wake) -> Self {
        let _ = fs::create_dir_all(&ipc_dir);
        let _ = fs::create_dir_all(&docs_dir);
        Self {
            ipc_dir,
            docs_dir,
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            immediate: Mutex::new(HashMap::new()),
            wake,
        }
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn req_path(&self, id: u64) -> PathBuf {
        self.ipc_dir.join(format!("req_{id}.json"))
    }

    fn res_path(&self, id: u64) -> PathBuf {
        self.ipc_dir.join(format!("res_{id}.json"))
    }

    fn save_bytes_path(&self, id: u64) -> PathBuf {
        self.ipc_dir.join(format!("save_{id}.bin"))
    }

    fn res_stage_dir(&self, id: u64) -> PathBuf {
        self.ipc_dir.join(format!("res_{id}"))
    }

    fn cleanup(&self, id: u64) {
        let _ = fs::remove_file(self.req_path(id));
        let _ = fs::remove_file(self.res_path(id));
        let _ = fs::remove_file(self.save_bytes_path(id));
        let _ = fs::remove_dir_all(self.res_stage_dir(id));
    }

    fn write_request(&self, id: u64, req: &IpcRequest<'_>) -> Result<(), String> {
        let json = serde_json::to_vec(req).map_err(|e| format!("serialize SAF request: {e}"))?;
        atomic_write(&self.req_path(id), &json).map_err(|e| format!("write SAF request: {e}"))?;
        self.wake.wake();
        Ok(())
    }
}

impl Files for AndroidFiles {
    fn pick(&self, request: PickRequest) -> PickId {
        let id = self.alloc_id();
        let (kind, multiple) = match request.kind {
            PickKind::Open => ("open", false),
            PickKind::OpenMany => ("open", true),
            PickKind::Save => ("save", false),
            PickKind::Folder => {
                self.immediate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id, Picked::Paths(vec![self.docs_dir.clone()]));
                return PickId(id);
            }
        };
        let extensions = collect_extensions(&request);
        let ipc_req = IpcRequest {
            id,
            kind,
            purpose: &request.purpose,
            multiple,
            save_as: request.save_as,
            file_name: request.file_name.as_deref(),
            extensions,
            bytes_path: None,
        };
        match self.write_request(id, &ipc_req) {
            Ok(()) => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(
                    id,
                    PendingKind { save: kind == "save", save_as: request.save_as },
                );
            }
            Err(err) => {
                self.immediate.lock().unwrap_or_else(|e| e.into_inner()).insert(id, Picked::Failed(err));
            }
        }
        PickId(id)
    }

    fn take_answer(&self, id: PickId) -> Option<Picked> {
        if let Some(answer) = self.immediate.lock().unwrap_or_else(|e| e.into_inner()).remove(&id.0) {
            return Some(answer);
        }
        let kind = {
            let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            *pending.get(&id.0)?
        };
        let res_path = self.res_path(id.0);
        if !res_path.is_file() {
            return None;
        }
        let raw = match fs::read(&res_path) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id.0);
                self.cleanup(id.0);
                return Some(Picked::Failed(format!("failed to read SAF response: {err}")));
            }
        };
        let parsed: Result<IpcResponse, _> = serde_json::from_slice(&raw);
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id.0);
        let picked = match parsed {
            Ok(resp) => decode_response(resp, kind, &self.ipc_dir),
            Err(err) => Picked::Failed(format!("invalid SAF response: {err}")),
        };
        self.cleanup(id.0);
        Some(picked)
    }

    fn forget(&self, id: PickId) {
        self.immediate.lock().unwrap_or_else(|e| e.into_inner()).remove(&id.0);
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id.0);
        self.cleanup(id.0);
    }

    fn pick_pending(&self) -> bool {
        !self.pending.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    fn read(&self, path: &Path) -> Result<Vec<u8>, FileError> {
        fs::read(path).map_err(|e| io_file_error(e, path))
    }

    fn write(&self, path: &Path, bytes: &[u8], _intent: WriteIntent) -> Result<bool, FileError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| io_file_error(e, path))?;
        }
        let mut tmp_os = path.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp = PathBuf::from(tmp_os);
        fs::write(&tmp, bytes).map_err(|e| io_file_error(e, path))?;
        fs::rename(&tmp, path).map_err(|e| io_file_error(e, path))?;
        Ok(false)
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn last_folder(&self, _purpose: &str) -> Option<PathBuf> {
        Some(self.docs_dir.clone())
    }

    fn save(&self, request: PickRequest, bytes: Vec<u8>) -> PickId {
        let id = self.alloc_id();
        let bytes_path = self.save_bytes_path(id);
        if let Err(err) = atomic_write(&bytes_path, &bytes) {
            self.immediate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id, Picked::Failed(format!("failed to stage file for save: {err}")));
            return PickId(id);
        }
        let extensions = collect_extensions(&request);
        let ipc_req = IpcRequest {
            id,
            kind: "save",
            purpose: &request.purpose,
            multiple: false,
            save_as: request.save_as,
            file_name: request.file_name.as_deref(),
            extensions,
            bytes_path: Some(bytes_path.to_string_lossy().into_owned()),
        };
        match self.write_request(id, &ipc_req) {
            Ok(()) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id, PendingKind { save: true, save_as: request.save_as });
            }
            Err(err) => {
                self.cleanup(id);
                self.immediate.lock().unwrap_or_else(|e| e.into_inner()).insert(id, Picked::Failed(err));
            }
        }
        PickId(id)
    }

    fn can_pick(&self) -> bool {
        true
    }

    fn browser_saves(&self) -> bool {
        false
    }
}

fn io_file_error(err: std::io::Error, path: &Path) -> FileError {
    match err.kind() {
        std::io::ErrorKind::NotFound => FileError::NotFound(path.to_path_buf()),
        std::io::ErrorKind::PermissionDenied => FileError::PermissionDenied(path.to_path_buf()),
        _ => FileError::Other(err.to_string()),
    }
}

fn collect_extensions(request: &PickRequest) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for filter in &request.filters {
        for ext in &filter.extensions {
            let trimmed = ext.trim().trim_start_matches('.');
            if !trimmed.is_empty() && trimmed != "*" && seen.insert(trimmed.to_ascii_lowercase()) {
                out.push(trimmed.to_ascii_lowercase());
            }
        }
    }
    out
}

fn decode_response(resp: IpcResponse, kind: PendingKind, ipc_dir: &Path) -> Picked {
    match resp.status.as_str() {
        "cancelled" => Picked::Cancelled,
        "error" => Picked::Failed(resp.error.unwrap_or_else(|| "Android storage action failed".into())),
        "ok" if kind.save => {
            if let Some(local) = resp.local_path.filter(|p| !p.is_empty()) {
                return Picked::Paths(vec![PathBuf::from(local)]);
            }
            let name = resp.file_name.unwrap_or_else(|| "Document.docx".into());
            if kind.save_as {
                Picked::Paths(vec![PathBuf::from(name)])
            } else {
                Picked::Downloaded(name)
            }
        }
        "ok" => {
            if let Some(local) = resp.local_path.filter(|p| !p.is_empty()) {
                return Picked::Paths(vec![PathBuf::from(local)]);
            }
            let mut contents = Vec::with_capacity(resp.files.len());
            for entry in resp.files {
                let staged = Path::new(&entry.path);
                if !staged.starts_with(ipc_dir) {
                    return Picked::Failed("staged SAF file escaped ipc directory".into());
                }
                match read_bounded(staged, MAX_STAGED_BYTES) {
                    Ok(bytes) => contents.push((entry.name, bytes)),
                    Err(err) => return Picked::Failed(err),
                }
            }
            if contents.is_empty() { Picked::Cancelled } else { Picked::Contents(contents) }
        }
        other => Picked::Failed(format!("unknown SAF response status `{other}`")),
    }
}

/// Reads `path` up to `limit` bytes, rejecting directories, special files, and oversized files.
pub fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > limit {
        return Err(format!("{} exceeds the {} MiB limit", path.display(), limit >> 20));
    }
    let file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::with_capacity(meta.len() as usize);
    file.take(limit + 1).read_to_end(&mut out).map_err(|e| format!("{}: {e}", path.display()))?;
    if out.len() as u64 > limit {
        return Err(format!("{} exceeds the {} MiB limit", path.display(), limit >> 20));
    }
    Ok(out)
}

/// Writes `bytes` to `path` via a sibling `.tmp` file and atomic rename.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_pick_round_trips_staged_bytes_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let ipc = dir.path().join("ipc");
        let docs = dir.path().join("docs");
        let files = AndroidFiles::new(ipc.clone(), docs, Wake::none());

        let id = files.pick(PickRequest::open("document").filter("Word", &["docx", "DOCX", "*"]));
        assert!(files.pick_pending());
        let req_raw = fs::read_to_string(ipc.join(format!("req_{}.json", id.0))).unwrap();
        assert!(req_raw.contains("\"kind\":\"open\""));
        assert!(req_raw.contains("\"docx\""));

        let stage_dir = ipc.join(format!("res_{}", id.0));
        fs::create_dir_all(&stage_dir).unwrap();
        let staged = stage_dir.join("letter.docx");
        fs::write(&staged, b"PK\x03\x04hello").unwrap();

        let res_json = serde_json::json!({
            "status": "ok",
            "files": [{"name": "letter.docx", "path": staged.to_string_lossy()}]
        });
        atomic_write(&ipc.join(format!("res_{}.json", id.0)), res_json.to_string().as_bytes()).unwrap();

        let answer = files.take_answer(id).unwrap();
        match answer {
            Picked::Contents(items) => assert_eq!(items, vec![("letter.docx".into(), b"PK\x03\x04hello".to_vec())]),
            other => panic!("unexpected answer: {other:?}"),
        }
        assert!(!files.pick_pending());
        assert!(!ipc.join(format!("req_{}.json", id.0)).exists());
        assert!(!stage_dir.exists());
    }

    #[test]
    fn save_tracks_save_as_vs_overwrite_contract() {
        let dir = tempfile::tempdir().unwrap();
        let ipc = dir.path().join("ipc");
        let docs = dir.path().join("docs");
        let files = AndroidFiles::new(ipc.clone(), docs, Wake::none());

        let id1 = files.save(PickRequest::save("document").file_name("note.docx").save_as(true), b"doc-1".to_vec());
        atomic_write(
            &ipc.join(format!("res_{}.json", id1.0)),
            br#"{"status":"ok","fileName":"note.docx"}"#,
        )
        .unwrap();
        assert_eq!(files.take_answer(id1), Some(Picked::Paths(vec![PathBuf::from("note.docx")])));

        let id2 = files.save(PickRequest::save("document").file_name("note.docx").save_as(false), b"doc-2".to_vec());
        atomic_write(
            &ipc.join(format!("res_{}.json", id2.0)),
            br#"{"status":"ok","fileName":"note.docx"}"#,
        )
        .unwrap();
        assert_eq!(files.take_answer(id2), Some(Picked::Downloaded("note.docx".into())));
    }

    #[test]
    fn rejects_staged_paths_outside_ipc_dir() {
        let dir = tempfile::tempdir().unwrap();
        let ipc = dir.path().join("ipc");
        let outside = dir.path().join("secret.txt");
        fs::write(&outside, b"secret").unwrap();
        let files = AndroidFiles::new(ipc.clone(), dir.path().join("docs"), Wake::none());

        let id = files.pick(PickRequest::open("document"));
        let res_json = serde_json::json!({
            "status": "ok",
            "files": [{"name": "secret.txt", "path": outside.to_string_lossy()}]
        });
        atomic_write(&ipc.join(format!("res_{}.json", id.0)), res_json.to_string().as_bytes()).unwrap();
        assert!(matches!(files.take_answer(id), Some(Picked::Failed(_))));
    }
}
