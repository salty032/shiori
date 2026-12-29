//! Compare two builds on identical, private, numbered recordings.
use super::{score_rows, SourceFrame};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, env, fs, path::PathBuf};

// The browser counter distinguishes repeat visits to the same media time.
// No row, a missed capture and a selected picture are three distinct states.
type Key = (Option<i64>, u32);
type Rows = BTreeMap<Key, Option<u32>>;
type Report = (f64, f64, Option<u64>, Option<i64>, Option<String>);

#[derive(Deserialize)]
#[serde(untagged)]
enum Trace {
    Legacy(Vec<Report>, Vec<f64>, Vec<Vec<u8>>),
    Diagnostic {
        source: Vec<SourceFrame>,
        #[serde(rename = "drawnAt")]
        drawn: Vec<f64>,
        signatures: Vec<String>,
        #[serde(rename = "signatureMode")]
        mode: String,
    },
}

struct Inputs {
    source: Vec<SourceFrame>,
    drawn: Vec<f64>,
    images: Vec<Vec<u8>>,
}

fn read_inputs(bytes: &[u8]) -> Result<Inputs, &'static str> {
    match serde_json::from_slice(bytes).map_err(|_| "invalid trace or missing recording signatures")? {
        Trace::Legacy(reports, drawn, images) => {
            let source = reports.into_iter().map(
                |(media_time, display_at, seek_id, presented_frames, thumb)| SourceFrame {
                    media_time, display_at, presented_at: None, called_at: None,
                    seek_id, presented_frames, thumb,
                },
            ).collect();
            Ok(Inputs { source, drawn, images })
        }
        Trace::Diagnostic { source, drawn, signatures, mode } => {
            if !matches!(mode.as_str(), "fast" | "decode") {
                return Err("unknown signature mode");
            }
            let images = signatures.into_iter().map(|s| {
                STANDARD.decode(s).map_err(|_| "invalid signature encoding")
            }).collect::<Result<_, _>>()?;
            Ok(Inputs { source, drawn, images })
        }
    }
}

#[test]
fn diagnostic_and_legacy_traces_supply_the_same_matching_inputs() {
    let picture = vec![124u8; 1024];
    let mut diag = serde_json::json!({
        "source": [{"mediaTime": 1.25, "displayAt": 82.5, "seekId": 3, "presentedFrames": 8, "thumb": "AA=="}],
        "drawnAt": [90.5], "signatureMode": "fast", "signatures": [STANDARD.encode(&picture)]
    });
    let legacy = serde_json::json!([[[1.25, 82.5, 3, 8, "AA=="]], [90.5], [picture]]);
    let load = |v: &serde_json::Value| read_inputs(&serde_json::to_vec(v).unwrap());
    let old = load(&legacy).unwrap();
    let new = load(&diag).unwrap();
    assert_eq!(new.drawn, old.drawn);
    assert_eq!(new.images, old.images);
    assert_eq!(new.source[0].presented_frames, Some(8));
    assert_eq!(new.source[0].seek_id, Some(3));
    assert_eq!(new.source[0].thumb, old.source[0].thumb);
    diag["signatures"][0] = serde_json::json!("!");
    assert!(load(&diag).is_err());
    diag.as_object_mut().unwrap().remove("signatures");
    assert!(load(&diag).is_err());
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    sha256: String,
    rows: Vec<(Key, Option<u32>)>,
}

#[derive(Debug, Default, PartialEq)]
struct Changes {
    new_errors: usize,
    gained: usize,
    lost: usize,
    added_rows: usize,
    removed_rows: usize,
}

fn compare(name: &str, before: &Rows, after: &Rows) -> Changes {
    let mut changes = Changes::default();
    for (&key, &actual) in after {
        let old = before.get(&key);
        changes.added_rows += usize::from(old.is_none());
        if let Some(number) = actual {
            if old == Some(&actual) {
                continue;
            }
            if number == key.1 {
                changes.gained += 1;
            } else {
                eprintln!(
                    "{name} counter={:?} expected={} actual={number}",
                    key.0, key.1
                );
                changes.new_errors += 1;
            }
        }
    }
    for (&key, &actual) in before {
        changes.removed_rows += usize::from(!after.contains_key(&key));
        if actual == Some(key.1) && after.get(&key) != Some(&actual) {
            changes.lost += 1;
        }
    }
    changes
}

#[test]
fn equal_total_errors_can_hide_a_new_wrong_frame_on_a_second_pass() {
    let a = (Some(10), 42);
    let b = (Some(80), 42);
    let c = (Some(81), 43);
    let before = Rows::from([(a, Some(41)), (b, None), (c, Some(43))]);
    let after = Rows::from([(a, Some(42)), (b, Some(41))]);
    let delta = compare("repeat", &before, &after);
    assert_eq!(
        (
            delta.new_errors,
            delta.gained,
            delta.lost,
            delta.removed_rows
        ),
        (1, 1, 1, 1)
    );
    assert_eq!(compare("unchanged", &before, &before), Changes::default());
}

// Use an explicit list of traces, so that a new recording cannot silently
// enter the evaluation set. Never write thumbnails or raw images to the baseline.
#[test]
#[ignore = "requires local numbered recordings and a baseline path"]
fn compare_position_traces() {
    let paths = env::var_os("SHIORI_TRACES").expect("set SHIORI_TRACES");
    let baseline = PathBuf::from(env::var_os("SHIORI_BASELINE").expect("set SHIORI_BASELINE"));
    let mut current = BTreeMap::new();
    for path in env::split_paths(&paths) {
        let bytes = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let hash = format!("{:x}", Sha256::digest(&bytes));
        let Inputs { source, drawn, images } = read_inputs(&bytes)
            .unwrap_or_else(|reason| panic!("{}: {reason}", path.display()));
        let mut rows = Rows::new();
        let summary = score_rows(&source, &drawn, &images, |counter, expected, actual| {
            assert!(
                rows.insert((counter, expected), actual).is_none(),
                "ambiguous source row"
            );
        })
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(!rows.is_empty());
        println!("{} {summary}", path.display());
        assert!(
            current.insert(hash, (path, rows)).is_none(),
            "duplicate trace"
        );
    }
    assert!(!current.is_empty(), "empty trace set");
    if env::var("SHIORI_CREATE_BASELINE").as_deref() == Ok("1") {
        let snapshots: Vec<_> = current
            .into_iter()
            .map(|(sha256, (_, rows))| Snapshot {
                sha256,
                rows: rows.into_iter().collect(),
            })
            .collect();
        let file = fs::File::create_new(baseline).expect("use a new baseline path");
        serde_json::to_writer(file, &snapshots).unwrap();
        return;
    }
    let snapshots: Vec<Snapshot> = serde_json::from_slice(&fs::read(baseline).unwrap()).unwrap();
    let mut errors = 0;
    for snapshot in snapshots {
        let (path, after) = current
            .remove(&snapshot.sha256)
            .expect("missing or changed trace");
        let before = snapshot.rows.into_iter().collect();
        let changes = compare(&path.to_string_lossy(), &before, &after);
        println!("{} {changes:?}", path.display());
        errors += changes.new_errors;
    }
    assert!(current.is_empty(), "extra traces outside baseline");
    assert_eq!(errors, 0, "new incorrect assignments");
}
