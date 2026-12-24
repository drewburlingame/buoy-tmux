//! Discover sessions on the ordinary tmux server plus Buoy's client-neutral private sockets, and
//! rebuild a saved window recipe when a server disappeared after a host reboot. All remote scripts
//! are base64-wrapped; renderer values never become shell syntax.

use std::process::{Command, Output};

use serde::Serialize;

use buoy_core::{RemoteLifecycleState, RemoteRecoveryTab, RemoteSessionRecord};

use crate::probe::{self, ProbeResult};
use crate::session_store::RecoveryWindow;
use crate::transport::Transport;
use crate::validation::{self, base64_encode, parse_host, validate_session};

const LIST_FORMAT: &str =
    "#{session_name}\t#{session_windows}\t#{session_attached}\t#{session_created}";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredSession {
    pub socket_name: String,
    pub name: String,
    pub windows: u32,
    pub attached: u32,
    pub created: u64,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovery_tabs: Vec<RemoteRecoveryTab>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryResult {
    pub tmux_path: String,
    pub tmux_version: Option<(u32, u32)>,
    pub sessions: Vec<DiscoveredSession>,
    #[serde(skip)]
    pub sockets: SocketListing,
    /// Sessions on scanned sockets left out because their names fail validation (never imported).
    pub skipped_names: usize,
    /// Sockets of other tmux servers (not `default`, not Buoy's own): not scanned.
    pub skipped_sockets: usize,
}

/// What the discovery script could actually list. Absence is only meaningful where the host was
/// listed: an unreadable socket directory or a failing `list-sessions` looks like "no sessions".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SocketListing {
    /// The tmux socket directory was readable, so a socket with no file there is really gone.
    pub dir_ok: bool,
    /// Sockets whose `list-sessions` failed: their sessions are unknown, not absent.
    pub failed: std::collections::BTreeSet<String>,
    /// Sockets in the directory that are neither `default` nor Buoy's own, so were not listed.
    pub skipped_sockets: usize,
}

impl SocketListing {
    /// Was `socket` listed well enough to conclude that a session on it no longer exists?
    pub fn listed(&self, socket: &str) -> bool {
        self.dir_ok && !self.failed.contains(socket)
    }
}

/// Read the status lines `discovery_script` prints next to the session rows.
fn parse_socket_status(stdout: &[u8]) -> SocketListing {
    let mut listing = SocketListing::default();
    for line in String::from_utf8_lossy(stdout).lines() {
        let fields: Vec<_> = line.split('\t').collect();
        match fields.as_slice() {
            ["BUOY_SOCKET_DIR", "ok"] => listing.dir_ok = true,
            ["BUOY_SOCKET_SKIPPED"] => listing.skipped_sockets += 1,
            ["BUOY_SOCKET", socket, "fail"] if buoy_core::validate_socket_name(socket).is_ok() => {
                listing.failed.insert((*socket).into());
            }
            _ => {}
        }
    }
    listing
}

/// Sessions whose row is well formed but whose name fails validation: they are not importable.
fn count_skipped_sessions(stdout: &[u8]) -> usize {
    String::from_utf8_lossy(stdout).lines().filter(|line| {
        let fields: Vec<_> = line.splitn(5, '\t').collect();
        fields.len() == 5 && fields[2..].iter().all(|field| field.parse::<u64>().is_ok())
            && (buoy_core::validate_socket_name(fields[0]).is_err() || validate_session(fields[1]).is_err())
    }).count()
}

/// The sync/import discovery run is bounded as a whole: a stalled ssh must not hold the sync guard.
const DISCOVERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const DISCOVERY_CAP: usize = 4 * 1024 * 1024;

fn bounded_discovery(command: Command, timeout: std::time::Duration) -> Result<Output, String> {
    crate::maestri_refresh::bounded_run(command, timeout, DISCOVERY_CAP, "Server discovery")
}

fn bounded_run_for(command: Command, timeout: std::time::Duration, what: &str) -> Result<Output, String> {
    crate::maestri_refresh::bounded_run(command, timeout, DISCOVERY_CAP, what)
}

fn ssh_target(raw_host: &str) -> Result<(Vec<String>, String), String> {
    let parts = parse_host(raw_host).map_err(|e| e.to_string())?;
    let mut args = Vec::new();
    if let Some(port) = parts.port {
        args.extend(["-p".into(), port.to_string()]);
    }
    args.extend([
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=8".into(),
        "--".into(),
    ]);
    let target = match parts.user {
        Some(user) => format!("{user}@{}", parts.host),
        None => parts.host,
    };
    Ok((args, target))
}

fn remote_command(raw_host: &str, script: &str) -> Result<Command, String> {
    let (mut args, target) = ssh_target(raw_host)?;
    args.push(target);
    args.push(format!(
        "echo {} | base64 -d | /bin/sh",
        base64_encode(script.as_bytes())
    ));
    let mut command = Command::new("ssh");
    command.args(&args).env("PATH", crate::augmented_path());
    Ok(command)
}

fn remote_output(raw_host: &str, script: &str) -> Result<Output, String> {
    remote_command(raw_host, script)?.output().map_err(|e| format!("could not run ssh: {e}"))
}

fn local_command(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]).env("PATH", crate::augmented_path());
    command
}

fn local_output(script: &str) -> Result<Output, String> {
    local_command(script).output().map_err(|e| format!("could not inspect tmux sockets: {e}"))
}

fn discovery_script(tmux_path: &str) -> String {
    // Only `default` and Buoy's own sockets (the exact shapes of buoy_core::BUOY_SOCKET_ERE; the
    // legacy `buoy-mobile-` form is for older Mobile builds) are listed. Every other socket is an
    // independent tmux server: counted as skipped, never listed or attached.
    format!(
        "buoy_root=${{TMUX_TMPDIR:-/tmp}}; buoy_dir=\"$buoy_root/tmux-$(id -u)\"; \
         if [ -d \"$buoy_dir\" ] && [ -r \"$buoy_dir\" ] && [ -x \"$buoy_dir\" ]; then \
           printf 'BUOY_SOCKET_DIR\\tok\\n'; \
           for buoy_path in \"$buoy_dir\"/* \"$buoy_dir\"/.[!.]*; do \
             [ -S \"$buoy_path\" ] || continue; buoy_socket=${{buoy_path##*/}}; \
             case \"$buoy_socket\" in \
               *[!A-Za-z0-9_-]*) printf 'BUOY_SOCKET_SKIPPED\\n'; continue ;; \
               default) ;; \
               *) printf '%s\\n' \"$buoy_socket\" | grep -Eq '{socket_ere}' \
                    || {{ printf 'BUOY_SOCKET_SKIPPED\\n'; continue; }} ;; \
             esac; \
             if buoy_out=$({tmux_path} -S \"$buoy_path\" list-sessions -F \"$buoy_socket\t{LIST_FORMAT}\" 2>/dev/null); then \
               [ -z \"$buoy_out\" ] || printf '%s\\n' \"$buoy_out\"; \
               printf 'BUOY_SOCKET\\t%s\\tok\\n' \"$buoy_socket\"; \
             else printf 'BUOY_SOCKET\\t%s\\tfail\\n' \"$buoy_socket\"; fi; \
           done; \
         else printf 'BUOY_SOCKET_DIR\\tabsent\\n'; fi; {}{}",
        buoy_core::remote_state_list_script(),
        buoy_core::maestri_metadata_script(),
        socket_ere = buoy_core::BUOY_SOCKET_ERE,
    )
}

fn parse_sessions(stdout: &[u8]) -> Vec<DiscoveredSession> {
    let text = String::from_utf8_lossy(stdout);
    let mut sessions = Vec::new();
    for line in text.lines() {
        let mut fields = line.splitn(5, '\t');
        let Some(socket_name) = fields.next() else {
            continue;
        };
        if buoy_core::validate_socket_name(socket_name).is_err() {
            continue;
        }
        let Some(name) = fields.next() else { continue };
        // Imported names flow through the same remote bootstrap as created names. Keep only the
        // narrow, injection-safe subset Buoy already supports and ignore exotic tmux names.
        if validate_session(name).is_err() {
            continue;
        }
        let Some(windows) = fields.next().and_then(|v| v.parse().ok()) else {
            continue;
        };
        let Some(attached) = fields.next().and_then(|v| v.parse().ok()) else {
            continue;
        };
        let Some(created) = fields.next().and_then(|v| v.parse().ok()) else {
            continue;
        };
        sessions.push(DiscoveredSession {
            socket_name: socket_name.into(),
            name: name.into(),
            windows,
            attached,
            created,
            state: "active",
            title: None,
            recovery_tabs: vec![],
        });
    }
    sessions.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.name.cmp(&b.name)));
    sessions
}

fn merge_remote_records(sessions: &mut Vec<DiscoveredSession>, records: Vec<RemoteSessionRecord>) {
    let mut newest = std::collections::BTreeMap::new();
    for record in records {
        let key = (record.identity.socket_name.clone(), record.identity.session.clone());
        if newest
            .get(&key)
            .map_or(true, |old: &RemoteSessionRecord| old.revision <= record.revision)
        {
            newest.insert(key, record);
        }
    }
    for session in sessions.iter_mut() {
        let key = (session.socket_name.clone(), session.name.clone());
        let Some(record) = newest.remove(&key) else { continue };
        let same_instance = record.identity.tmux_created_at
            .map_or(true, |created| created == session.created);
        if same_instance && record.lifecycle.state != RemoteLifecycleState::Deleted {
            session.title = Some(record.display.title);
        }
    }
    for (_, record) in newest {
        if record.lifecycle.state != RemoteLifecycleState::Closed || record.recovery.tabs.is_empty() {
            continue;
        }
        sessions.push(DiscoveredSession {
            socket_name: record.identity.socket_name,
            name: record.identity.session,
            windows: record.recovery.tabs.len() as u32,
            attached: 0,
            created: record.identity.tmux_created_at.unwrap_or(0),
            state: "closed",
            title: Some(record.display.title),
            recovery_tabs: record.recovery.tabs,
        });
    }
    sessions.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.name.cmp(&b.name)));
}

/// True for exactly the sockets `discovery_script` lists: `default` and Buoy's own sockets.
pub fn is_scanned_socket(name: &str) -> bool {
    name == "default" || buoy_core::is_buoy_socket(name)
}

pub fn discover(transport: Transport, host: &str) -> Result<DiscoveryResult, String> {
    discover_with_labels(transport, host).map(|(result, _)| result)
}

/// Like `discover`, also returning the Maestri listing so a sync can tell "not in Maestri" apart
/// from "listing unavailable".
pub fn discover_with_labels(
    transport: Transport,
    host: &str,
) -> Result<(DiscoveryResult, buoy_core::MaestriLabels), String> {
    let ProbeResult {
        tmux_path,
        version,
        probed,
    } = match transport {
        Transport::Local => probe::probe_local_tmux(),
        // A silent peer is dropped after ~6 s instead of stalling the probe step; the script run
        // below has its own hard deadline.
        Transport::Ssh => probe::probe_tmux(host, &[
            "-o".into(), "ServerAliveInterval=3".into(), "-o".into(), "ServerAliveCountMax=2".into(),
        ]),
    };
    if !probed {
        return Err("tmux was not found on this host".into());
    }

    let script = discovery_script(&tmux_path);
    let output = bounded_discovery(match transport {
        Transport::Local => local_command(&script),
        Transport::Ssh => remote_command(host, &script)?,
    }, DISCOVERY_TIMEOUT)?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if error.is_empty() {
            "could not list tmux sessions".into()
        } else {
            error
        });
    }
    let mut sessions = parse_sessions(&output.stdout);
    merge_remote_records(
        &mut sessions,
        buoy_core::parse_remote_state_listing(&output.stdout),
    );
    let sockets = parse_socket_status(&output.stdout);
    let skipped_names = count_skipped_sessions(&output.stdout);
    let skipped_sockets = sockets.skipped_sockets;
    let labels = buoy_core::parse_maestri_metadata(&output.stdout);
    merge_maestri_titles(&mut sessions, &labels);
    Ok((
        DiscoveryResult {
            tmux_path,
            tmux_version: version,
            sessions,
            sockets,
            skipped_names,
            skipped_sockets,
        },
        labels,
    ))
}

fn merge_maestri_titles(sessions: &mut [DiscoveredSession], labels: &buoy_core::MaestriLabels) {
    for session in sessions {
        if session.state == "active" && session.title.is_none() {
            session.title = buoy_core::maestri_session_title(labels, &session.socket_name, &session.name);
        }
    }
}

pub fn write_remote_record(
    transport: Transport,
    host: &str,
    record: &RemoteSessionRecord,
) -> Result<(), String> {
    let script = buoy_core::remote_state_write_script(record)?;
    let output = match transport {
        Transport::Local => local_output(&script)?,
        Transport::Ssh => remote_output(host, &script)?,
    };
    if output.status.success() {
        Ok(())
    } else {
        let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if error.is_empty() { "could not update remote Buoy state".into() } else { error })
    }
}

/// Read `#{session_created}` of the session with exactly this name (`=name:`; a bare name would
/// also match a prefix such as `workshop`), retrying `tries` times 0.1 s apart.
fn created_at_script(tmux_path: &str, socket: &str, session: &str, tries: u32) -> String {
    format!(
        "buoy_try=0; while [ \"$buoy_try\" -lt {tries} ]; do \
           buoy_created=$({tmux_path} -L {socket} display-message -p -t '={session}:' '#{{session_created}}' 2>/dev/null) && break; \
           buoy_try=$((buoy_try + 1)); sleep 0.1; \
         done; case \"$buoy_created\" in ''|*[!0-9]*) exit 0 ;; *) printf '%s\\n' \"$buoy_created\" ;; esac"
    )
}

/// What an import from a sync snapshot may attach to: the exact session, as it was listed.
pub fn check_expected_session(found: Option<u64>, expected: Option<u64>) -> Result<(), String> {
    match found {
        Some(created) if expected.map_or(true, |expected| expected == created) => Ok(()),
        _ => Err("session no longer exists".into()),
    }
}

/// One exact-name lookup, no retries: is this session there right now, and when was it created?
pub fn session_created_now(
    transport: Transport,
    host: &str,
    tmux_path: &str,
    socket: &str,
    session: &str,
) -> Result<Option<u64>, String> {
    created_at(transport, host, tmux_path, socket, session, 1)
}

pub fn session_created_at(
    transport: Transport,
    host: &str,
    tmux_path: &str,
    socket: &str,
    session: &str,
) -> Result<Option<u64>, String> {
    created_at(transport, host, tmux_path, socket, session, 20)
}

/// One session lookup is bounded like the discovery: a responsive ssh server with a hanging tmux
/// must not hold a caller (an import under the sync guard) forever.
const LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

fn created_at(
    transport: Transport,
    host: &str,
    tmux_path: &str,
    socket: &str,
    session: &str,
    tries: u32,
) -> Result<Option<u64>, String> {
    created_at_within(transport, host, tmux_path, socket, session, tries, LOOKUP_TIMEOUT)
}

fn created_at_within(
    transport: Transport,
    host: &str,
    tmux_path: &str,
    socket: &str,
    session: &str,
    tries: u32,
    timeout: std::time::Duration,
) -> Result<Option<u64>, String> {
    if !validation::is_safe_tmux_path(tmux_path) {
        return Err("invalid tmux path".into());
    }
    buoy_core::validate_socket_name(socket)?;
    validate_session(session).map_err(|error| error.to_string())?;
    let script = created_at_script(tmux_path, socket, session, tries);
    let output = bounded_run_for(match transport {
        Transport::Local => local_command(&script),
        Transport::Ssh => remote_command(host, &script)?,
    }, timeout, "Session lookup")?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().parse().ok())
}

fn encode_value(value: &str) -> String {
    base64_encode(value.as_bytes())
}

fn recovery_label(window: &RecoveryWindow) -> String {
    if !window.name.is_empty() {
        window.name.clone()
    } else if !window.command.is_empty() {
        window.command.clone()
    } else {
        "shell".into()
    }
}

/// Build a shell program whose only interpolated tokens have already passed narrow validation.
/// Paths/titles travel as base64 data and are decoded into quoted argv values.
pub fn recovery_shell_block(
    tmux_path: &str,
    socket: &str,
    session: &str,
    windows: &[RecoveryWindow],
) -> Result<String, String> {
    if !validation::is_safe_tmux_path(tmux_path) {
        return Err("invalid tmux path".into());
    }
    validate_session(session).map_err(|e| e.to_string())?;
    if socket.is_empty()
        || !socket
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    {
        return Err("invalid tmux socket".into());
    }
    if windows.is_empty() {
        return Err("empty recovery recipe".into());
    }

    let mut script =
        format!("if ! {tmux_path} -L {socket} has-session -t {session} 2>/dev/null; then\n");
    for (index, window) in windows.iter().enumerate() {
        let cwd = encode_value(&window.cwd);
        // -n interprets tmux formats even when passed as a quoted argv value. Escape literal '#'
        // so a manual title such as "work #{pane_current_command}" survives repeated restores.
        let label = encode_value(&recovery_label(window).replace('#', "##"));
        script.push_str(&format!(
            "  buoy_cwd=$(printf '%s' {cwd} | base64 -d) || exit 20\n\
             buoy_name=$(printf '%s' {label} | base64 -d) || exit 21\n\
             [ -d \"$buoy_cwd\" ] && [ -x \"$buoy_cwd\" ] || buoy_cwd=${{HOME:-/}}\n"
        ));
        if index == 0 {
            script.push_str(&format!(
                "  buoy_win=$({tmux_path} -L {socket} new-session -d -P -F '#{{window_id}}' -s {session} -c \"$buoy_cwd\" -n \"$buoy_name\") || exit 22\n"
            ));
        } else {
            script.push_str(&format!(
                "  buoy_win=$({tmux_path} -L {socket} new-window -d -P -F '#{{window_id}}' -t {session} -c \"$buoy_cwd\" -n \"$buoy_name\") || exit 23\n"
            ));
        }
        // -n disables automatic-rename on this window. Keep manual (and legacy) names pinned;
        // explicitly re-enable it only when the saved window followed its running program/title.
        if window.automatic_rename == Some(true) {
            script.push_str(&format!(
                "  {tmux_path} -L {socket} set-window-option -t \"$buoy_win\" automatic-rename on || exit 25\n"
            ));
        }
        if window.active {
            script.push_str("  buoy_active=$buoy_win\n");
        }
    }
    script.push_str(&format!(
        "  [ -n \"$buoy_active\" ] || buoy_active=$({tmux_path} -L {socket} list-windows -t {session} -F '#{{window_id}}' | head -n 1)\n\
           {tmux_path} -L {socket} select-window -t \"$buoy_active\" || exit 24\n\
           printf '%s\\n' BUOY_RESTORED\n\
         fi\n"
    ));
    Ok(script)
}

/// Recreate missing windows before the normal attach. Returns true only when a recipe was applied.
/// An existing tmux session is never changed.
pub fn restore_if_missing(
    transport: Transport,
    host: &str,
    tmux_path: &str,
    socket: &str,
    session: &str,
    windows: &[RecoveryWindow],
) -> Result<bool, String> {
    if windows.is_empty() {
        return Ok(false);
    }
    let script = recovery_shell_block(tmux_path, socket, session, windows)?;
    let output = match transport {
        Transport::Local => Command::new("/bin/sh")
            .args(["-c", &script])
            .env("PATH", crate::augmented_path())
            .output()
            .map_err(|e| format!("could not run recovery: {e}"))?,
        Transport::Ssh => remote_output(host, &script)?,
    };
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if error.is_empty() {
            "tmux recovery failed".into()
        } else {
            error
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line == "BUOY_RESTORED"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scanned_sockets_are_default_and_the_exact_buoy_shapes() {
        for name in ["default", "dtcc3-7-dt-x", "dtcc-x", "dtapp3-7", "dtapp", "buoy-mobile-x"] {
            assert!(is_scanned_socket(name), "{name}");
        }
        // Independent tmux servers are never scanned, valid name or not.
        for name in ["", "bad name", "a.b", "$(id)", "dtapp-team", "dtccX", "dtcc", "other", "Default",
                     "work_1", "dtapp9", &"a".repeat(65)] {
            assert!(!is_scanned_socket(name), "{name}");
        }
    }

    #[test]
    fn unsupported_session_names_are_counted_not_dropped_silently() {
        let out = b"default\tbad.name\t1\t0\t30\ndefault\tok\t1\t0\t1\nBUOY_SOCKET\tdefault\tok\n\
                    BUOY_MAESTRI\tabc\ndefault\tworse name\t2\t1\t9\n";
        assert_eq!(parse_sessions(out).len(), 1);
        assert_eq!(count_skipped_sessions(out), 2);
        assert_eq!(count_skipped_sessions(b"default\tok\t1\t0\t1\n"), 0);
    }

    #[test]
    fn skipped_socket_lines_are_counted() {
        let listing = parse_socket_status(b"BUOY_SOCKET_DIR\tok\nBUOY_SOCKET_SKIPPED\nBUOY_SOCKET_SKIPPED\n");
        assert_eq!(listing.skipped_sockets, 2);
    }

    #[test]
    fn a_stalled_discovery_command_is_killed_at_the_deadline() {
        let mut stalled = Command::new("/bin/sh");
        stalled.args(["-c", "sleep 4"]);
        let start = std::time::Instant::now();
        let result = bounded_discovery(stalled, std::time::Duration::from_millis(100));
        assert!(result.is_err(), "a stalled command must fail");
        assert!(start.elapsed() < std::time::Duration::from_secs(2), "{:?}", start.elapsed());
        let mut quick = Command::new("/bin/sh");
        quick.args(["-c", "printf out; printf err >&2; exit 3"]);
        let output = bounded_discovery(quick, std::time::Duration::from_secs(2)).unwrap();
        assert_eq!((output.stdout.as_slice(), output.stderr.as_slice(), output.status.code()),
            (&b"out"[..], &b"err"[..], Some(3)));
    }

    fn registry_record(
        socket: &str,
        session: &str,
        state: RemoteLifecycleState,
        created: Option<u64>,
    ) -> RemoteSessionRecord {
        RemoteSessionRecord {
            schema_version: buoy_core::REMOTE_STATE_SCHEMA_VERSION,
            revision: 10,
            identity: buoy_core::RemoteSessionIdentity {
                socket_name: socket.into(),
                session: session.into(),
                tmux_created_at: created,
            },
            runtime: buoy_core::RemoteSessionRuntime {
                mode: "control".into(),
                tmux_path: "/usr/bin/tmux".into(),
                tmux_version: Some(vec![3, 7]),
            },
            display: buoy_core::RemoteSessionDisplay { title: format!("Title {session}") },
            lifecycle: buoy_core::RemoteSessionLifecycle { state, updated_at: 10 },
            recovery: buoy_core::RemoteSessionRecovery {
                tabs: vec![RemoteRecoveryTab {
                    window: "@1".into(),
                    title: "shell".into(),
                    cwd: "/tmp".into(),
                    shell: "/bin/zsh".into(),
                    last_command: String::new(),
                }],
            },
        }
    }

    #[test]
    fn parses_and_sorts_discovery_rows() {
        let rows = parse_sessions(
            b"default\told\t1\t0\t10\ndtcc3-7-new\tnew\t3\t2\t20\ndefault\tbad.name\t1\t0\t30\n",
        );
        assert_eq!(
            rows.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["new", "old"]
        );
        assert_eq!(rows[0].windows, 3);
        assert_eq!(rows[0].attached, 2);
        assert_eq!(rows[0].socket_name, "dtcc3-7-new");
    }

    #[test]
    fn socket_status_lines_are_parsed_and_never_mistaken_for_sessions() {
        let out = b"BUOY_SOCKET_DIR\tok\nBUOY_SOCKET\tdefault\tok\ndefault\ta\t1\t0\t10\n\
                    BUOY_SOCKET\tdtapp3-7\tfail\nBUOY_SOCKET\tbad name\tfail\nBUOY_SOCKET\tdtcc1\n";
        let listing = parse_socket_status(out);
        assert!(listing.dir_ok);
        assert_eq!(listing.failed.iter().collect::<Vec<_>>(), ["dtapp3-7"]);
        assert!(listing.listed("default") && listing.listed("dtcc9-gone") && !listing.listed("dtapp3-7"));
        assert_eq!(parse_sessions(out).len(), 1);
        let absent = parse_socket_status(b"BUOY_SOCKET_DIR\tabsent\n");
        assert!(!absent.dir_ok && !absent.listed("default"));
        assert!(!parse_socket_status(b"").listed("default"));
        assert_eq!(parse_sessions(b"BUOY_SOCKET_DIR\tabsent\nBUOY_SOCKET\tdefault\tok\n").len(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn script_reports_failed_sockets_and_a_missing_socket_dir() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("buoy-disc-{}", std::process::id()));
        let dir = root.join(format!("tmux-{}", uid_string()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&dir).unwrap();
        // A fake tmux that fails for one socket and lists one session for the other.
        let fake = root.join("tmux");
        std::fs::write(&fake, "#!/bin/sh\ncase \"$2\" in *dtapp3-7) exit 1 ;; esac\nprintf 'default\\ta\\t1\\t0\\t5\\n'\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["default", "dtapp3-7", "dtcc3-7-x", "custom", "bad.name", "dtapp-team"] {
            std::os::unix::net::UnixListener::bind(dir.join(name)).unwrap();
        }
        let run = |tmpdir: &std::path::Path| {
            let script = discovery_script(fake.to_str().unwrap());
            let output = Command::new("/bin/sh").args(["-c", &script])
                .env("TMUX_TMPDIR", tmpdir).env("HOME", &root).output().unwrap();
            output.stdout
        };
        let stdout = run(&root);
        let listing = parse_socket_status(&stdout);
        assert!(listing.dir_ok && listing.listed("default") && !listing.listed("dtapp3-7"));
        // default and dtcc3-7-x list a session each; dtapp3-7 fails; `custom`, `bad.name` and
        // `dtapp-team` belong to other tmux servers: not listed, only counted.
        assert_eq!(parse_sessions(&stdout).len(), 2);
        assert_eq!(listing.skipped_sockets, 3);
        let none = parse_socket_status(&run(&root.join("nowhere")));
        assert!(!none.dir_ok && !none.listed("default"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    fn uid_string() -> String {
        String::from_utf8(Command::new("id").arg("-u").output().unwrap().stdout).unwrap().trim().into()
    }

    #[test]
    fn discovery_script_filters_with_the_shared_buoy_pattern() {
        let script = discovery_script("/usr/bin/tmux");
        assert!(script.contains(buoy_core::BUOY_SOCKET_ERE));
        assert!(!script.contains("dtcc*"));
    }

    #[test]
    fn an_import_from_a_snapshot_refuses_a_vanished_or_replaced_session() {
        assert!(check_expected_session(Some(100), Some(100)).is_ok());
        assert!(check_expected_session(Some(100), None).is_ok());
        assert_eq!(check_expected_session(None, Some(100)).unwrap_err(), "session no longer exists");
        assert_eq!(check_expected_session(None, None).unwrap_err(), "session no longer exists");
        assert_eq!(check_expected_session(Some(200), Some(100)).unwrap_err(), "session no longer exists");
    }

    #[cfg(unix)]
    #[test]
    fn created_lookup_targets_the_exact_session_name_not_a_prefix() {
        if !Command::new("tmux").arg("-V").output().is_ok_and(|o| o.status.success()) {
            eprintln!("SKIP: tmux unavailable");
            return;
        }
        let root = std::path::PathBuf::from(format!("/tmp/buoy-exact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let tmux = |args: &[&str]| Command::new("tmux").args(args).env("TMUX_TMPDIR", &root).output().unwrap();
        assert!(tmux(&["-L", "exact", "new-session", "-d", "-s", "workshop"]).status.success());
        let run = |name: &str| {
            let script = created_at_script("tmux", "exact", name, 1);
            let out = Command::new("/bin/sh").args(["-c", &script]).env("TMUX_TMPDIR", &root).output().unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        assert!(run("workshop").parse::<u64>().is_ok());
        assert_eq!(run("work"), "", "`work` must not prefix-match `workshop`");
        tmux(&["-L", "exact", "kill-server"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_hanging_session_lookup_is_cut_off_at_the_deadline() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("buoy-lookup-hang-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let fake = root.join("tmux");
        std::fs::write(&fake, "#!/bin/sh\nsleep 5\nprintf 123\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
        let start = std::time::Instant::now();
        let result = created_at_within(Transport::Local, "", fake.to_str().unwrap(), "default", "work", 1,
            std::time::Duration::from_millis(200));
        assert!(result.is_err(), "{result:?}");
        assert!(start.elapsed() < std::time::Duration::from_secs(3), "{:?}", start.elapsed());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn registry_enriches_live_sessions_and_surfaces_closed_recovery() {
        let mut sessions = parse_sessions(b"dtcc3-7-live\tlive\t2\t1\t20\n");
        merge_remote_records(&mut sessions, vec![
            registry_record("dtcc3-7-live", "live", RemoteLifecycleState::Active, Some(20)),
            registry_record("dtcc3-7-closed", "closed", RemoteLifecycleState::Closed, Some(10)),
            registry_record("dtcc3-7-deleted", "deleted", RemoteLifecycleState::Deleted, None),
        ]);
        assert_eq!(sessions.len(), 2);
        let live = sessions.iter().find(|session| session.name == "live").unwrap();
        assert_eq!(live.title.as_deref(), Some("Title live"));
        assert_eq!(live.state, "active");
        let closed = sessions.iter().find(|session| session.name == "closed").unwrap();
        assert_eq!(closed.state, "closed");
        assert_eq!(closed.windows, 1);
        assert_eq!(closed.recovery_tabs[0].cwd, "/tmp");
    }

    #[test]
    fn stale_registry_title_does_not_decorate_a_reused_tmux_name() {
        let mut sessions = parse_sessions(b"default\tlive\t1\t0\t99\n");
        merge_remote_records(&mut sessions, vec![
            registry_record("default", "live", RemoteLifecycleState::Active, Some(20)),
        ]);
        assert_eq!(sessions[0].title, None);
    }

    #[test]
    fn maestri_titles_are_only_a_fallback_and_preserve_discovery_identity() {
        let id = "aaaaaaaa111122223333bbbbbbbbbbbb";
        let name = format!("maestri-{id}");
        let bytes = serde_json::to_vec(&serde_json::json!({
            "version": 1, "terminals": [{
                "id": id, "name": "orch", "workspace": "Project", "floor": "Jira"
            }]
        })).unwrap();
        let listing = format!("BUOY_MAESTRI\t{}\n", base64_encode(&bytes));
        let labels = buoy_core::parse_maestri_metadata(listing.as_bytes());
        let rows = format!(
            "default\t{name}\t1\t2\t42\ndtapp3-7\t{name}\t2\t1\t41\ndefault\tordinary\t1\t0\t40\n"
        );
        let mut sessions = parse_sessions(rows.as_bytes());
        let before = sessions.clone();
        merge_maestri_titles(&mut sessions, &labels);
        let mut expected = before.clone();
        expected[0].title = Some("Project / Jira / orch".into());
        assert_eq!(sessions, expected, "only the matching display title changes");
        sessions[0].title = Some("My Buoy title".into());
        merge_maestri_titles(&mut sessions, &labels);
        assert_eq!(sessions[0].title.as_deref(), Some("My Buoy title"));
        sessions[0].title = None;
        sessions[0].state = "closed";
        merge_maestri_titles(&mut sessions, &labels);
        assert_eq!(sessions[0].title, None, "closed recovery entries are not relabeled");
    }

    #[test]
    fn recovery_script_uses_data_not_shell_syntax() {
        let windows = vec![
            RecoveryWindow {
                name: "shell".into(),
                cwd: "/tmp/a b'$HOME".into(),
                command: "codex".into(),
                active: false,
                automatic_rename: Some(false),
            },
            RecoveryWindow {
                name: "logs".into(),
                cwd: "/var/log".into(),
                command: "zsh".into(),
                active: true,
                automatic_rename: None,
            },
        ];
        let script = recovery_shell_block("/usr/bin/tmux", "default", "work", &windows).unwrap();
        assert!(
            !script.contains("/tmp/a b"),
            "cwd is encoded, never shell syntax"
        );
        assert!(
            script.contains(&encode_value("shell")),
            "saved name takes precedence over the foreground command"
        );
        assert!(script.contains("buoy_active=$buoy_win"));
        assert!(script.contains("select-window -t \"$buoy_active\""));
        assert!(
            script.contains("has-session"),
            "existing sessions are untouched"
        );
    }

    #[test]
    fn local_recovery_rebuilds_tabs_once_and_preserves_cwds() {
        let probe = probe::probe_local_tmux();
        if !probe.probed {
            return;
        }
        let socket = format!("buoy-recovery-test-{}", std::process::id());
        let session = "buoy_recovery_test";
        let _ = Command::new(&probe.tmux_path)
            .args(["-L", &socket, "kill-server"])
            .output();
        let windows = vec![
            RecoveryWindow {
                name: "one".into(),
                cwd: "/tmp".into(),
                command: "codex".into(),
                active: false,
                automatic_rename: Some(false),
            },
            RecoveryWindow {
                name: "two".into(),
                cwd: "/var".into(),
                command: "zsh".into(),
                active: true,
                automatic_rename: None,
            },
        ];
        assert!(
            restore_if_missing(
                Transport::Local,
                "",
                &probe.tmux_path,
                &socket,
                session,
                &windows,
            )
            .unwrap(),
            "a missing server is rebuilt"
        );
        assert!(
            !restore_if_missing(
                Transport::Local,
                "",
                &probe.tmux_path,
                &socket,
                session,
                &windows,
            )
            .unwrap(),
            "a live session is never modified a second time"
        );

        let output = Command::new(&probe.tmux_path)
            .args([
                "-L",
                &socket,
                "list-windows",
                "-t",
                session,
                "-F",
                "#{window_name}\t#{pane_current_path}\t#{window_active}",
            ])
            .output()
            .unwrap();
        let listing = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            listing.lines().count(),
            2,
            "one restored tab per saved window: {listing}"
        );
        assert!(
            listing
                .lines()
                .any(|line| line.starts_with("one\t") && line.ends_with("/tmp\t0")),
            "manual name survives even when a non-shell command was running: {listing}"
        );
        assert!(
            listing
                .lines()
                .any(|line| line.starts_with("two\t") && line.ends_with("/var\t1")),
            "shell tab keeps its prior name/cwd and active state: {listing}"
        );

        let _ = Command::new(&probe.tmux_path)
            .args(["-L", &socket, "kill-server"])
            .output();
    }
}
