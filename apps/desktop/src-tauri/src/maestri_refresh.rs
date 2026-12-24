//! Explicit presentation refresh. This path executes only the read-only Maestri collector:
//! no tmux probe/list/attach/rename command and no shared-registry writes.
use std::{
    collections::BTreeMap,
    io::Read,
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use serde::Serialize;
use tauri::{AppHandle, Manager};
use crate::{session_store::SessionMeta, validation};

const HOST_CAP: usize = 16;
const OUTPUT_CAP: usize = 192 * 1024;
const ERROR_CAP: usize = 8 * 1024;
static RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TitlePatch {
    pub id: String,
    pub previous_title: Option<String>,
    pub title: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshReport {
    pub updated: Vec<TitlePatch>,
    pub unchanged: usize,
    pub unmatched: usize,
    pub skipped: usize,
    pub failed_hosts: usize,
}

struct RefreshGuard;
impl Drop for RefreshGuard {
    fn drop(&mut self) { RUNNING.store(false, Ordering::Release); }
}

fn eligible(meta: &SessionMeta) -> bool {
    let Some(uuid) = meta.session.strip_prefix("maestri-") else { return false };
    let compact = uuid.replace('-', "");
    !meta.archived && meta.socket_name.as_deref() == Some("default")
        && matches!(meta.transport.as_str(), "local" | "ssh")
        && compact.len() == 32 && compact.bytes().all(|byte| byte.is_ascii_hexdigit())
        && (uuid.len() == 32 || (uuid.len() == 36
            && [8, 13, 18, 23].iter().all(|&i| uuid.as_bytes()[i] == b'-')))
}

fn same_snapshot(current: &SessionMeta, snapshot: &SessionMeta) -> bool {
    eligible(current) && current.id == snapshot.id && current.host == snapshot.host
        && current.transport == snapshot.transport && current.session == snapshot.session
        && current.socket_name == snapshot.socket_name && current.tmux_created_at == snapshot.tmux_created_at
        && current.detached == snapshot.detached && current.mode == snapshot.mode
        && current.title == snapshot.title
}

fn metadata_command(transport: &str, host: &str) -> Result<Command, String> {
    let script = buoy_core::maestri_metadata_script();
    let mut command = if transport == "local" {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &script]);
        command
    } else {
        let target = validation::parse_host(host).map_err(|_| "Invalid metadata host.")?;
        let mut command = Command::new("ssh");
        if let Some(port) = target.port { command.args(["-p", &port.to_string()]); }
        command.args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8",
            "-o", "ServerAliveInterval=3", "-o", "ServerAliveCountMax=2"]);
        let host = target.user.map(|user| format!("{user}@{}", target.host)).unwrap_or(target.host);
        command.args(["--", &host, &format!("echo {} | base64 -d | /bin/sh",
            validation::base64_encode(script.as_bytes()))]);
        command
    };
    command.env("PATH", crate::augmented_path());
    Ok(command)
}

fn stop(child: &mut std::process::Child) {
    #[cfg(unix)]
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL); }
    let _ = child.kill();
}

/// Kill only this command's freshly created process group on timeout/oversized output. Stdout is
/// capped at `cap` bytes; stderr keeps its first few KB (the rest is drained so the child never
/// blocks on a full pipe). `what` names the operation in error text.
pub(crate) fn bounded_run(mut command: Command, timeout: Duration, cap: usize, what: &str) -> Result<Output, String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().map_err(|_| format!("Could not start {what}."))?;
    let stdout = child.stdout.take().ok_or_else(|| format!("{what} output unavailable."))?;
    let mut stderr = child.stderr.take().ok_or_else(|| format!("{what} output unavailable."))?;
    let oversized = std::sync::Arc::new(AtomicBool::new(false));
    let flag = oversized.clone();
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.take((cap + 1) as u64).read_to_end(&mut bytes);
        if bytes.len() > cap { flag.store(true, Ordering::Release); }
        result.map(|_| bytes)
    });
    let err_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut stderr).take(ERROR_CAP as u64).read_to_end(&mut bytes);
        let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        bytes
    });
    let start = Instant::now();
    let status = loop {
        if oversized.load(Ordering::Acquire) || start.elapsed() >= timeout {
            stop(&mut child);
            let _ = child.wait();
            let _ = reader.join();
            let _ = err_reader.join();
            return Err(format!("{what} exceeded its time or output limit."));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(_) => {
                stop(&mut child);
                let _ = child.wait();
                let _ = reader.join();
                let _ = err_reader.join();
                return Err(format!("{what} failed."));
            }
        }
    };
    // A shell can exit while a child still owns stdout: the deadline covers pipe draining too.
    while !(reader.is_finished() && err_reader.is_finished()) {
        if start.elapsed() >= timeout {
            stop(&mut child);
            let _ = reader.join();
            let _ = err_reader.join();
            return Err(format!("{what} timed out."));
        }
        thread::sleep(Duration::from_millis(20));
    }
    let stdout = reader.join().map_err(|_| format!("{what} reader failed."))?
        .map_err(|_| format!("Could not read {what}."))?;
    let stderr = err_reader.join().unwrap_or_default();
    if stdout.len() > cap { return Err(format!("{what} failed.")); }
    Ok(Output { status, stdout, stderr })
}

fn bounded_output(command: Command, timeout: Duration) -> Result<Vec<u8>, String> {
    let output = bounded_run(command, timeout, OUTPUT_CAP, "Metadata lookup")?;
    if !output.status.success() { return Err("Metadata lookup failed.".into()); }
    Ok(output.stdout)
}

type LabelsByHost = BTreeMap<(String, String), buoy_core::MaestriLabels>;

fn apply_titles(
    current: &mut [SessionMeta], snapshot: &[SessionMeta], labels: &LabelsByHost,
    report: &mut RefreshReport,
) {
    for original in snapshot.iter().filter(|meta| eligible(meta)) {
        let Some(host_labels) = labels.get(&(original.transport.clone(), original.host.clone())) else { continue };
        let Some(title) = buoy_core::maestri_session_title(host_labels, "default", &original.session) else {
            report.unmatched += 1;
            continue;
        };
        let Some(saved) = current.iter_mut().find(|saved| same_snapshot(saved, original)) else {
            report.skipped += 1;
            continue;
        };
        if saved.title.as_deref() == Some(&title) { report.unchanged += 1; continue; }
        report.updated.push(TitlePatch {
            id: saved.id.clone(), previous_title: saved.title.clone(), title: title.clone(),
        });
        saved.title = Some(title);
    }
}

#[tauri::command]
pub async fn refresh_maestri_metadata(app: AppHandle) -> Result<RefreshReport, String> {
    if RUNNING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return Err("A Maestri metadata refresh is already running.".into());
    }
    let guard = RefreshGuard;
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        let state = app.state::<crate::AppState>();
        let snapshot = state.store.load();
        let mut hosts = BTreeMap::new();
        for meta in snapshot.iter().filter(|meta| eligible(meta)) {
            hosts.insert((meta.transport.clone(), meta.host.clone()), ());
        }
        let mut labels = LabelsByHost::new();
        let mut report = RefreshReport::default();
        let started = Instant::now();
        for (index, ((transport, host), ())) in hosts.into_iter().enumerate() {
            let remaining = Duration::from_secs(30).saturating_sub(started.elapsed());
            if index >= HOST_CAP || remaining.is_zero() { report.failed_hosts += 1; continue; }
            match metadata_command(&transport, &host)
                .and_then(|command| bounded_output(command, remaining.min(Duration::from_secs(15)))) {
                Ok(bytes) => { labels.insert((transport, host), buoy_core::parse_maestri_metadata(&bytes)); }
                Err(_) => report.failed_hosts += 1,
            }
        }
        // Existing lifecycle commands take one per-session lock. Stable ordering prevents cycles.
        let mut ids: Vec<_> = snapshot.iter().filter(|meta| eligible(meta)).map(|meta| &meta.id).collect();
        ids.sort(); ids.dedup();
        let locks: Vec<_> = ids.iter().map(|id| state.lifecycle_lock(id)).collect();
        let _guards: Vec<_> = locks.iter().map(|lock| lock.lock().unwrap()).collect();
        state.store.try_update(|current| apply_titles(current, &snapshot, &labels, &mut report))?;
        let mut running = state.sessions.lock().unwrap();
        for patch in &report.updated {
            if let Some(session) = running.get_mut(&patch.id) {
                if snapshot.iter().any(|original| original.id == patch.id && same_snapshot(&session.meta, original)) {
                    session.meta.title = Some(patch.title.clone());
                }
            }
        }
        Ok(report)
    }).await.map_err(|_| "Metadata refresh task failed.".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    fn demo() -> SessionMeta {
        serde_json::from_value(serde_json::json!({
            "id":"demo", "host":"", "transport":"local", "mode":"control",
            "session":"maestri-aaaaaaaa111122223333bbbbbbbbbbbb", "socketName":"default",
            "title":"Demo / Old / demo_shell", "color":"#89b4fa", "attachOk":true,
            "lastTab":"@2", "tabOrder":["@2","@1"], "tmuxCreatedAt":42
        })).unwrap()
    }
    fn labels() -> LabelsByHost {
        let data = serde_json::json!({"version":1, "terminals":[{
            "id":"aaaaaaaa111122223333bbbbbbbbbbbb", "workspace":"Demo", "floor":"New", "name":"demo_shell"
        }]});
        let frame = format!("BUOY_MAESTRI\t{}\n", validation::base64_encode(&serde_json::to_vec(&data).unwrap()));
        [((String::from("local"), String::new()), buoy_core::parse_maestri_metadata(frame.as_bytes()))].into()
    }
    #[test]
    fn replaces_title_only_and_is_repeatable() {
        let old = demo();
        let mut current = vec![old.clone()];
        let mut report = RefreshReport::default();
        apply_titles(&mut current, &[old.clone()], &labels(), &mut report);
        let mut expected = old;
        expected.title = Some("Demo / New / demo_shell".into());
        assert_eq!(current, vec![expected]);
        assert_eq!(report.updated.len(), 1);
        let snapshot = current.clone();
        let mut second = RefreshReport::default();
        apply_titles(&mut current, &snapshot, &labels(), &mut second);
        assert!(second.updated.is_empty());
        assert_eq!(second.unchanged, 1);
    }
    #[test]
    fn missing_labels_wrong_hosts_and_ineligible_rows_do_not_clear_titles() {
        let old = demo();
        for field in ["archived", "socketName", "session", "transport"] {
            let mut json = serde_json::to_value(&old).unwrap();
            json[field] = if field == "archived" { serde_json::json!(true) } else { serde_json::json!("other") };
            let changed: SessionMeta = serde_json::from_value(json).unwrap();
            let mut current = vec![changed.clone()];
            apply_titles(&mut current, &[changed.clone()], &labels(), &mut RefreshReport::default());
            assert_eq!(current, vec![changed]);
        }
        let mut current = vec![old.clone()];
        apply_titles(&mut current, &[old.clone()], &LabelsByHost::new(), &mut RefreshReport::default());
        assert_eq!(current, vec![old.clone()]);
        let empty = [((String::from("local"), String::new()), buoy_core::MaestriLabels::default())].into();
        let mut report = RefreshReport::default();
        apply_titles(&mut current, &[old.clone()], &empty, &mut report);
        assert_eq!(report.unmatched, 1);
        assert_eq!(current, vec![old]);
    }
    #[test]
    fn labels_are_scoped_by_transport_and_host_with_partial_failures() {
        let local = demo();
        let mut remote = local.clone();
        remote.id = "remote-demo".into();
        remote.transport = "ssh".into();
        remote.host = "demo@example.test".into();
        let snapshot = vec![local.clone(), remote.clone()];
        let mut current = snapshot.clone();
        let mut report = RefreshReport { failed_hosts: 1, ..RefreshReport::default() };
        apply_titles(&mut current, &snapshot, &labels(), &mut report);
        assert_eq!(report.updated.len(), 1);
        assert_eq!(current[1], remote);
        let mut host_labels = labels();
        let parsed = host_labels.remove(&("local".into(), "".into())).unwrap();
        host_labels.insert(("ssh".into(), remote.host.clone()), parsed);
        let mut current = snapshot.clone();
        let mut report = RefreshReport::default();
        apply_titles(&mut current, &snapshot, &host_labels, &mut report);
        assert_eq!(report.updated[0].id, remote.id);
        assert_eq!(current[0], local);
    }
    #[test]
    fn concurrent_title_identity_or_lifecycle_change_is_skipped() {
        let old = demo();
        for field in ["title", "session", "host", "socketName", "archived", "detached", "tmuxCreatedAt"] {
            let mut json = serde_json::to_value(&old).unwrap();
            json[field] = match field {
                "archived" | "detached" => serde_json::json!(true),
                "tmuxCreatedAt" => serde_json::json!(99),
                _ => serde_json::json!("changed"),
            };
            let changed: SessionMeta = serde_json::from_value(json).unwrap();
            let mut current = vec![changed.clone()];
            let mut report = RefreshReport::default();
            apply_titles(&mut current, &[old.clone()], &labels(), &mut report);
            assert_eq!(current, vec![changed], "{field}");
            assert_eq!(report.skipped, 1, "{field}");
        }
    }
    #[test]
    fn persistence_round_trip_and_write_failure_are_reported() {
        let root = std::env::temp_dir().join(format!("buoy-refresh-store-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("sessions.json");
        let store = crate::session_store::SessionStore::new(path.clone());
        store.save(&[demo()]);
        let old = store.load();
        let mut report = RefreshReport::default();
        store.try_update(|current| apply_titles(current, &old, &labels(), &mut report)).unwrap();
        assert_eq!(store.load()[0].title.as_deref(), Some("Demo / New / demo_shell"));
        let before = std::fs::read(&path).unwrap();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(store.try_update(|current| current[0].title = Some("Not persisted".into())).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn bounded_collector_rejects_timeout_and_oversized_output() {
        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "sleep 10"]);
        let start = Instant::now();
        assert!(bounded_output(slow, Duration::from_millis(80)).is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
        let mut large = Command::new("python3");
        large.args(["-I", "-c", "import sys; sys.stdout.write('x' * 300000)"]);
        assert!(bounded_output(large, Duration::from_secs(3)).is_err());
        let mut normal = Command::new("/bin/sh");
        normal.args(["-c", "printf demo"]);
        assert_eq!(bounded_output(normal, Duration::from_secs(2)).unwrap(), b"demo");
    }
    #[test]
    fn command_is_metadata_only_and_rejects_shell_hosts() {
        let command = metadata_command("local", "").unwrap();
        let args: Vec<_> = command.get_args().map(|arg| arg.to_string_lossy()).collect();
        assert!(!args.join(" ").contains("list-sessions"));
        assert!(!args.join(" ").contains("attach-session"));
        assert!(metadata_command("ssh", "-oProxyCommand=bad").is_err());
        let command = metadata_command("ssh", "demo@example.test:2222").unwrap();
        let args: Vec<_> = command.get_args().map(|arg| arg.to_string_lossy()).collect();
        assert!(args.iter().any(|arg| arg == "BatchMode=yes"));
        assert!(args.iter().any(|arg| arg == "2222"));
    }
    #[test]
    fn real_collector_reads_fictional_floor_metadata_without_changing_workspace() {
        let root = std::env::temp_dir().join(format!("buoy-refresh-collector-{}-{}",
            std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let folder = root.join(".maestri/workspaces/10000000-0000-0000-0000-000000000001");
        std::fs::create_dir_all(&folder).unwrap();
        let workspace = folder.join("workspace.json");
        let document = serde_json::json!({"schemaVersion":2,"type":"workspace","payload":{
            "name":"Demo","nodes":[],"floors":[{"name":"New","nodes":[{
                "id":"aaaaaaaa111122223333bbbbbbbbbbbb","content":{"terminal":{"_0":{
                    "id":"aaaaaaaa111122223333bbbbbbbbbbbb","name":"demo_shell","prompt":"DO_NOT_EXPORT_DEMO"
                }}}
            }]}]
        }});
        let before = serde_json::to_vec(&document).unwrap();
        std::fs::write(&workspace, &before).unwrap();
        let mut command = metadata_command("local", "").unwrap();
        command.env("HOME", &root);
        let output = bounded_output(command, Duration::from_secs(5)).unwrap();
        let labels = [(("local".into(), "".into()), buoy_core::parse_maestri_metadata(&output))].into();
        let mut current = vec![demo()];
        let snapshot = current.clone();
        let mut report = RefreshReport::default();
        apply_titles(&mut current, &snapshot, &labels, &mut report);
        assert_eq!(report.updated[0].title, "Demo / New / demo_shell");
        assert_eq!(std::fs::read(&workspace).unwrap(), before);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        let encoded = std::str::from_utf8(&output).unwrap().trim().strip_prefix("BUOY_MAESTRI\t").unwrap();
        let decoded = validation::base64_decode(encoded).unwrap();
        assert!(!String::from_utf8(decoded).unwrap().contains("DO_NOT_EXPORT_DEMO"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
