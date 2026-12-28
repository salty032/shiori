use std::collections::HashSet;

use serde_json::Value;

const TIMESHEET_TRACKS: i64 = 7;
const MAX_TIMESHEET_VALUE: usize = 8;
const MAX_MARKS: usize = 5000;

const TOEI_SYMBOLS: &[&str] = &["SYMBOL_TICK_1", "SYMBOL_TICK_2", "SYMBOL_NULL_CELL"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct TimesheetMark {
    frame: i64,
    track: i64,
    value: String,
}

fn normalize_timesheet_value(raw: &str) -> String {
    if TOEI_SYMBOLS.contains(&raw) {
        return raw.to_string();
    }
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(MAX_TIMESHEET_VALUE)
        .collect()
}

/// Validates and re-encodes timesheet JSON identically to `app/src/shared/timesheet.ts`
/// (`encodeTimesheet(decodeTimesheet(raw))`).
pub fn sanitize_timesheet_json(raw: &str) -> String {
    sanitize_timesheet_json_inner(raw, None)
}

/// Do not open a partially decoded sheet for editing. Saving that view would
/// permanently overwrite the rows the decoder skipped.
pub fn validate_marks(raw: &str) -> Result<(), String> {
    let rows: Vec<Value> = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    let clean: Vec<Value> = serde_json::from_str(&sanitize_timesheet_json(raw)).map_err(|e| e.to_string())?;
    if rows.len() != clean.len() || rows.iter().any(|row| {
        row.get(1).is_some_and(|v| v.as_str().is_none_or(|s| normalize_timesheet_value(s) != s))
    }) {
        return Err("Timesheet would lose entries during decoding".into());
    }
    Ok(())
}

/// Same as `sanitize_timesheet_json` but drops marks with `frame >= max_frames`
/// (used by library share import matching `ipc-share.ts:289`).
pub fn sanitize_timesheet_json_max_frame(raw: &str, max_frames: usize) -> String {
    sanitize_timesheet_json_inner(raw, Some(max_frames as i64))
}

fn sanitize_timesheet_json_inner(raw: &str, max_frames: Option<i64>) -> String {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return "[]".to_string();
    };

    let mut seen: HashSet<(i64, i64)> = HashSet::new();
    let mut marks: Vec<TimesheetMark> = Vec::new();

    for item in items {
        let Value::Array(row) = item else {
            continue;
        };
        let Some(frame) = row.first().and_then(exact_nonneg_int) else {
            continue;
        };
        if let Some(limit) = max_frames {
            if frame >= limit {
                continue;
            }
        }
        let track = match row.get(3) {
            None => 0,
            Some(v) => match exact_nonneg_int(v) {
                Some(t) if t < TIMESHEET_TRACKS => t,
                _ => continue,
            },
        };
        if !seen.insert((track, frame)) {
            continue;
        }
        let value = row
            .get(1)
            .and_then(Value::as_str)
            .map(normalize_timesheet_value)
            .unwrap_or_default();

        marks.push(TimesheetMark {
            frame,
            track,
            value,
        });
    }

    marks.sort_by_key(|m| (m.frame, m.track));
    marks.truncate(MAX_MARKS);

    let encoded: Vec<Value> = marks
        .into_iter()
        .map(|m| {
            let mut arr: Vec<Value> = vec![
                Value::from(m.frame),
                Value::from(m.value),
                Value::from(""),
            ];
            if m.track > 0 {
                arr.push(Value::from(m.track));
            }
            while arr.len() > 1 && arr.last().and_then(Value::as_str) == Some("") {
                arr.pop();
            }
            Value::Array(arr)
        })
        .collect();

    serde_json::to_string(&encoded).unwrap_or_else(|_| "[]".to_string())
}

// Marks refer to source rows, including missed rows. A recorded picture may
// represent several rows, and a seek can repeat the same media time.
pub(super) fn trimmed_marks(raw: &str, source_len: usize, kept: &[usize]) -> Result<String, String> {
    validate_marks(raw)?;
    let mut rows: Vec<Value> = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    let mut result = Vec::new();
    for mut row in rows.drain(..) {
        let old = row.get(0).and_then(exact_nonneg_int)
            .and_then(|n| usize::try_from(n).ok()).filter(|&n| n < source_len)
            .ok_or("Mark outside source frame table")?;
        if let Ok(new) = kept.binary_search(&old) {
            row[0] = Value::from(new);
            result.push(row);
        }
    }
    serde_json::to_string(&result).map_err(|e| e.to_string())
}

fn exact_nonneg_int(v: &Value) -> Option<i64> {
    if let Some(i) = v.as_i64() {
        if i >= 0 {
            return Some(i);
        }
    } else if let Some(f) = v.as_f64() {
        if f.is_finite() && f >= 0.0 && f.fract() == 0.0 {
            return Some(f as i64);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_treat_damaged_or_partial_sheets_as_empty_edits() {
        for raw in ["bad", "null", "[[1],false]", "[[1],[1]]", "[[1,\"ABC!\"]]"] {
            assert!(validate_marks(raw).is_err());
        }
        assert!(validate_marks("[]").is_ok());
        assert!(validate_marks("[[1],[2,\"SYMBOL_TICK_1\",\"\",2]]").is_ok());
    }

    #[test]
    fn encodes_and_sorts_marks_matching_ts_implementation() {
        assert_eq!(sanitize_timesheet_json("[]"), "[]");
        assert_eq!(sanitize_timesheet_json("invalid"), "[]");
        assert_eq!(
            sanitize_timesheet_json(r#"[[10,"2A","",1],[0,""],[0,"dup"],[5,"SYMBOL_TICK_1"]]"#),
            r#"[[0],[5,"SYMBOL_TICK_1"],[10,"2A","",1]]"#
        );
    }

    #[test]
    fn rejects_invalid_tracks_and_strips_non_alphanumeric_values() {
        assert_eq!(
            sanitize_timesheet_json(r#"[[3,"12-ab!","",0],[4,"ok","",99],[5,"x","",null],[6,"y","",7],[7,"","メモ",3]]"#),
            r#"[[3,"12ab"],[7,"","",3]]"#
        );
        // Partial corruption recovery & all 3 Toei symbols preserved
        assert_eq!(
            sanitize_timesheet_json(r#"[[0],"x",[-1],[2.5],[7,"SYMBOL_TICK_2"],[8,"SYMBOL_NULL_CELL"]]"#),
            r#"[[0],[7,"SYMBOL_TICK_2"],[8,"SYMBOL_NULL_CELL"]]"#
        );
    }
}
