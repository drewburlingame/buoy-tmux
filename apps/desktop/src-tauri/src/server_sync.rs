//! Refresh one tmux host: reconcile its live sessions with the saved rows. Rows are never
//! deleted; a vanished session is only marked missing. Any discovery failure changes nothing.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicBool, Ordering},
};
use buoy_core::{MaestriLabels, MaestriStatus};
use serde::Serialize;
use tauri::{AppHandle, Manager};
use crate::{
    maestri_refresh::TitlePatch,
    session_store::SessionMeta,
    tmux_discovery::{self, DiscoveredSession, SocketListing},
    transport::Transport,
    validation,
};

static RUNNING: AtomicBool = AtomicBool::new(false);

struct SyncGuard;
impl Drop for SyncGuard {
    fn drop(&mut self) { RUNNING.store(false, Ordering::Release); }
}

/// A live session with no saved row, ready for the renderer to import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncAdd {
    pub socket_name: String,
    pub name: String,
    pub created: u64,
    pub windows: u32,
    pub title: String,
    pub maestri_orphan: bool,
}

/// Wanted change to one saved row; `None` means leave that field alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowChange {
    pub id: String,
    pub title: Option<String>,
    pub missing: Option<bool>,
    pub maestri_orphan: Option<bool>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncPlan {
    pub added: Vec<SyncAdd>,
    pub changes: Vec<RowChange>,
    pub unchanged: usize,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub kind: String,
    pub host: String,
    pub tmux_path: String,
    pub tmux_version: Option<(u32, u32)>,
    pub added: Vec<SyncAdd>,
    pub retitled: Vec<TitlePatch>,
    pub missing: Vec<String>,
    pub restored: Vec<String>,
    pub orphaned: Vec<String>,
    pub unchanged: usize,
    pub skipped: usize,
    /// Sockets and sessions left out because their names fail validation.
    pub skipped_names: usize,
    pub maestri_known: bool,
}

fn in_scope(row: &SessionMeta, transport: &str, host: &str) -> bool {
    // Plain-shell rows (mode "local") live on a dtapp socket but have no tmux session to find.
    !row.archived && row.mode != "local"
        && match transport {
            "local" => row.transport == "local" && row.host.is_empty(),
            "ssh" => row.transport == "ssh" && row.host == host,
            _ => false,
        }
        && tmux_discovery::is_scanned_socket(&crate::session_socket(row))
}

pub fn plan_sync(
    rows: &[SessionMeta],
    transport: &str,
    host: &str,
    live: &[DiscoveredSession],
    labels: &MaestriLabels,
    sockets: &SocketListing,
) -> SyncPlan {
    let live: BTreeMap<(&str, &str), &DiscoveredSession> = live.iter()
        .filter(|session| session.state == "active")
        .map(|session| ((session.socket_name.as_str(), session.name.as_str()), session))
        .collect();
    let mut plan = SyncPlan::default();
    let mut known = BTreeSet::new();
    for row in rows.iter().filter(|row| in_scope(row, transport, host)) {
        // A legacy row with no stored socket lives where its lifecycle derives it.
        let socket = crate::session_socket(row);
        let socket = socket.as_str();
        // A same-named session created at another time is a replacement, not this row's session.
        // Buoy's own sockets are exempt: its reconnect re-creates them without refreshing the time.
        let buoy_owned = ["dtcc", "dtapp", "buoy-mobile"].iter().any(|prefix| socket.starts_with(prefix));
        let found = live.get(&(socket, row.session.as_str())).filter(|session| {
            buoy_owned || row.tmux_created_at.map_or(true, |created| created == session.created)
        });
        if found.is_some() { known.insert((socket.to_string(), row.session.clone())); }
        let mut change = RowChange {
            id: row.id.clone(), title: None, missing: None, maestri_orphan: None,
        };
        if found.is_some() {
            if row.missing { change.missing = Some(false); }
            let orphan = match buoy_core::maestri_status(labels, socket, &row.session) {
                MaestriStatus::Labeled(title) => {
                    if row.title.as_deref() != Some(&title) { change.title = Some(title); }
                    Some(false)
                }
                MaestriStatus::Unlabeled => Some(true),
                MaestriStatus::NotMaestri => Some(false),
                MaestriStatus::Unknown => None,
            };
            change.maestri_orphan = orphan.filter(|&value| value != row.maestri_orphan);
        } else if !row.missing && !row.restore_pending && sockets.listed(socket) {
            // Absence only counts where the host was listed, and a row waiting for a deliberate
            // restore is gone by design.
            change.missing = Some(true);
        }
        if change.title.is_some() || change.missing.is_some() || change.maestri_orphan.is_some() {
            plan.changes.push(change);
        } else {
            plan.unchanged += 1;
        }
    }
    for (key, session) in &live {
        if known.contains(&(key.0.to_string(), key.1.to_string())) { continue; }
        let status = buoy_core::maestri_status(labels, key.0, key.1);
        let title = match &status {
            MaestriStatus::Labeled(title) => title.clone(),
            _ => session.title.clone().unwrap_or_else(|| session.name.clone()),
        };
        plan.added.push(SyncAdd {
            socket_name: session.socket_name.clone(), name: session.name.clone(),
            created: session.created, windows: session.windows, title,
            maestri_orphan: status == MaestriStatus::Unlabeled,
        });
    }
    plan
}

/// Same idea as the title refresh: a row whose identity or state moved since the snapshot is
/// skipped instead of overwritten with a decision made on stale data.
fn same_snapshot(current: &SessionMeta, snapshot: &SessionMeta) -> bool {
    !current.archived && current.id == snapshot.id && current.host == snapshot.host
        && current.transport == snapshot.transport && current.session == snapshot.session
        && current.socket_name == snapshot.socket_name && current.tmux_created_at == snapshot.tmux_created_at
        && current.detached == snapshot.detached && current.mode == snapshot.mode
        && current.title == snapshot.title && current.missing == snapshot.missing
        && current.maestri_orphan == snapshot.maestri_orphan
}

fn set_fields(row: &mut SessionMeta, change: &RowChange) {
    if let Some(title) = &change.title { row.title = Some(title.clone()); }
    if let Some(missing) = change.missing { row.missing = missing; }
    if let Some(orphan) = change.maestri_orphan { row.maestri_orphan = orphan; }
}

/// Apply the plan's row changes to `current`; returns the changes actually applied.
fn apply_plan(
    current: &mut [SessionMeta], snapshot: &[SessionMeta], plan: &SyncPlan, report: &mut SyncReport,
) -> Vec<RowChange> {
    let mut applied = Vec::new();
    for change in &plan.changes {
        let Some(original) = snapshot.iter().find(|row| row.id == change.id) else { continue };
        let Some(saved) = current.iter_mut().find(|row| same_snapshot(row, original)) else {
            report.skipped += 1;
            continue;
        };
        if let Some(title) = &change.title {
            report.retitled.push(TitlePatch {
                id: saved.id.clone(), previous_title: saved.title.clone(), title: title.clone(),
            });
        }
        match change.missing {
            Some(true) => report.missing.push(saved.id.clone()),
            Some(false) => report.restored.push(saved.id.clone()),
            None => {}
        }
        if change.maestri_orphan == Some(true) { report.orphaned.push(saved.id.clone()); }
        set_fields(saved, change);
        applied.push(change.clone());
    }
    applied
}

/// Take out the running backends of rows this sync just marked missing: a reconnect supervisor
/// left running would retry `new-session -A` and recreate the session behind the missing badge.
/// The caller stops them like Detach does (the client goes away, tmux is never touched).
fn take_missing_backends<T>(
    running: &mut std::collections::HashMap<String, T>, applied: &[RowChange],
    unchanged_since_snapshot: impl Fn(&str, &T) -> bool,
) -> Vec<T> {
    let mut taken = Vec::new();
    for change in applied.iter().filter(|change| change.missing == Some(true)) {
        if running.get(&change.id).is_some_and(|session| unchanged_since_snapshot(&change.id, session)) {
            taken.extend(running.remove(&change.id));
        }
    }
    taken
}

#[tauri::command]
pub async fn sync_server(app: AppHandle, kind: String, host: String) -> Result<SyncReport, String> {
    let (transport, host) = match kind.as_str() {
        "local" => (Transport::Local, String::new()),
        "ssh" => {
            validation::parse_host(&host).map_err(|error| error.to_string())?;
            (Transport::Ssh, host)
        }
        _ => return Err("Unknown server kind.".into()),
    };
    if RUNNING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return Err("A server refresh is already running.".into());
    }
    let guard = SyncGuard;
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        let state = app.state::<crate::AppState>();
        let snapshot = state.store.load();
        // Any failure here must leave every row untouched: absence is only meaningful when the
        // host was actually listed.
        let (result, labels) = tmux_discovery::discover_with_labels(transport, &host)?;
        let plan = plan_sync(&snapshot, &kind, &host, &result.sessions, &labels, &result.sockets);
        let mut report = SyncReport {
            kind: kind.clone(), host: host.clone(), tmux_path: result.tmux_path,
            tmux_version: result.tmux_version, added: plan.added.clone(),
            unchanged: plan.unchanged, skipped_names: result.skipped_names,
            maestri_known: labels.is_authoritative(),
            ..SyncReport::default()
        };
        // Same per-session locks as the lifecycle commands, in sorted order to avoid cycles.
        let mut ids: Vec<_> = plan.changes.iter().map(|change| &change.id).collect();
        ids.sort(); ids.dedup();
        let locks: Vec<_> = ids.iter().map(|id| state.lifecycle_lock(id)).collect();
        let _guards: Vec<_> = locks.iter().map(|lock| lock.lock().unwrap()).collect();
        let applied = state.store.try_update(|current| apply_plan(current, &snapshot, &plan, &mut report))?;
        let mut running = state.sessions.lock().unwrap();
        let unchanged = |id: &str, session: &crate::Session| snapshot.iter()
            .any(|original| original.id == id && same_snapshot(&session.meta, original));
        // Before set_fields: that makes the live meta differ from the snapshot.
        let stopped = take_missing_backends(&mut running, &applied, unchanged);
        for change in &applied {
            if let Some(session) = running.get_mut(&change.id) {
                if unchanged(&change.id, session) { set_fields(&mut session.meta, change); }
            }
        }
        drop(running);
        for session in &stopped {
            session.backend.kill();
            state.tunnels.close_session(&session.meta.id);
        }
        Ok(report)
    }).await.map_err(|_| "Server refresh task failed.".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "aaaaaaaa111122223333bbbbbbbbbbbb";
    const ID2: &str = "cccccccc111122223333dddddddddddd";

    fn row(id: &str, session: &str, socket: Option<&str>) -> SessionMeta {
        serde_json::from_value(serde_json::json!({
            "id": id, "host": "", "transport": "local", "mode": "control", "session": session,
            "socketName": socket, "title": format!("title-{id}"), "tmuxCreatedAt": 42
        })).unwrap()
    }
    fn ssh(mut meta: SessionMeta, host: &str) -> SessionMeta {
        meta.transport = "ssh".into();
        meta.host = host.into();
        meta
    }
    fn live(socket: &str, name: &str) -> DiscoveredSession {
        DiscoveredSession {
            socket_name: socket.into(), name: name.into(), windows: 2, attached: 0, created: 42,
            state: "active", title: None, recovery_tabs: vec![],
        }
    }
    fn live_at(socket: &str, name: &str, created: u64) -> DiscoveredSession {
        DiscoveredSession { created, ..live(socket, name) }
    }
    fn labels(records: &[(&str, &str, &str)], complete: bool, ambiguous: &[&str]) -> MaestriLabels {
        let terminals: Vec<_> = records.iter().map(|(id, floor, name)| serde_json::json!({
            "id": id, "workspace": "Demo", "floor": floor, "name": name})).collect();
        let data = serde_json::json!({"version":1, "terminals": terminals,
            "complete": complete, "ambiguous": ambiguous});
        let frame = format!("BUOY_MAESTRI\t{}\n",
            validation::base64_encode(&serde_json::to_vec(&data).unwrap()));
        buoy_core::parse_maestri_metadata(frame.as_bytes())
    }
    fn none() -> MaestriLabels { MaestriLabels::default() }
    fn m(id: &str) -> String { format!("maestri-{id}") }

    #[test]
    fn scoping_leaves_foreign_rows_untouched() {
        let mut archived = row("arch", "a", Some("default"));
        archived.archived = true;
        let rows = vec![
            ssh(row("other-host", "a", Some("default")), "other"),
            ssh(row("ssh-row", "a", Some("default")), "me@h"),
            archived,
            row("no-socket", "a", None),
            row("unscanned", "a", Some("custom")),
            row("bad-name", "a", Some("has space")),
            { let mut r = ssh(row("mosh", "a", Some("default")), "me@h"); r.transport = "mosh".into(); r },
            row("local-row", "a", Some("default")),
        ];
        let local = plan_sync(&rows, "local", "", &[], &none(), &listing(&[]));
        // A row with no stored socket uses the socket its lifecycle derives; any validly named
        // socket is one discovery lists.
        assert_eq!(local.changes.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["no-socket", "unscanned", "local-row"]);
        let remote = plan_sync(&rows, "ssh", "me@h", &[], &none(), &listing(&[]));
        assert_eq!(remote.changes.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["ssh-row"]);
    }

    #[test]
    fn legacy_rows_without_a_socket_use_the_derived_socket() {
        let mut legacy = row("legacy", "dt-x", None);
        legacy.tmux_version = Some((3, 7));
        let present = plan_sync(&[legacy.clone()], "local", "", &[live("dtcc3-7-dt-x", "dt-x")], &none(), &listing(&[]));
        assert!(present.added.is_empty(), "{:?}", present.added);
        assert!(present.changes.is_empty());
        assert_eq!(present.unchanged, 1);
        let gone = plan_sync(&[legacy], "local", "", &[], &none(), &listing(&[]));
        assert_eq!(gone.changes[0].missing, Some(true));
    }

    #[test]
    fn a_replacement_session_is_not_the_original() {
        let mut saved = row("a", "work", Some("default"));
        saved.tmux_created_at = Some(100);
        let plan = plan_sync(&[saved.clone()], "local", "", &[live_at("default", "work", 200)], &none(), &listing(&[]));
        assert_eq!(plan.changes[0].missing, Some(true));
        assert_eq!(plan.added.len(), 1);
        assert_eq!(plan.added[0].created, 200);
        // The same instance still matches, and a row with no recorded time matches by name.
        let same = plan_sync(&[saved.clone()], "local", "", &[live_at("default", "work", 100)], &none(), &listing(&[]));
        assert!(same.changes.is_empty() && same.added.is_empty());
        saved.tmux_created_at = None;
        let by_name = plan_sync(&[saved], "local", "", &[live_at("default", "work", 200)], &none(), &listing(&[]));
        assert!(by_name.changes.is_empty() && by_name.added.is_empty());
    }

    #[test]
    fn buoy_owned_sockets_match_by_name_after_buoy_recreates_the_session() {
        // Buoy's reconnect re-creates its own sessions without refreshing tmux_created_at.
        for socket in ["dtcc3-7-dt-x", "dtapp3-7", "buoy-mobile-1"] {
            let mut saved = row("a", "dt-x", Some(socket));
            saved.tmux_created_at = Some(100);
            let plan = plan_sync(&[saved], "local", "", &[live_at(socket, "dt-x", 200)], &none(), &listing(&[]));
            assert!(plan.changes.is_empty() && plan.added.is_empty(), "{socket}: {plan:?}");
        }
    }

    #[test]
    fn vanished_marked_missing_and_restored_never_removed() {
        let mut gone = row("a", "a", Some("default"));
        let plan = plan_sync(&[gone.clone()], "local", "", &[], &none(), &listing(&[]));
        assert_eq!(plan.changes, vec![RowChange {
            id: "a".into(), title: None, missing: Some(true), maestri_orphan: None }]);
        gone.missing = true;
        let again = plan_sync(&[gone.clone()], "local", "", &[], &none(), &listing(&[]));
        assert!(again.changes.is_empty());
        assert_eq!(again.unchanged, 1);
        let back = plan_sync(&[gone], "local", "", &[live("default", "a")], &none(), &listing(&[]));
        assert_eq!(back.changes[0].missing, Some(false));
        assert!(back.added.is_empty());
    }

    #[test]
    fn added_titles_prefer_maestri_then_discovery_then_name() {
        let l = labels(&[(ID, "Ground", "orch")], true, &[]);
        let mut with_title = live("default", "named");
        with_title.title = Some("Registry".into());
        let sessions = [live("default", &m(ID)), with_title, live("dtapp1", "raw")];
        let plan = plan_sync(&[], "local", "", &sessions, &l, &listing(&[]));
        let by_name = |name: &str| plan.added.iter().find(|a| a.name == name).unwrap();
        assert_eq!(by_name(&m(ID)).title, "Demo / Ground / orch");
        assert_eq!(by_name("named").title, "Registry");
        assert_eq!(by_name("raw").title, "raw");
        assert!(plan.added.iter().all(|a| !a.maestri_orphan));
        let orphan = plan_sync(&[], "local", "", &[live("default", &m(ID2))], &l, &listing(&[]));
        assert!(orphan.added[0].maestri_orphan);
    }

    #[test]
    fn closed_discovery_rows_are_not_live() {
        let mut closed = live("default", "a");
        closed.state = "closed";
        let plan = plan_sync(&[row("a", "a", Some("default"))], "local", "", &[closed.clone()], &none(), &listing(&[]));
        assert_eq!(plan.changes[0].missing, Some(true));
        assert!(plan_sync(&[], "local", "", &[closed], &none(), &listing(&[])).added.is_empty());
    }

    fn local_plain(id: &str, session: &str, socket: &str) -> SessionMeta {
        let mut r = row(id, session, Some(socket));
        r.mode = "local".into();
        r
    }
    fn listing(failed: &[&str]) -> SocketListing {
        SocketListing { dir_ok: true, failed: failed.iter().map(|s| s.to_string()).collect(), ..SocketListing::default() }
    }

    #[test]
    fn plain_shell_rows_have_no_tmux_session_and_are_left_alone() {
        let plain = local_plain("p", "dt-plain", "dtapp3-7");
        let plan = plan_sync(&[plain.clone()], "local", "", &[], &none(), &listing(&[]));
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
        // A tmux-backed row on the same socket is still planned.
        let tmux = row("t", "dt-tmux", Some("dtapp3-7"));
        let plan = plan_sync(&[plain, tmux], "local", "", &[], &none(), &listing(&[]));
        assert_eq!(plan.changes.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["t"]);
    }

    #[test]
    fn only_a_socket_that_listed_ok_can_mark_rows_missing() {
        let rows = [row("bad", "a", Some("dtapp1")), row("good", "b", Some("dtcc1")),
                    row("def", "c", Some("default"))];
        let plan = plan_sync(&rows, "local", "", &[], &none(), &listing(&["dtapp1"]));
        let ids: Vec<_> = plan.changes.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["good", "def"]);
        assert_eq!(plan.unchanged, 1);
        // A failed socket still lets live sessions on it be seen as present and restore a row.
        let mut was_missing = row("bad", "a", Some("dtapp1"));
        was_missing.missing = true;
        let back = plan_sync(&[was_missing], "local", "", &[live("dtapp1", "a")], &none(), &listing(&["dtapp1"]));
        assert_eq!(back.changes[0].missing, Some(false));
    }

    #[test]
    fn no_readable_socket_dir_marks_nothing_missing() {
        let rows = [row("a", "a", Some("default")), row("b", "b", Some("dtcc1"))];
        let absent = SocketListing { dir_ok: false, ..SocketListing::default() };
        let plan = plan_sync(&rows, "local", "", &[], &none(), &absent);
        assert!(plan.changes.is_empty());
        assert_eq!(plan.unchanged, 2);
    }

    #[test]
    fn restore_pending_rows_are_never_marked_missing() {
        let mut pending = row("a", "a", Some("default"));
        pending.restore_pending = true;
        let plan = plan_sync(&[pending.clone()], "local", "", &[], &none(), &listing(&[]));
        assert!(plan.changes.is_empty());
        assert_eq!(plan.unchanged, 1);
        // Once live again it is a normal row.
        pending.missing = true;
        let back = plan_sync(&[pending], "local", "", &[live("default", "a")], &none(), &listing(&[]));
        assert_eq!(back.changes[0].missing, Some(false));
    }

    #[test]
    fn present_labels_apply_even_when_the_listing_is_not_authoritative() {
        let mut saved = row("a", &m(ID), Some("default"));
        saved.title = Some("old".into());
        let truncated = labels(&[(ID, "Ground", "orch")], false, &[]);
        let plan = plan_sync(&[saved], "local", "", &[live("default", &m(ID))], &truncated, &listing(&[]));
        assert_eq!(plan.changes[0].title.as_deref(), Some("Demo / Ground / orch"));
        // But "not in Maestri" still needs an authoritative listing.
        let other = row("b", &m(ID2), Some("default"));
        let plan = plan_sync(&[other], "local", "", &[live("default", &m(ID2))], &truncated, &listing(&[]));
        assert!(plan.changes.is_empty());
    }

    #[test]
    fn rename_and_floor_move_retitle() {
        let mut saved = row("a", &m(ID), Some("default"));
        saved.title = Some("Demo / Old / orch".into());
        let renamed = plan_sync(&[saved.clone()], "local", "",
            &[live("default", &m(ID))], &labels(&[(ID, "Old", "orch2")], true, &[]), &listing(&[]));
        assert_eq!(renamed.changes[0].title.as_deref(), Some("Demo / Old / orch2"));
        let moved = plan_sync(&[saved.clone()], "local", "",
            &[live("default", &m(ID))], &labels(&[(ID, "New", "orch")], true, &[]), &listing(&[]));
        assert_eq!(moved.changes[0].title.as_deref(), Some("Demo / New / orch"));
        let same = plan_sync(&[saved], "local", "",
            &[live("default", &m(ID))], &labels(&[(ID, "Old", "orch")], true, &[]), &listing(&[]));
        assert!(same.changes.is_empty());
    }

    #[test]
    fn orphan_only_on_a_complete_listing() {
        let saved = row("a", &m(ID2), Some("default"));
        let sessions = [live("default", &m(ID2))];
        let complete = labels(&[(ID, "Ground", "orch")], true, &[]);
        let plan = plan_sync(&[saved.clone()], "local", "", &sessions, &complete, &listing(&[]));
        assert_eq!(plan.changes[0].maestri_orphan, Some(true));
        let truncated = labels(&[(ID, "Ground", "orch")], false, &[]);
        let ambiguous = labels(&[(ID, "Ground", "orch")], true, &[ID2]);
        for unknown in [none(), truncated, ambiguous] {
            let plan = plan_sync(&[saved.clone()], "local", "", &sessions, &unknown, &listing(&[]));
            assert!(plan.changes.is_empty(), "unknown must change nothing");
        }
        // A flagged row whose terminal came back is cleared; non-Maestri rows are never flagged.
        let mut flagged = saved;
        flagged.maestri_orphan = true;
        let back = plan_sync(&[flagged], "local", "", &sessions,
            &labels(&[(ID2, "Ground", "orch")], true, &[]), &listing(&[]));
        assert_eq!(back.changes[0].maestri_orphan, Some(false));
        let plain = plan_sync(&[row("p", "plain", Some("default"))], "local", "",
            &[live("default", "plain")], &complete, &listing(&[]));
        assert!(plain.changes.is_empty());
    }

    #[test]
    fn duplicate_rows_are_each_planned_and_not_added() {
        let rows = [row("a", "s", Some("default")), row("b", "s", Some("default"))];
        let plan = plan_sync(&rows, "local", "", &[live("default", "s")], &none(), &listing(&[]));
        assert!(plan.added.is_empty());
        let plan = plan_sync(&rows, "local", "", &[], &none(), &listing(&[]));
        assert_eq!(plan.changes.len(), 2);
    }

    #[test]
    fn apply_skips_rows_changed_since_the_snapshot_and_reports_the_rest() {
        let snapshot = vec![row("a", "a", Some("default")), row("b", "b", Some("default"))];
        let plan = plan_sync(&snapshot, "local", "", &[], &none(), &listing(&[]));
        let mut current = snapshot.clone();
        current[1].title = Some("renamed meanwhile".into());
        let mut report = SyncReport::default();
        let applied = apply_plan(&mut current, &snapshot, &plan, &mut report);
        assert_eq!(applied.len(), 1);
        assert_eq!(report.missing, vec!["a"]);
        assert_eq!(report.skipped, 1);
        assert!(current[0].missing && !current[1].missing);
    }

    #[test]
    fn a_running_backend_is_taken_out_only_when_its_row_was_marked_missing() {
        let change = |id: &str, missing: Option<bool>| RowChange {
            id: id.into(), title: None, missing, maestri_orphan: None };
        let applied = [change("gone", Some(true)), change("back", Some(false)), change("same", None),
            change("moved", Some(true))];
        let mut running: std::collections::HashMap<String, &str> = ["gone", "back", "same", "moved", "other"]
            .iter().map(|id| (id.to_string(), *id)).collect();
        // `moved` changed since the snapshot, so its backend is left alone.
        let taken = take_missing_backends(&mut running, &applied, |id, _| id != "moved");
        assert_eq!(taken, vec!["gone"]);
        let mut left: Vec<_> = running.keys().cloned().collect();
        left.sort();
        assert_eq!(left, ["back", "moved", "other", "same"]);
    }

    #[test]
    fn store_round_trip_keeps_rows() {
        let root = std::env::temp_dir().join(format!("buoy-sync-store-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&root).unwrap();
        let store = crate::session_store::SessionStore::new(root.join("sessions.json"));
        store.save(&[row("a", "a", Some("default"))]);
        let snapshot = store.load();
        let plan = plan_sync(&snapshot, "local", "", &[], &none(), &listing(&[]));
        let mut report = SyncReport::default();
        store.try_update(|current| apply_plan(current, &snapshot, &plan, &mut report)).unwrap();
        let loaded = store.load();
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].missing);
        std::fs::remove_dir_all(root).unwrap();
    }
}
