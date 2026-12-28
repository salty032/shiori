use std::collections::HashMap;

use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection};

use crate::types::{ImageTag, ImageTagSource, ImageTagsEntry, JsInt, TagWithCount};

const UPSERT_IMAGE_TAG: &str = "INSERT INTO image_tags (image_id, tag_id, source) VALUES (?, ?, ?)
     ON CONFLICT(image_id, tag_id) DO UPDATE SET source='manual' WHERE excluded.source='manual'";

pub fn parse_tag_source(s: &str) -> ImageTagSource {
    if s.eq_ignore_ascii_case("ai") {
        ImageTagSource::Ai
    } else {
        ImageTagSource::Manual
    }
}

fn source_str(src: ImageTagSource) -> &'static str {
    match src {
        ImageTagSource::Manual => "manual",
        ImageTagSource::Ai => "ai",
    }
}

pub fn prune_orphan_tags(conn: &Connection) -> Result<(), String> {
    conn.execute(
        "DELETE FROM tags WHERE id NOT IN (SELECT DISTINCT tag_id FROM image_tags)",
        [],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn normalize_new_tag_name(raw: &str) -> Option<String> {
    let trimmed: String = raw.trim().to_lowercase().chars().take(64).collect();
    let normalized = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_");
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

pub fn add_tag(
    conn: &mut Connection,
    image_id: i64,
    tag_name: &str,
    source: ImageTagSource,
) -> Result<(), String> {
    let Some(clean) = normalize_new_tag_name(tag_name) else {
        return Ok(());
    };
    let clean = clean.as_str();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let exists: bool = tx
        .query_row("SELECT 1 FROM images WHERE id = ?", [image_id], |_| Ok(true))
        .unwrap_or(false);
    if !exists {
        return Ok(());
    }
    tx.execute("INSERT OR IGNORE INTO tags (name) VALUES (?)", [clean])
        .map_err(|e| e.to_string())?;
    let tag_id: i64 = tx
        .query_row("SELECT id FROM tags WHERE name = ?", [clean], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    tx.execute(UPSERT_IMAGE_TAG, params![image_id, tag_id, source_str(source)])
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())
}

const MAX_TAG_LOOKUP_CHARS: usize = 100;

fn normalize_lookup_tag_name(raw: &str) -> Option<String> {
    let trimmed: String = raw.trim().chars().take(MAX_TAG_LOOKUP_CHARS).collect();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

pub fn remove_tag(conn: &mut Connection, image_id: i64, tag_name: &str) -> Result<(), String> {
    let Some(clean) = normalize_lookup_tag_name(tag_name) else {
        return Ok(());
    };
    let clean = clean.as_str();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let tag_id: Option<i64> = tx
        .query_row("SELECT id FROM tags WHERE name = ?", [clean], |r| r.get(0))
        .ok();
    if let Some(tid) = tag_id {
        tx.execute(
            "DELETE FROM image_tags WHERE image_id = ? AND tag_id = ?",
            params![image_id, tid],
        )
        .map_err(|e| e.to_string())?;
        prune_orphan_tags(&tx)?;
    }
    tx.commit().map_err(|e| e.to_string())
}

pub fn add_tag_bulk(
    conn: &mut Connection,
    image_ids: &[i64],
    tag_name: &str,
    source: ImageTagSource,
) -> Result<(), String> {
    let Some(clean) = normalize_new_tag_name(tag_name) else {
        return Ok(());
    };
    if image_ids.is_empty() {
        return Ok(());
    }
    let clean = clean.as_str();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    tx.execute("INSERT OR IGNORE INTO tags (name) VALUES (?)", [clean])
        .map_err(|e| e.to_string())?;
    let tag_id: i64 = tx
        .query_row("SELECT id FROM tags WHERE name = ?", [clean], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    {
        let mut check = tx
            .prepare("SELECT 1 FROM images WHERE id = ?")
            .map_err(|e| e.to_string())?;
        let mut upsert = tx
            .prepare(UPSERT_IMAGE_TAG)
            .map_err(|e| e.to_string())?;
        for &id in image_ids {
            if check.exists([id]).unwrap_or(false) {
                upsert
                    .execute(params![id, tag_id, source_str(source)])
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    tx.commit().map_err(|e| e.to_string())
}

pub fn remove_tag_bulk(
    conn: &mut Connection,
    image_ids: &[i64],
    tag_name: &str,
) -> Result<(), String> {
    let Some(clean) = normalize_lookup_tag_name(tag_name) else {
        return Ok(());
    };
    if image_ids.is_empty() {
        return Ok(());
    }
    let clean = clean.as_str();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let tag_id: Option<i64> = tx
        .query_row("SELECT id FROM tags WHERE name = ?", [clean], |r| r.get(0))
        .ok();
    if let Some(tid) = tag_id {
        {
            let mut del = tx
                .prepare("DELETE FROM image_tags WHERE image_id = ? AND tag_id = ?")
                .map_err(|e| e.to_string())?;
            for &id in image_ids {
                del.execute(params![id, tid]).map_err(|e| e.to_string())?;
            }
        }
        prune_orphan_tags(&tx)?;
    }
    tx.commit().map_err(|e| e.to_string())
}

pub fn remove_tag_from_all(conn: &mut Connection, tag_name: &str) -> Result<i32, String> {
    let Some(clean) = normalize_lookup_tag_name(tag_name) else {
        return Ok(0);
    };
    let clean = clean.as_str();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let tag_id: Option<i64> = tx
        .query_row("SELECT id FROM tags WHERE name = ?", [clean], |r| r.get(0))
        .ok();
    let Some(tid) = tag_id else {
        return Ok(0);
    };
    let changes = tx
        .execute("DELETE FROM image_tags WHERE tag_id = ?", [tid])
        .map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM tags WHERE id = ? AND id NOT IN (SELECT DISTINCT tag_id FROM image_tags)",
        [tid],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(changes.min(i32::MAX as usize) as i32)
}

/// Inserts multiple tags for a single image in one transaction, matching `db-tags.ts` (`addTagsBulk`).
/// Checks that the image still exists inside the same transaction so asynchronous auto-tagging
/// never raises an FK error after a concurrent deletion, and preserves raw AI tag names verbatim
/// (without truncating to the 64-char manual input limit).
pub fn add_tags_bulk_for_image(
    conn: &mut Connection,
    image_id: i64,
    tags_list: &[ImageTag],
) -> Result<(), String> {
    if tags_list.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    insert_tags(&tx, image_id, tags_list)?;
    tx.commit().map_err(|e| e.to_string())
}

pub(super) fn insert_tags(tx: &Connection, image_id: i64, tags_list: &[ImageTag]) -> Result<(), String> {
    if tags_list.is_empty() { return Ok(()); }
    let exists: bool = tx
        .query_row("SELECT EXISTS(SELECT 1 FROM images WHERE id = ?)", [image_id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if !exists {
        return Ok(());
    }
    {
        let mut insert_tag = tx
            .prepare("INSERT OR IGNORE INTO tags (name) VALUES (?)")
            .map_err(|e| e.to_string())?;
        let mut get_tag = tx
            .prepare("SELECT id FROM tags WHERE name = ?")
            .map_err(|e| e.to_string())?;
        let mut upsert = tx
            .prepare(UPSERT_IMAGE_TAG)
            .map_err(|e| e.to_string())?;
        for tag in tags_list {
            let name = tag.name.trim();
            if name.is_empty() {
                continue;
            }
            insert_tag.execute([name]).map_err(|e| e.to_string())?;
            let tag_id: i64 = get_tag
                .query_row([name], |r| r.get(0))
                .map_err(|e| e.to_string())?;
            upsert
                .execute(params![image_id, tag_id, source_str(tag.source)])
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Deletes all AI-sourced image_tags across the library and prunes any resulting orphan tags,
/// matching `app/src/main/db/db-tags.ts` (`deleteAllAiTags`). Manual tags are untouched.
pub fn delete_all_ai_tags(conn: &mut Connection) -> Result<i32, String> {
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let changes = tx
        .execute("DELETE FROM image_tags WHERE source = 'ai'", [])
        .map_err(|e| e.to_string())?;
    prune_orphan_tags(&tx)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(changes.min(i32::MAX as usize) as i32)
}

const LIST_ALL_TAGS_WITH_AI_SQL: &str = "SELECT t.name,
        CASE WHEN MAX(CASE WHEN s.source = 'manual' THEN 1 ELSE 0 END) > 0 THEN 'manual' ELSE 'ai' END AS src,
        SUM(s.cnt) AS cnt
 FROM (
   SELECT tag_id, source, COUNT(*) AS cnt
   FROM image_tags
   GROUP BY source, tag_id
 ) s
 JOIN tags t ON t.id = s.tag_id
 GROUP BY t.id
 ORDER BY (src = 'manual') DESC, cnt DESC, t.name ASC";

pub fn list_all_tags(conn: &Connection, include_ai: bool) -> Result<Vec<TagWithCount>, String> {
    let sql = if include_ai {
        // Aggregate per (source, tag_id) first so SQLite scans the covering index
        // `idx_image_tags_src_tag(source, tag_id)` without table lookups per row.
        LIST_ALL_TAGS_WITH_AI_SQL
    } else {
        "SELECT t.name, 'manual' AS src, COUNT(*) AS cnt
         FROM image_tags it
         JOIN tags t ON t.id = it.tag_id
         WHERE it.source = 'manual'
         GROUP BY t.id
         ORDER BY cnt DESC, t.name ASC"
    };
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            let src: String = r.get(1)?;
            let cnt: i64 = r.get(2)?;
            Ok(TagWithCount {
                name: r.get(0)?,
                source: parse_tag_source(&src),
                count: cnt.min(i64::from(i32::MAX)) as i32,
            })
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| e.to_string())?);
    }
    Ok(out)
}

pub fn get_image_tags(conn: &Connection, image_id: i64) -> Result<Vec<ImageTag>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT t.name, it.source
             FROM image_tags it
             JOIN tags t ON t.id = it.tag_id
             WHERE it.image_id = ?
             ORDER BY (it.source = 'manual') DESC, t.name ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([image_id], |r| {
            let src: String = r.get(1)?;
            Ok(ImageTag {
                name: r.get(0)?,
                source: parse_tag_source(&src),
            })
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| e.to_string())?);
    }
    Ok(out)
}

pub fn get_image_tags_bulk(conn: &Connection, ids: &[i64]) -> Result<Vec<ImageTagsEntry>, String> {
    let mut seen = std::collections::HashSet::new();
    let unique_ids: Vec<i64> = ids
        .iter()
        .copied()
        .filter(|&id| id > 0 && seen.insert(id))
        .collect();
    if unique_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut grouped: HashMap<i64, Vec<ImageTag>> = HashMap::new();
    for &id in &unique_ids {
        grouped.entry(id).or_default();
    }

    let placeholders = vec!["?"; unique_ids.len()].join(",");
    let sql = format!(
        "SELECT it.image_id, t.name, it.source
         FROM image_tags it
         JOIN tags t ON t.id = it.tag_id
         WHERE it.image_id IN ({placeholders})
         ORDER BY (it.source = 'manual') DESC, t.name ASC"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let params: Vec<Value> = unique_ids.iter().map(|&id| Value::Integer(id)).collect();
    let rows = stmt
        .query_map(params_from_iter(params), |r| {
            let src: String = r.get(2)?;
            Ok((
                r.get::<_, i64>(0)?,
                ImageTag {
                    name: r.get(1)?,
                    source: parse_tag_source(&src),
                },
            ))
        })
        .map_err(|e| e.to_string())?;
    for r in rows {
        let (id, tag) = r.map_err(|e| e.to_string())?;
        grouped.entry(id).or_default().push(tag);
    }

    Ok(unique_ids
        .into_iter()
        .map(|image_id| ImageTagsEntry {
            image_id: JsInt(image_id),
            tags: grouped.get(&image_id).cloned().unwrap_or_default(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::init_database;
    use tempfile::tempdir;

    fn open_test_conn() -> (tempfile::TempDir, Connection) {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("Shiori.db");
        let mut conn = Connection::open(&db_path).unwrap();
        init_database(&mut conn, &db_path).unwrap();
        (dir, conn)
    }

    fn seed_images(conn: &Connection, count: i64) {
        for i in 1..=count {
            conn.execute(
                "INSERT INTO images (id, filepath, captured_at) VALUES (?, ?, ?)",
                params![i, format!("C:\\cap\\{i}.png"), 1_750_000_000_000i64 + i],
            )
            .unwrap();
        }
    }

    fn legacy_list_all_tags_true(conn: &Connection) -> Vec<TagWithCount> {
        let mut stmt = conn
            .prepare(
                "SELECT t.name,
                        CASE WHEN MAX(CASE WHEN it.source = 'manual' THEN 1 ELSE 0 END) > 0 THEN 'manual' ELSE 'ai' END AS src,
                        COUNT(*) AS cnt
                 FROM image_tags it
                 JOIN tags t ON t.id = it.tag_id
                 GROUP BY t.id
                 ORDER BY (src = 'manual') DESC, cnt DESC, t.name ASC",
            )
            .unwrap();
        stmt.query_map([], |r| {
            let src: String = r.get(1)?;
            let cnt: i64 = r.get(2)?;
            Ok(TagWithCount {
                name: r.get(0)?,
                source: parse_tag_source(&src),
                count: cnt as i32,
            })
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    }

    #[test]
    fn list_all_tags_true_preserves_mixed_classification_counts_and_order() {
        let (_dir, mut conn) = open_test_conn();
        seed_images(&conn, 5);

        // mixed_high: 1 manual + 3 ai = 4 total -> classified as manual, first by count
        add_tag(&mut conn, 1, "mixed_high", ImageTagSource::Manual).unwrap();
        for id in 2..=4 {
            add_tag(&mut conn, id, "mixed_high", ImageTagSource::Ai).unwrap();
        }
        // manual_tie_b & mixed_tie_a: both count=2 -> alphabetical tie-break ("mixed_tie_a" before "manual_tie_b" is false; "manual_tie_b" < "mixed_tie_a")
        add_tag(&mut conn, 1, "manual_tie_b", ImageTagSource::Manual).unwrap();
        add_tag(&mut conn, 2, "manual_tie_b", ImageTagSource::Manual).unwrap();
        add_tag(&mut conn, 3, "mixed_tie_a", ImageTagSource::Manual).unwrap();
        add_tag(&mut conn, 4, "mixed_tie_a", ImageTagSource::Ai).unwrap();
        // ai_only_top: 5 ai -> stays after all manual/mixed tags despite highest count
        for id in 1..=5 {
            add_tag(&mut conn, id, "ai_only_top", ImageTagSource::Ai).unwrap();
        }
        // ai_tie_b & ai_tie_a: both 2 ai -> alphabetical tie-break
        add_tag(&mut conn, 1, "ai_tie_b", ImageTagSource::Ai).unwrap();
        add_tag(&mut conn, 2, "ai_tie_b", ImageTagSource::Ai).unwrap();
        add_tag(&mut conn, 3, "ai_tie_a", ImageTagSource::Ai).unwrap();
        add_tag(&mut conn, 4, "ai_tie_a", ImageTagSource::Ai).unwrap();
        // orphan tag must not appear
        conn.execute("INSERT INTO tags (name) VALUES ('orphan')", []).unwrap();

        let actual = list_all_tags(&conn, true).unwrap();
        let expected = legacy_list_all_tags_true(&conn);
        fn to_tuples(rows: &[TagWithCount]) -> Vec<(&str, ImageTagSource, i32)> {
            rows.iter()
                .map(|r| (r.name.as_str(), r.source, r.count))
                .collect()
        }

        assert_eq!(
            to_tuples(&actual),
            vec![
                ("mixed_high", ImageTagSource::Manual, 4),
                ("manual_tie_b", ImageTagSource::Manual, 2),
                ("mixed_tie_a", ImageTagSource::Manual, 2),
                ("ai_only_top", ImageTagSource::Ai, 5),
                ("ai_tie_a", ImageTagSource::Ai, 2),
                ("ai_tie_b", ImageTagSource::Ai, 2),
            ]
        );
        assert_eq!(to_tuples(&actual), to_tuples(&expected));

        // include_ai=false still counts only manual rows for mixed tags
        let manual_only = list_all_tags(&conn, false).unwrap();
        assert_eq!(
            to_tuples(&manual_only),
            vec![
                ("manual_tie_b", ImageTagSource::Manual, 2),
                ("mixed_high", ImageTagSource::Manual, 1),
                ("mixed_tie_a", ImageTagSource::Manual, 1),
            ]
        );
    }

    #[test]
    fn list_all_tags_true_uses_covering_src_tag_index() {
        let (_dir, conn) = open_test_conn();
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {LIST_ALL_TAGS_WITH_AI_SQL}"))
            .unwrap()
            .query_map([], |r| r.get(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();

        assert!(
            plan.iter()
                .any(|line| line.contains("COVERING INDEX idx_image_tags_src_tag")),
            "expected covering index idx_image_tags_src_tag in query plan, got: {plan:?}"
        );
    }
}
