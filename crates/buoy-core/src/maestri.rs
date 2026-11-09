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
}

#[derive(Debug, Default)]
pub struct MaestriLabels(HashMap<String, TerminalLabel>);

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
    for encoded in String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("BUOY_MAESTRI\t"))
        .take(8)
    {
        if encoded.len() > ((LIST_CAP + 2) / 3) * 4 {
            continue;
        }
        let Ok(bytes) = STANDARD.decode(encoded) else {
            continue;
        };
        total += bytes.len();
        if total > LIST_CAP {
            break;
        }
        let Ok(listing) = serde_json::from_slice::<Listing>(&bytes) else {
            continue;
        };
        if listing.version != 1 || listing.terminals.len() > RECORD_CAP {
            continue;
        }
        for mut label in listing.terminals {
            let Some(id) = normalize_uuid(&label.id) else {
                continue;
            };
            label.id = id.clone();
            if !valid_field(&label.name)
                || !valid_field(&label.workspace)
                || !valid_field(&label.floor)
                || ambiguous.contains(&id)
            {
                continue;
            }
            if labels.get(&id).is_some_and(|old| old != &label) {
                labels.remove(&id);
                ambiguous.insert(id);
            } else if labels.len() < RECORD_CAP {
                labels.insert(id, label);
            }
        }
    }
    MaestriLabels(labels)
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
