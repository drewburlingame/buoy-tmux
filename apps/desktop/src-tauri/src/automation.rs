//! Explicit opt-in control of discovery UI only. No terminal/session operations.
use std::collections::HashMap;
use std::fs::{self, DirBuilder};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{Emitter, Manager};

#[cfg(test)]
#[path = "automation_tests.rs"]
mod tests;

const REQUEST_CAP: usize = 4096;
const RESPONSE_CAP: usize = 256 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const UI_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Local,
    Remote,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Inspect,
    OpenImport,
    SetKind { kind: Kind },
    SetHost { host: String },
    Discover,
}

#[derive(Clone, Serialize)]
pub struct Envelope {
    id: u64,
    request: Request,
}

fn error(message: &str) -> Value {
    json!({"ok": false, "error": message})
}

fn parse_request(bytes: &[u8]) -> Result<Request, &'static str> {
    if bytes.len() > REQUEST_CAP || bytes.last() != Some(&b'\n') {
        return Err("Request must be newline-terminated and at most 4096 bytes");
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "Malformed JSON request")?;
    let object = value.as_object().ok_or("Request must be an object")?;
    let allowed: &[&str] = match object.get("command").and_then(Value::as_str) {
        Some("inspect" | "open_import" | "discover") => &["command"],
        Some("set_kind") => &["command", "kind"],
        Some("set_host") => &["command", "host"],
        _ => return Err("Unsupported automation command"),
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err("Unexpected request field");
    }
    let request: Request =
        serde_json::from_value(value).map_err(|_| "Invalid command arguments")?;
    if let Request::SetHost { host } = &request {
        if host.len() > 255 || (!host.is_empty() && crate::validation::parse_host(host).is_err()) {
            return Err("Invalid SSH host");
        }
    }
    Ok(request)
}

pub struct BridgeState {
    enabled: bool,
    ready: AtomicBool,
    stopped: AtomicBool,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, mpsc::Sender<Value>>>,
}

impl BridgeState {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ready: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
        }
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        for (_, sender) in self.pending.lock().unwrap().drain() {
            let _ = sender.send(error("Automation bridge stopped"));
        }
    }

    fn reply(&self, id: u64, value: Value) -> Result<(), String> {
        if !self.enabled || self.stopped.load(Ordering::SeqCst) {
            return Err("Automation is disabled".into());
        }
        if value.get("ok").and_then(Value::as_bool).is_none()
            || serde_json::to_vec(&value)
                .map_err(|_| "Invalid reply")?
                .len()
                > RESPONSE_CAP
        {
            return Err("Invalid or oversized automation reply".into());
        }
        self.pending
            .lock()
            .unwrap()
            .remove(&id)
            .ok_or("No pending automation request")?
            .send(value)
            .map_err(|_| "Automation request expired".into())
    }

    fn request(&self, request: Request, dispatch: &Dispatcher, timeout: Duration) -> Value {
        if !self.enabled || self.stopped.load(Ordering::SeqCst) {
            return error("Automation is disabled");
        }
        if !self.ready.load(Ordering::SeqCst) {
            return error("Discovery UI is not ready");
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = mpsc::channel();
        {
            let mut pending = self.pending.lock().unwrap();
            if !pending.is_empty() {
                return error("Another automation request is pending");
            }
            pending.insert(id, sender);
        }
        let result = if dispatch(Envelope { id, request }).is_err() {
            error("Could not reach the main discovery UI")
        } else {
            receiver
                .recv_timeout(timeout)
                .unwrap_or_else(|_| error("Discovery UI reply timed out"))
        };
        self.pending.lock().unwrap().remove(&id);
        result
    }
}

type Dispatcher = Arc<dyn Fn(Envelope) -> Result<(), String> + Send + Sync>;

fn check_window(window: &tauri::WebviewWindow, state: &BridgeState) -> Result<(), String> {
    if window.label() != "main" || !state.enabled || state.stopped.load(Ordering::SeqCst) {
        Err("Automation is unavailable for this window".into())
    } else {
        Ok(())
    }
}

#[tauri::command]
pub fn automation_ready(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, Arc<BridgeState>>,
) -> Result<(), String> {
    check_window(&window, &state)?;
    state.ready.store(true, Ordering::SeqCst);
    Ok(())
}

#[tauri::command]
pub fn automation_reply(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, Arc<BridgeState>>,
    id: u64,
    result: Value,
) -> Result<(), String> {
    check_window(&window, &state)?;
    state.reply(id, result)
}

pub fn enabled_for(value: Option<&str>, fixture_build: bool) -> bool {
    value == Some("1") && !fixture_build
}

fn private_directory(path: &Path) -> std::io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.permissions().mode() & 0o777 != 0o700
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Unsafe automation directory",
        ));
    }
    Ok(())
}

fn peer_uid(stream: &UnixStream) -> std::io::Result<u32> {
    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "openbsd"))]
    {
        let (mut uid, mut gid) = (0, 0);
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(uid)
    }
    #[cfg(target_os = "linux")]
    {
        let mut creds: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        if unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut creds as *mut libc::ucred).cast(),
                &mut len,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(creds.uid)
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "linux"
    )))]
    {
        let _ = stream;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Peer UID unavailable",
        ))
    }
}

fn same_user(peer: std::io::Result<u32>) -> bool {
    peer.ok() == Some(unsafe { libc::geteuid() })
}

fn serve(stream: &mut UnixStream, state: &BridgeState, dispatch: &Dispatcher) {
    // BSD/macOS accept() can inherit the listener's nonblocking flag. Timeouts
    // alone do not undo it: a short scheduling gap or large reply would truncate
    // the exchange with WouldBlock. Only the accept loop stays nonblocking.
    if stream
        .set_nonblocking(false)
        .and_then(|_| stream.set_read_timeout(Some(IO_TIMEOUT)))
        .and_then(|_| stream.set_write_timeout(Some(IO_TIMEOUT)))
        .is_err()
    {
        return;
    }
    let response = if !same_user(peer_uid(stream)) {
        error("Peer user is not authorized")
    } else {
        let mut bytes = Vec::new();
        let read = BufReader::new(&mut *stream)
            .take((REQUEST_CAP + 1) as u64)
            .read_until(b'\n', &mut bytes);
        match read {
            Ok(_) => match parse_request(&bytes) {
                Ok(request) => state.request(request, dispatch, UI_TIMEOUT),
                Err(message) => error(message),
            },
            Err(_) => error("Request read timed out or failed"),
        }
    };
    let mut bytes = serde_json::to_vec(&response).unwrap_or_default();
    if bytes.len() > RESPONSE_CAP {
        bytes = serde_json::to_vec(&error("Automation response is too large")).unwrap();
    }
    bytes.push(b'\n');
    let _ = stream.write_all(&bytes);
}

pub struct Server {
    state: Arc<BridgeState>,
    thread: Option<JoinHandle<()>>,
    path: PathBuf,
    identity: (u64, u64),
}

impl Server {
    fn bind(state: Arc<BridgeState>, dispatch: Dispatcher, root: &Path) -> std::io::Result<Self> {
        if !state.enabled {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "Automation disabled",
            ));
        }
        private_directory(root)?;
        let path = root.join(format!("{}.sock", std::process::id()));
        if fs::symlink_metadata(&path).is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "Socket path already exists",
            ));
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let meta = fs::symlink_metadata(&path)?;
        let shared = state.clone();
        let thread = thread::spawn(move || {
            while !shared.stopped.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => serve(&mut stream, &shared, &dispatch),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20))
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            state,
            thread: Some(thread),
            path,
            identity: (meta.dev(), meta.ino()),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.state.stop();
        if let Some(thread) = self.thread.take() {
            if thread.thread().id() != thread::current().id() {
                let _ = thread.join();
            }
        }
        if fs::symlink_metadata(&self.path).is_ok_and(|meta| {
            (meta.dev(), meta.ino()) == self.identity && meta.uid() == unsafe { libc::geteuid() }
        }) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub struct ServerSlot(Mutex<Option<Server>>);

pub fn shutdown(app: &tauri::AppHandle) {
    if let Some(slot) = app.try_state::<ServerSlot>() {
        let server = slot.0.lock().unwrap().take();
        drop(server);
    }
}

pub fn start(app: &tauri::AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let state = app.state::<Arc<BridgeState>>().inner().clone();
    if !state.enabled {
        return Ok(());
    }
    let handle = app.clone();
    let dispatch: Dispatcher = Arc::new(move |request| {
        handle
            .emit_to("main", "buoy:automation-request", request)
            .map_err(|e| e.to_string())
    });
    let root = PathBuf::from(format!("/tmp/buoy-automation-{}", unsafe {
        libc::geteuid()
    }));
    let server = Server::bind(state, dispatch, &root)?;
    eprintln!(
        "Buoy discovery automation socket: {}",
        server.path.display()
    );
    app.manage(ServerSlot(Mutex::new(Some(server))));
    Ok(())
}
