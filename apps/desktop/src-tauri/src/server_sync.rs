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
    tmux_discovery::{self, DiscoveredSession},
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
    pub maestri_known: bool,
}

fn in_scope(row: &SessionMeta, transport: &str, host: &str) -> bool {
    !row.archived
        && match transport {
            "local" => row.transport == "local" && row.host.is_empty(),
            "ssh" => row.transport == "ssh" && row.host == host,
            _ => false,
        }
        && row.socket_name.as_deref().is_some_and(tmux_discovery::is_scanned_socket)
}

pub fn plan_sync(
    rows: &[SessionMeta],
    transport: &str,
    host: &str,
    live: &[DiscoveredSession],
    labels: &MaestriLabels,
) -> SyncPlan {
    let live: BTreeMap<(&str, &str), &DiscoveredSession> = live.iter()
        .filter(|session| session.state == "active")
        .map(|session| ((session.socket_name.as_str(), session.name.as_str()), session))
        .collect();
    let mut plan = SyncPlan::default();
    let mut known = BTreeSet::new();
    for row in rows.iter().filter(|row| in_scope(row, transport, host)) {
        let socket = row.socket_name.as_deref().unwrap_or_default();
        known.insert((socket, row.session.as_str()));
        let mut change = RowChange {
            id: row.id.clone(), title: None, missing: None, maestri_orphan: None,
        };
        if live.contains_key(&(socket, row.session.as_str())) {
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
        } else if !row.missing {
            change.missing = Some(true);
        }
        if change.title.is_some() || change.missing.is_some() || change.maestri_orphan.is_some() {
            plan.changes.push(change);
        } else {
            plan.unchanged += 1;
        }
    }
    for (key, session) in &live {
        if known.contains(key) { continue; }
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
        let plan = plan_sync(&snapshot, &kind, &host, &result.sessions, &labels);
        let mut report = SyncReport {
            kind: kind.clone(), host: host.clone(), tmux_path: result.tmux_path,
            tmux_version: result.tmux_version, added: plan.added.clone(),
            unchanged: plan.unchanged, maestri_known: labels.is_authoritative(),
            ..SyncReport::default()
        };
        // Same per-session locks as the lifecycle commands, in sorted order to avoid cycles.
        let mut ids: Vec<_> = plan.changes.iter().map(|change| &change.id).collect();
        ids.sort(); ids.dedup();
        let locks: Vec<_> = ids.iter().map(|id| state.lifecycle_lock(id)).collect();
        let _guards: Vec<_> = locks.iter().map(|lock| lock.lock().unwrap()).collect();
        let applied = state.store.try_update(|current| apply_plan(current, &snapshot, &plan, &mut report))?;
        let mut running = state.sessions.lock().unwrap();
        for change in &applied {
            if let Some(session) = running.get_mut(&change.id) {
                if snapshot.iter().any(|original| original.id == change.id && same_snapshot(&session.meta, original)) {
                    set_fields(&mut session.meta, change);
                }
            }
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
            { let mut r = ssh(row("mosh", "a", Some("default")), "me@h"); r.transport = "mosh".into(); r },
            row("local-row", "a", Some("default")),
        ];
        let local = plan_sync(&rows, "local", "", &[], &none());
        assert_eq!(local.changes.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["local-row"]);
        let remote = plan_sync(&rows, "ssh", "me@h", &[], &none());
        assert_eq!(remote.changes.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["ssh-row"]);
    }

    #[test]
    fn vanished_marked_missing_and_restored_never_removed() {
        let mut gone = row("a", "a", Some("default"));
        let plan = plan_sync(&[gone.clone()], "local", "", &[], &none());
        assert_eq!(plan.changes, vec![RowChange {
            id: "a".into(), title: None, missing: Some(true), maestri_orphan: None }]);
        gone.missing = true;
        let again = plan_sync(&[gone.clone()], "local", "", &[], &none());
        assert!(again.changes.is_empty());
        assert_eq!(again.unchanged, 1);
        let back = plan_sync(&[gone], "local", "", &[live("default", "a")], &none());
        assert_eq!(back.changes[0].missing, Some(false));
        assert!(back.added.is_empty());
    }

    #[test]
    fn added_titles_prefer_maestri_then_discovery_then_name() {
        let l = labels(&[(ID, "Ground", "orch")], true, &[]);
        let mut with_title = live("default", "named");
        with_title.title = Some("Registry".into());
        let sessions = [live("default", &m(ID)), with_title, live("dtapp1", "raw")];
        let plan = plan_sync(&[], "local", "", &sessions, &l);
        let by_name = |name: &str| plan.added.iter().find(|a| a.name == name).unwrap();
        assert_eq!(by_name(&m(ID)).title, "Demo / Ground / orch");
        assert_eq!(by_name("named").title, "Registry");
        assert_eq!(by_name("raw").title, "raw");
        assert!(plan.added.iter().all(|a| !a.maestri_orphan));
        let orphan = plan_sync(&[], "local", "", &[live("default", &m(ID2))], &l);
        assert!(orphan.added[0].maestri_orphan);
    }

    #[test]
    fn closed_discovery_rows_are_not_live() {
        let mut closed = live("default", "a");
        closed.state = "closed";
        let plan = plan_sync(&[row("a", "a", Some("default"))], "local", "", &[closed.clone()], &none());
        assert_eq!(plan.changes[0].missing, Some(true));
        assert!(plan_sync(&[], "local", "", &[closed], &none()).added.is_empty());
    }

    #[test]
    fn rename_and_floor_move_retitle() {
        let mut saved = row("a", &m(ID), Some("default"));
        saved.title = Some("Demo / Old / orch".into());
        let renamed = plan_sync(&[saved.clone()], "local", "",
            &[live("default", &m(ID))], &labels(&[(ID, "Old", "orch2")], true, &[]));
        assert_eq!(renamed.changes[0].title.as_deref(), Some("Demo / Old / orch2"));
        let moved = plan_sync(&[saved.clone()], "local", "",
            &[live("default", &m(ID))], &labels(&[(ID, "New", "orch")], true, &[]));
        assert_eq!(moved.changes[0].title.as_deref(), Some("Demo / New / orch"));
        let same = plan_sync(&[saved], "local", "",
            &[live("default", &m(ID))], &labels(&[(ID, "Old", "orch")], true, &[]));
        assert!(same.changes.is_empty());
    }

    #[test]
    fn orphan_only_on_a_complete_listing() {
        let saved = row("a", &m(ID2), Some("default"));
        let sessions = [live("default", &m(ID2))];
        let complete = labels(&[(ID, "Ground", "orch")], true, &[]);
        let plan = plan_sync(&[saved.clone()], "local", "", &sessions, &complete);
        assert_eq!(plan.changes[0].maestri_orphan, Some(true));
        let truncated = labels(&[(ID, "Ground", "orch")], false, &[]);
        let ambiguous = labels(&[(ID, "Ground", "orch")], true, &[ID2]);
        for unknown in [none(), truncated, ambiguous] {
            let plan = plan_sync(&[saved.clone()], "local", "", &sessions, &unknown);
            assert!(plan.changes.is_empty(), "unknown must change nothing");
        }
        // A flagged row whose terminal came back is cleared; non-Maestri rows are never flagged.
        let mut flagged = saved;
        flagged.maestri_orphan = true;
        let back = plan_sync(&[flagged], "local", "", &sessions,
            &labels(&[(ID2, "Ground", "orch")], true, &[]));
        assert_eq!(back.changes[0].maestri_orphan, Some(false));
        let plain = plan_sync(&[row("p", "plain", Some("default"))], "local", "",
            &[live("default", "plain")], &complete);
        assert!(plain.changes.is_empty());
    }

    #[test]
    fn duplicate_rows_are_each_planned_and_not_added() {
        let rows = [row("a", "s", Some("default")), row("b", "s", Some("default"))];
        let plan = plan_sync(&rows, "local", "", &[live("default", "s")], &none());
        assert!(plan.added.is_empty());
        let plan = plan_sync(&rows, "local", "", &[], &none());
        assert_eq!(plan.changes.len(), 2);
    }

    #[test]
    fn apply_skips_rows_changed_since_the_snapshot_and_reports_the_rest() {
        let snapshot = vec![row("a", "a", Some("default")), row("b", "b", Some("default"))];
        let plan = plan_sync(&snapshot, "local", "", &[], &none());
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
    fn store_round_trip_keeps_rows() {
        let root = std::env::temp_dir().join(format!("buoy-sync-store-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&root).unwrap();
        let store = crate::session_store::SessionStore::new(root.join("sessions.json"));
        store.save(&[row("a", "a", Some("default"))]);
        let snapshot = store.load();
        let plan = plan_sync(&snapshot, "local", "", &[], &none());
        let mut report = SyncReport::default();
        store.try_update(|current| apply_plan(current, &snapshot, &plan, &mut report)).unwrap();
        let loaded = store.load();
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].missing);
        std::fs::remove_dir_all(root).unwrap();
    }
}
