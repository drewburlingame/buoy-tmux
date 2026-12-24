//! Optional presentation-only enrichment. The collector runs on the tmux host,
//! including for SSH discovery, and returns no prompts or authentication state.
use std::collections::{HashMap, HashSet};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::Deserialize;

const LIST_CAP: usize = 128 * 1024;
const RECORD_CAP: usize = 512;
const FIELD_CAP: usize = 80;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct TerminalLabel {
    id: String,
    name: String,
    workspace: String,
    floor: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "aaaaaaaa111122223333bbbbbbbbbbbb";

    fn label(id: &str, name: &str) -> serde_json::Value {
        json!({"id": id, "name": name, "workspace": "Project", "floor": "Ground"})
    }

    fn frame(records: Vec<serde_json::Value>) -> Vec<u8> {
        let json = serde_json::to_vec(&json!({"version": 1, "terminals": records})).unwrap();
        format!("BUOY_MAESTRI\t{}\n", STANDARD.encode(json)).into_bytes()
    }

    #[test]
    fn maps_default_server_maestri_ids_and_normalizes_uuids() {
        let labels = parse_maestri_metadata(&frame(vec![
            label("AAAAAAAA-1111-2222-3333-BBBBBBBBBBBB", "orch"),
            label(ID, "orch"),
        ]));
        assert_eq!(
            maestri_session_title(&labels, "default", &format!("maestri-{ID}")).as_deref(),
            Some("Project / Ground / orch")
        );
        assert_eq!(labels.0.len(), 1);
    }

    #[test]
    fn never_decorates_other_servers_or_unknown_names() {
        let labels = parse_maestri_metadata(&frame(vec![label(ID, "orch")]));
        for (socket, name) in [
            ("dtapp3-7", format!("maestri-{ID}")),
            ("default", ID.to_string()),
            ("default", "maestri-not-a-uuid".to_string()),
            (
                "default",
                "maestri-11111111111111111111111111111111".to_string(),
            ),
        ] {
            assert_eq!(maestri_session_title(&labels, socket, &name), None);
        }
    }

    #[test]
    fn conflicting_ids_are_ignored_and_cannot_be_resurrected() {
        let labels = parse_maestri_metadata(&frame(vec![
            label(ID, "one"),
            label(ID, "two"),
            label(ID, "one"),
        ]));
        assert!(labels.0.is_empty());
    }

    #[test]
    fn ignores_malformed_records_and_bounds_encoded_input() {
        let mut bytes = b"BUOY_MAESTRI\tnot base64\nBUOY_MAESTRI\te30=\n".to_vec();
        bytes.extend(frame(vec![label(ID, "healthy")]));
        let labels = parse_maestri_metadata(&bytes);
        assert_eq!(labels.0.len(), 1);
        let oversized = format!("BUOY_MAESTRI\t{}\n", "A".repeat(LIST_CAP * 2));
        assert!(parse_maestri_metadata(oversized.as_bytes()).0.is_empty());
        assert!(parse_maestri_metadata(&frame(vec![label(ID, "bad\nname")]))
            .0
            .is_empty());
        assert!(
            parse_maestri_metadata(&frame(vec![label(ID, &"x".repeat(81))]))
                .0
                .is_empty()
        );
    }

    #[test]
    fn enforces_record_count_and_schema_version() {
        assert!(
            parse_maestri_metadata(&frame(vec![label(ID, "one"); RECORD_CAP + 1]))
                .0
                .is_empty()
        );
        let json =
            serde_json::to_vec(&json!({"version": 99, "terminals": [label(ID, "one")]})).unwrap();
        let row = format!("BUOY_MAESTRI\t{}\n", STANDARD.encode(json));
        assert!(parse_maestri_metadata(row.as_bytes()).0.is_empty());
    }

    #[test]
    fn title_is_literal_unicode_text_and_fits_existing_registry_limit() {
        let labels =
            parse_maestri_metadata(&frame(vec![label(ID, "<img onerror='bad'> $(touch x)")]));
        assert!(
            maestri_session_title(&labels, "default", &format!("maestri-{ID}"))
                .unwrap()
                .contains("<img")
        );
        let long = json!({"id":ID, "name":"界".repeat(80), "workspace":"界".repeat(80),
                          "floor":"界".repeat(80)});
        let title = maestri_session_title(
            &parse_maestri_metadata(&frame(vec![long])),
            "default",
            &format!("maestri-{ID}"),
        )
        .unwrap();
        assert_eq!(title.chars().count(), 120);
        assert!(title.ends_with('…'));
    }

    fn frame_with(records: Vec<serde_json::Value>, complete: bool, ambiguous: Vec<&str>) -> Vec<u8> {
        let json = serde_json::to_vec(&json!({"version": 1, "terminals": records,
            "complete": complete, "ambiguous": ambiguous})).unwrap();
        format!("BUOY_MAESTRI\t{}\n", STANDARD.encode(json)).into_bytes()
    }

    fn session() -> String {
        format!("maestri-{ID}")
    }

    #[test]
    fn status_not_maestri_for_other_sockets_and_names() {
        let labels = parse_maestri_metadata(&frame_with(vec![label(ID, "orch")], true, vec![]));
        for (socket, name) in [("dtapp3-7", session()), ("default", ID.to_string()),
            ("default", "maestri-not-a-uuid".to_string())] {
            assert_eq!(maestri_status(&labels, socket, &name), MaestriStatus::NotMaestri);
        }
    }

    #[test]
    fn status_labeled_unlabeled_when_listing_is_complete() {
        let labels = parse_maestri_metadata(&frame_with(vec![label(ID, "orch")], true, vec![]));
        assert!(labels.is_authoritative());
        assert_eq!(maestri_status(&labels, "default", &session()),
            MaestriStatus::Labeled("Project / Ground / orch".into()));
        assert_eq!(maestri_status(&labels, "default", "maestri-11111111111111111111111111111111"),
            MaestriStatus::Unlabeled);
    }

    #[test]
    fn status_unknown_without_listing_or_when_truncated() {
        let none = parse_maestri_metadata(b"");
        assert!(!none.is_authoritative());
        assert_eq!(maestri_status(&none, "default", &session()), MaestriStatus::Unknown);
        let truncated = parse_maestri_metadata(&frame_with(vec![label(ID, "orch")], false, vec![]));
        assert!(!truncated.is_authoritative());
        // "Not in Maestri" needs an authoritative listing; a label that is present does not.
        let missing_id = "maestri-11111111111111111111111111111111";
        assert_eq!(maestri_status(&truncated, "default", missing_id), MaestriStatus::Unknown);
        assert_eq!(maestri_status(&truncated, "default", &session()),
            MaestriStatus::Labeled("Project / Ground / orch".into()));
        // A listing from an older collector has no `complete` field: not authoritative.
        let old = parse_maestri_metadata(&frame(vec![label(ID, "orch")]));
        assert_eq!(maestri_status(&old, "default", missing_id), MaestriStatus::Unknown);
        assert!(matches!(maestri_status(&old, "default", &session()), MaestriStatus::Labeled(_)));
        let bad = parse_maestri_metadata(b"BUOY_MAESTRI\tnot base64\n");
        assert_eq!(maestri_status(&bad, "default", &session()), MaestriStatus::Unknown);
    }

    #[test]
    fn empty_complete_listing_is_authoritative_and_everything_is_unlabeled() {
        let labels = parse_maestri_metadata(&frame_with(vec![], true, vec![]));
        assert!(labels.is_authoritative());
        assert_eq!(maestri_status(&labels, "default", &session()), MaestriStatus::Unlabeled);
        assert_eq!(maestri_status(&labels, "default", "plain"), MaestriStatus::NotMaestri);
    }

    #[test]
    fn status_unknown_for_ambiguous_ids_only() {
        let other = "cccccccc111122223333dddddddddddd";
        // Collector-reported ambiguity, and parser-detected conflict, both leave only that id unknown.
        let labels = parse_maestri_metadata(&frame_with(
            vec![label(other, "ok")], true, vec!["AAAAAAAA-1111-2222-3333-BBBBBBBBBBBB"]));
        assert!(labels.is_authoritative());
        assert_eq!(maestri_status(&labels, "default", &session()), MaestriStatus::Unknown);
        assert!(matches!(maestri_status(&labels, "default", &format!("maestri-{other}")),
            MaestriStatus::Labeled(_)));
        let conflict = parse_maestri_metadata(&frame_with(
            vec![label(ID, "one"), label(ID, "two")], true, vec![]));
        assert_eq!(maestri_status(&conflict, "default", &session()), MaestriStatus::Unknown);
        let invalid = parse_maestri_metadata(&frame_with(vec![label(ID, "bad\nname")], true, vec![]));
        assert_eq!(maestri_status(&invalid, "default", &session()), MaestriStatus::Unknown);
    }

    #[cfg(unix)]
    #[test]
    fn host_script_returns_only_fixture_metadata_and_never_writes_maestri() {
        if !std::process::Command::new("python3")
            .args(["-I", "-c", "import json"])
            .output()
            .is_ok_and(|output| output.status.success())
        {
            eprintln!("SKIP: optional host Python is unavailable");
            return;
        }
        let home = std::env::temp_dir().join(format!(
            "buoy maestri host {}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let folder = home.join(".maestri/workspaces/10000000-0000-0000-0000-000000000001");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("workspace.json");
        let bytes = serde_json::to_vec(&json!({
            "schemaVersion": 2, "type": "workspace", "payload": {
                "name": "Project", "floors": [], "nodes": [{
                    "id": ID, "content": {"terminal": {"_0": {
                        "id": ID, "name": "orch", "prompt": "PRIVATE_PROMPT_MARKER"
                    }}}
                }]
            }
        }))
        .unwrap();
        std::fs::write(&file, &bytes).unwrap();
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &maestri_metadata_script()])
            .env("HOME", &home)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let labels = parse_maestri_metadata(&output.stdout);
        assert_eq!(labels.0.len(), 1);
        assert_eq!(
            maestri_session_title(&labels, "default", &format!("maestri-{ID}")).as_deref(),
            Some("Project / Ground / orch")
        );
        let encoded = String::from_utf8(output.stdout).unwrap();
        let exported = STANDARD
            .decode(encoded.trim().strip_prefix("BUOY_MAESTRI\t").unwrap())
            .unwrap();
        assert!(!String::from_utf8(exported)
            .unwrap()
            .contains("PRIVATE_PROMPT_MARKER"));
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn host_script_reports_an_unnamed_terminal_as_unknown_not_missing() {
        if !std::process::Command::new("python3")
            .args(["-I", "-c", "import json"])
            .output()
            .is_ok_and(|output| output.status.success())
        {
            eprintln!("SKIP: optional host Python is unavailable");
            return;
        }
        let other = "cccccccc111122223333dddddddddddd";
        let home = std::env::temp_dir().join(format!("buoy-maestri-unnamed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let folder = home.join(".maestri/workspaces/10000000-0000-0000-0000-000000000001");
        std::fs::create_dir_all(&folder).unwrap();
        let terminal = |id: &str, name: &str| json!({"id": id, "content": {"terminal": {"_0": {
            "id": id, "name": name}}}});
        std::fs::write(folder.join("workspace.json"), serde_json::to_vec(&json!({
            "schemaVersion": 2, "type": "workspace", "payload": {
                "name": "Project", "floors": [], "nodes": [terminal(ID, ""), terminal(other, "worker")]}
        })).unwrap()).unwrap();
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &maestri_metadata_script()]).env("HOME", &home).output().unwrap();
        let labels = parse_maestri_metadata(&output.stdout);
        assert!(labels.is_authoritative());
        assert_eq!(maestri_status(&labels, "default", &format!("maestri-{ID}")), MaestriStatus::Unknown);
        assert!(matches!(maestri_status(&labels, "default", &format!("maestri-{other}")), MaestriStatus::Labeled(_)));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn host_script_with_no_terminals_is_an_authoritative_empty_listing() {
        if !std::process::Command::new("python3")
            .args(["-I", "-c", "import json"])
            .output()
            .is_ok_and(|output| output.status.success())
        {
            eprintln!("SKIP: optional host Python is unavailable");
            return;
        }
        let home = std::env::temp_dir().join(format!("buoy-maestri-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".maestri/workspaces")).unwrap();
        let run = || std::process::Command::new("/bin/sh")
            .args(["-c", &maestri_metadata_script()]).env("HOME", &home).output().unwrap();
        let labels = parse_maestri_metadata(&run().stdout);
        assert!(labels.is_authoritative());
        assert_eq!(maestri_status(&labels, "default", &format!("maestri-{ID}")), MaestriStatus::Unlabeled);
        // No Maestri workspaces directory at all: no listing, nothing concluded.
        std::fs::remove_dir_all(home.join(".maestri")).unwrap();
        let none = parse_maestri_metadata(&run().stdout);
        assert_eq!(maestri_status(&none, "default", &format!("maestri-{ID}")), MaestriStatus::Unknown);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn missing_metadata_or_python_does_not_fail_discovery() {
        let home = std::env::temp_dir().join(format!(
            "buoy-maestri-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(home.join(".maestri/workspaces")).unwrap();
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &maestri_metadata_script()])
            .env("HOME", &home)
            .env("PATH", "/nonexistent")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[derive(Deserialize)]
struct Listing {
    version: u32,
    terminals: Vec<TerminalLabel>,
    /// False (or absent) when the collector hit a cap or skipped input: not authoritative.
    #[serde(default)]
    complete: bool,
    /// Ids the collector dropped because two records disagreed.
    #[serde(default)]
    ambiguous: Vec<String>,
}

/// Parsed listing: labels by uuid, uuids the collector or parser dropped as ambiguous/invalid, and
/// whether the listing is authoritative (at least one valid listing, none truncated or rejected).
/// Only an authoritative listing may say a Maestri terminal no longer exists.
#[derive(Debug, Default)]
pub struct MaestriLabels(HashMap<String, TerminalLabel>, HashSet<String>, bool);

impl MaestriLabels {
    pub fn is_authoritative(&self) -> bool {
        self.2
    }
}

/// What the Maestri listing says about one tmux session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaestriStatus {
    /// Not a default-socket `maestri-<uuid>` session: Maestri has no say.
    NotMaestri,
    Labeled(String),
    /// A complete listing was read and does not contain this terminal.
    Unlabeled,
    /// No complete listing (and no label for this id), or this id was ambiguous: conclude nothing.
    Unknown,
}

pub fn maestri_status(labels: &MaestriLabels, socket: &str, session: &str) -> MaestriStatus {
    if socket != "default" {
        return MaestriStatus::NotMaestri;
    }
    let Some(id) = session.strip_prefix("maestri-").and_then(normalize_uuid) else {
        return MaestriStatus::NotMaestri;
    };
    if labels.1.contains(&id) {
        return MaestriStatus::Unknown;
    }
    // A label that is present is true even in an incomplete listing; only "not in Maestri" needs
    // the whole listing.
    match maestri_session_title(labels, socket, session) {
        Some(title) => MaestriStatus::Labeled(title),
        None if labels.2 => MaestriStatus::Unlabeled,
        None => MaestriStatus::Unknown,
    }
}

/// Fail-open enhancement: absent metadata/Python or collector errors must not
/// change the exit status or results of the ordinary tmux discovery script.
pub fn maestri_metadata_script() -> String {
    format!(
        "\nif [ -d \"$HOME/.maestri/workspaces\" ] && command -v python3 >/dev/null 2>&1; then\n\
         python3 -I - 2>/dev/null <<'BUOY_MAESTRI_PY'\n{}\n\
         BUOY_MAESTRI_PY\n\
         fi\n:\n",
        include_str!("maestri_metadata.py"),
    )
}

fn normalize_uuid(value: &str) -> Option<String> {
    let compact = if value.len() == 36 {
        if ![8, 13, 18, 23]
            .iter()
            .all(|&index| value.as_bytes()[index] == b'-')
        {
            return None;
        }
        value.replace('-', "")
    } else {
        value.to_string()
    };
    (compact.len() == 32 && compact.bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| compact.to_ascii_lowercase())
}

fn valid_field(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= FIELD_CAP && !value.chars().any(char::is_control)
}

pub fn parse_maestri_metadata(stdout: &[u8]) -> MaestriLabels {
    let mut labels = HashMap::new();
    let mut ambiguous = HashSet::new();
    let mut total = 0;
    let mut valid = 0;
    let mut degraded = false;
    for encoded in String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("BUOY_MAESTRI\t"))
        .take(8)
    {
        if encoded.len() > ((LIST_CAP + 2) / 3) * 4 {
            degraded = true;
            continue;
        }
        let Ok(bytes) = STANDARD.decode(encoded) else {
            degraded = true;
            continue;
        };
        total += bytes.len();
        if total > LIST_CAP {
            degraded = true;
            break;
        }
        let Ok(listing) = serde_json::from_slice::<Listing>(&bytes) else {
            degraded = true;
            continue;
        };
        if listing.version != 1 || listing.terminals.len() > RECORD_CAP {
            degraded = true;
            continue;
        }
        valid += 1;
        degraded |= !listing.complete || listing.ambiguous.len() > RECORD_CAP;
        for id in listing.ambiguous.iter().take(RECORD_CAP) {
            if let Some(id) = normalize_uuid(id) {
                labels.remove(&id);
                ambiguous.insert(id);
            }
        }
        for mut label in listing.terminals {
            let Some(id) = normalize_uuid(&label.id) else {
                continue;
            };
            label.id = id.clone();
            if !valid_field(&label.name)
                || !valid_field(&label.workspace)
                || !valid_field(&label.floor)
            {
                // A real terminal we cannot title: never report it as missing from Maestri.
                labels.remove(&id);
                ambiguous.insert(id);
                continue;
            }
            if ambiguous.contains(&id) {
                continue;
            }
            if labels.get(&id).is_some_and(|old| old != &label) {
                labels.remove(&id);
                ambiguous.insert(id);
            } else if labels.len() < RECORD_CAP {
                labels.insert(id, label);
            } else {
                degraded = true;
            }
        }
    }
    MaestriLabels(labels, ambiguous, valid > 0 && !degraded)
}

/// Only default-server Maestri UUIDs are eligible; callers keep existing Buoy
/// registry/user titles ahead of this fallback and never change real identities.
pub fn maestri_session_title(
    labels: &MaestriLabels,
    socket: &str,
    session: &str,
) -> Option<String> {
    if socket != "default" {
        return None;
    }
    let id = normalize_uuid(session.strip_prefix("maestri-")?)?;
    let label = labels.0.get(&id)?;
    let title = format!("{} / {} / {}", label.workspace, label.floor, label.name);
    if title.chars().count() > 120 {
        Some(
            title
                .chars()
                .take(119)
                .chain(std::iter::once('…'))
                .collect(),
        )
    } else {
        Some(title)
    }
}
