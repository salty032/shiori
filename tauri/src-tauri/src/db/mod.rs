pub mod normalize;
pub mod schema;
pub mod tags;
pub mod timesheet;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OpenFlags, Row};

use crate::db::normalize::{build_search_text, search_terms, url_host};
use crate::db::schema::init_database;
use crate::db::timesheet::sanitize_timesheet_json;
use crate::system::paths::AppPaths;
use crate::types::{
    ClipFrames, FiniteF64, ImageListRequest, ImageQuery, ImageRow, ImageSource, ImageTag,
    ImageTagSource, ImageTagsEntry, JsInt, MediaType, SortOrder, TagMode, TagWithCount,
};
use crate::video::ffmpeg::{get_frame_signatures, get_video_frame_pts};
use crate::video::frames::{
    apply_anime_gap_estimates, build_clip_frames, count_frame_table, decode_frames, encode_frames,
    find_clip_gaps, FrameCounts, FrameVerify, StoredFrame,
};
use crate::video::recorder::FramesVerifiedEvent;

const FTS_MIN_CHARS: usize = 3;
const MAX_MEMO_CHARS: usize = 5000;
const MAX_TITLE_CHARS: usize = 500;
const MAX_IMAGE_LIST_LIMIT: i32 = 200;
const DEFAULT_IMAGE_LIST_LIMIT: i32 = 50;
const MAX_TAGS_PER_FILTER: usize = 50;
const MAX_TAG_LOOKUP_CHARS: usize = 100;

const PUBLIC_IMAGE_COLUMNS: &str = "i.id, i.filepath, i.captured_at, i.original_captured_at, \
    i.title, i.current_time, i.url, i.memo, i.media_type, i.duration, i.fps, i.width, i.height, \
    i.uncaptured_frames, i.ambiguous_frames, i.source_frames, i.unreported_frames, \
    i.misaligned_frames, i.anime_missing_frames, i.thumb_path, i.source";

#[derive(Clone)]
pub struct ShioriDb {
    pub paths: AppPaths,
    pub backup_failed_on_init: bool,
    conn: Arc<Mutex<Connection>>,
    clip_frames_cache: Arc<Mutex<HashMap<i64, ClipFrames>>>,
}

impl ShioriDb {
    pub fn open(paths: AppPaths) -> Result<Self, String> {
        let mut conn = Connection::open_with_flags(
            &paths.db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("Failed to open DB ({}): {e}", paths.db_path.display()))?;

        let report = init_database(&mut conn, &paths.db_path)?;

        Ok(Self {
            paths,
            backup_failed_on_init: report.backup_failed,
            conn: Arc::new(Mutex::new(conn)),
            clip_frames_cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn is_open(&self) -> bool {
        self.paths.db_path.is_file()
    }

    fn build_where(q: &ImageQuery, params: &mut Vec<Value>) -> String {
        let mut clauses: Vec<String> = Vec::new();

        if let Some(ref ex) = q.exclude_ids {
            if !ex.is_empty() {
                let placeholders = vec!["?"; ex.len()].join(",");
                clauses.push(format!("i.id NOT IN ({placeholders})"));
                for &id in ex {
                    params.push(Value::Integer(id.0));
                }
            }
        }

        if let Some(ref search) = q.search {
            let terms = search_terms(search);
            let fts_terms: Vec<&str> = terms
                .iter()
                .filter(|t| t.chars().count() >= FTS_MIN_CHARS)
                .map(String::as_str)
                .collect();
            let like_terms: Vec<&str> = terms
                .iter()
                .filter(|t| t.chars().count() < FTS_MIN_CHARS)
                .map(String::as_str)
                .collect();

            if !fts_terms.is_empty() {
                let match_expr = fts_terms
                    .iter()
                    .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
                    .collect::<Vec<_>>()
                    .join(" AND ");
                clauses.push(
                    "i.id IN (SELECT rowid FROM images_fts_v2 WHERE images_fts_v2 MATCH ?)"
                        .to_string(),
                );
                params.push(Value::Text(match_expr));
            }

            for term in like_terms {
                let escaped = term
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                clauses.push("i.search_text LIKE ? ESCAPE '\\'".to_string());
                params.push(Value::Text(format!("%{escaped}%")));
            }
        }

        if let Some(after) = q.after {
            clauses.push("i.captured_at >= ?".to_string());
            params.push(Value::Integer(after.0));
        }

        if let Some(to_date) = q.to_date {
            clauses.push("i.captured_at < ?".to_string());
            params.push(Value::Integer(to_date.0));
        }

        if let Some(ref site) = q.site {
            if !site.is_empty() {
                clauses.push("i.host = ?".to_string());
                params.push(Value::Text(site.clone()));
            }
        }

        if let Some(mt) = q.media_type {
            match mt {
                MediaType::Video => clauses.push("i.media_type = 'video'".to_string()),
                MediaType::Image => {
                    clauses.push("(i.media_type IS NULL OR i.media_type = 'image')".to_string())
                }
            }
        }

        if let Some(ref tags) = q.tags {
            let mut seen = std::collections::HashSet::new();
            let clean_tags: Vec<String> = tags
                .iter()
                .map(|t| t.trim().chars().take(MAX_TAG_LOOKUP_CHARS).collect::<String>())
                .filter(|t| !t.is_empty() && seen.insert(t.clone()))
                .take(MAX_TAGS_PER_FILTER)
                .collect();
            if !clean_tags.is_empty() {
                let placeholders = vec!["?"; clean_tags.len()].join(", ");
                if q.tag_mode == Some(TagMode::Or) {
                    clauses.push(format!(
                        "i.id IN (SELECT DISTINCT it.image_id FROM image_tags it JOIN tags t ON t.id = it.tag_id WHERE t.name IN ({placeholders}))"
                    ));
                    for tag in clean_tags {
                        params.push(Value::Text(tag));
                    }
                } else {
                    clauses.push(format!(
                        "i.id IN (SELECT it.image_id FROM image_tags it JOIN tags t ON t.id = it.tag_id WHERE t.name IN ({placeholders}) GROUP BY it.image_id HAVING COUNT(DISTINCT t.name) = ?)"
                    ));
                    let len = clean_tags.len() as i64;
                    for tag in clean_tags {
                        params.push(Value::Text(tag));
                    }
                    params.push(Value::Integer(len));
                }
            }
        }

        if clauses.is_empty() {
            "1=1".to_string()
        } else {
            clauses.join(" AND ")
        }
    }

    pub fn list_images(&self, req: &ImageListRequest) -> Result<Vec<ImageRow>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut params: Vec<Value> = Vec::new();
        let mut where_sql = Self::build_where(&req.as_query(), &mut params);
        let sort = req.sort_order.unwrap_or(SortOrder::DateDesc);

        if sort != SortOrder::Random {
            if let Some(before) = req.before {
                let asc = sort == SortOrder::DateAsc;
                if let Some(before_id) = req.before_id {
                    if asc {
                        where_sql.push_str(
                            " AND (i.captured_at > ? OR (i.captured_at = ? AND i.id > ?))",
                        );
                    } else {
                        where_sql.push_str(
                            " AND (i.captured_at < ? OR (i.captured_at = ? AND i.id < ?))",
                        );
                    }
                    params.push(Value::Integer(before.0));
                    params.push(Value::Integer(before.0));
                    params.push(Value::Integer(before_id.0));
                } else if asc {
                    where_sql.push_str(" AND i.captured_at > ?");
                    params.push(Value::Integer(before.0));
                } else {
                    where_sql.push_str(" AND i.captured_at < ?");
                    params.push(Value::Integer(before.0));
                }
            }
        }

        let order_sql = match sort {
            SortOrder::DateAsc => "ORDER BY i.captured_at ASC, i.id ASC",
            SortOrder::Random => "ORDER BY RANDOM()",
            SortOrder::DateDesc => "ORDER BY i.captured_at DESC, i.id DESC",
        };

        let limit: i64 = if sort == SortOrder::Random {
            5000
        } else {
            i64::from(
                req.limit
                    .unwrap_or(DEFAULT_IMAGE_LIST_LIMIT)
                    .clamp(1, MAX_IMAGE_LIST_LIMIT),
            )
        };
        params.push(Value::Integer(limit));

        let sql = format!(
            "SELECT {PUBLIC_IMAGE_COLUMNS} FROM images i WHERE {where_sql} {order_sql} LIMIT ?"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params_from_iter(params), row_to_image)
            .map_err(|e| e.to_string())?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn count_images(&self, query: &ImageQuery) -> Result<i32, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut params: Vec<Value> = Vec::new();
        let where_sql = Self::build_where(query, &mut params);
        let sql = format!("SELECT COUNT(*) FROM images i WHERE {where_sql}");
        let count: i64 = conn
            .query_row(&sql, params_from_iter(params), |r| r.get(0))
            .map_err(|e| e.to_string())?;
        Ok(count.min(i64::from(i32::MAX)) as i32)
    }

    pub fn count_by_media_type(&self) -> Result<(i32, i32), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let images: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM images WHERE media_type IS NULL OR media_type = 'image'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let videos: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM images WHERE media_type = 'video'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok((
            images.min(i64::from(i32::MAX)) as i32,
            videos.min(i64::from(i32::MAX)) as i32,
        ))
    }

    pub fn list_all_images(&self, query: &ImageQuery) -> Result<Vec<ImageRow>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut params: Vec<Value> = Vec::new();
        let where_sql = Self::build_where(query, &mut params);
        let sql = format!(
            "SELECT {PUBLIC_IMAGE_COLUMNS} FROM images i WHERE {where_sql} ORDER BY i.captured_at DESC, i.id DESC LIMIT 5000"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params_from_iter(params), row_to_image)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn list_sites(&self) -> Result<Vec<String>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT DISTINCT host FROM images WHERE host IS NOT NULL AND host != '' ORDER BY host ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn get_image(&self, id: i64) -> Result<Option<ImageRow>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let sql = format!("SELECT {PUBLIC_IMAGE_COLUMNS} FROM images i WHERE i.id = ?");
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([id], row_to_image)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    pub fn insert_image(
        &self,
        filepath: &str,
        captured_at: i64,
        title: Option<&str>,
        current_time: Option<f64>,
        url: Option<&str>,
        width: Option<i32>,
        height: Option<i32>,
        media_type: &str,
        thumb_path: Option<&str>,
    ) -> Result<i64, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let host = url.and_then(url_host);
        let search_text = build_search_text(title, None);
        conn.execute(
            "INSERT INTO images (filepath, captured_at, original_captured_at, title, current_time, url, width, height, memo, media_type, duration, fps, thumb_path, host, source, search_text)
             VALUES (?, ?, NULL, ?, ?, ?, ?, ?, NULL, ?, NULL, NULL, ?, ?, 'capture', ?)",
            params![
                filepath,
                captured_at,
                title,
                current_time,
                url,
                width,
                height,
                media_type,
                thumb_path,
                host,
                search_text
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_video_clip(
        &self,
        filepath: &str,
        captured_at: i64,
        title: Option<&str>,
        current_time: Option<f64>,
        url: Option<&str>,
        width: Option<i32>,
        height: Option<i32>,
        duration: Option<f64>,
        fps: Option<f64>,
        thumb_path: Option<&str>,
    ) -> Result<i64, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let host = url.and_then(url_host);
        let search_text = build_search_text(title, None);
        conn.execute(
            "INSERT INTO images (filepath, captured_at, original_captured_at, title, current_time, url, width, height, memo, media_type, duration, fps, thumb_path, host, source, search_text)
             VALUES (?, ?, NULL, ?, ?, ?, ?, ?, NULL, 'video', ?, ?, ?, ?, 'capture', ?)",
            params![
                filepath,
                captured_at,
                title,
                current_time,
                url,
                width,
                height,
                duration,
                fps,
                thumb_path,
                host,
                search_text
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    pub fn save_video_frames_and_counts(
        &self,
        image_id: i64,
        frames: &[StoredFrame],
        counts: FrameCounts,
        ambiguous: Option<i32>,
    ) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let encoded = encode_frames(frames);
        tx.execute(
            "INSERT OR REPLACE INTO video_frames (image_id, data) VALUES (?, ?)",
            params![image_id, encoded],
        )
        .map_err(|e| e.to_string())?;

        if let Some(amb) = ambiguous {
            tx.execute(
                "UPDATE images
                 SET uncaptured_frames = ?,
                     ambiguous_frames = ?,
                     source_frames = ?,
                     unreported_frames = ?,
                     misaligned_frames = ?,
                     anime_missing_frames = ?
                 WHERE id = ?",
                params![
                    counts.uncaptured,
                    amb,
                    counts.source_frames,
                    counts.unreported,
                    counts.misaligned,
                    counts.anime_missing,
                    image_id
                ],
            )
            .map_err(|e| e.to_string())?;
        } else {
            tx.execute(
                "UPDATE images
                 SET uncaptured_frames = ?,
                     source_frames = ?,
                     unreported_frames = ?,
                     misaligned_frames = ?,
                     anime_missing_frames = ?
                 WHERE id = ?",
                params![
                    counts.uncaptured,
                    counts.source_frames,
                    counts.unreported,
                    counts.misaligned,
                    counts.anime_missing,
                    image_id
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn mark_video_frames_unusable(
        &self,
        image_id: i64,
        reason: &str,
        raw_frames: &[StoredFrame],
    ) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let frames_val: serde_json::Value =
            serde_json::from_str(&encode_frames(raw_frames)).unwrap_or(serde_json::Value::Array(vec![]));
        let wrapped = serde_json::json!({
            "unusable": reason,
            "frames": frames_val,
        })
        .to_string();
        tx.execute(
            "INSERT OR REPLACE INTO video_frames (image_id, data) VALUES (?, ?)",
            params![image_id, wrapped],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE images
             SET uncaptured_frames = NULL,
                 ambiguous_frames = NULL,
                 source_frames = NULL,
                 unreported_frames = NULL,
                 misaligned_frames = NULL,
                 anime_missing_frames = NULL
             WHERE id = ?",
            params![image_id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn invalidate_clip_frames_cache(&self, image_id: i64) {
        if let Ok(mut cache) = self.clip_frames_cache.lock() {
            cache.remove(&image_id);
        }
    }

    pub fn list_images_missing_thumb(&self) -> Result<Vec<(i64, String, Option<String>)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, filepath, media_type FROM images
                 WHERE thumb_path IS NULL
                 ORDER BY captured_at DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn list_images_for_thumb_check(
        &self,
    ) -> Result<Vec<(i64, String, Option<String>, Option<String>)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, filepath, thumb_path, media_type FROM images
                 ORDER BY captured_at DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn set_thumb_path(&self, id: i64, thumb_path: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE images SET thumb_path = ? WHERE id = ?",
            params![thumb_path, id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_referenced_paths(&self) -> Result<Vec<(String, Option<String>)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT filepath, thumb_path FROM images")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn update_image_title(&self, id: i64, raw_title: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let trimmed: String = raw_title.trim().chars().take(MAX_TITLE_CHARS).collect();
        let title_opt = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.as_str())
        };
        let memo: Option<String> = conn
            .query_row("SELECT memo FROM images WHERE id = ?", [id], |r| r.get(0))
            .ok()
            .flatten();
        let search_text = build_search_text(title_opt, memo.as_deref());
        conn.execute(
            "UPDATE images SET title = ?, search_text = ? WHERE id = ?",
            params![title_opt, search_text, id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn update_image_memo(&self, id: i64, raw_memo: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let trimmed: String = raw_memo.trim().chars().take(MAX_MEMO_CHARS).collect();
        let memo_opt = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.as_str())
        };
        let title: Option<String> = conn
            .query_row("SELECT title FROM images WHERE id = ?", [id], |r| r.get(0))
            .ok()
            .flatten();
        let search_text = build_search_text(title.as_deref(), memo_opt);
        conn.execute(
            "UPDATE images SET memo = ?, search_text = ? WHERE id = ?",
            params![memo_opt, search_text, id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_images_bulk(&self, ids: &[i64]) -> Result<Vec<(i64, String, Option<String>)>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        let mut deleted_rows: Vec<(i64, String, Option<String>)> = Vec::new();
        {
            let mut get_stmt = tx
                .prepare("SELECT filepath, thumb_path FROM images WHERE id = ?")
                .map_err(|e| e.to_string())?;
            let mut del_tags = tx
                .prepare("DELETE FROM image_tags WHERE image_id = ?")
                .map_err(|e| e.to_string())?;
            let mut del_img = tx
                .prepare("DELETE FROM images WHERE id = ?")
                .map_err(|e| e.to_string())?;

            for &id in ids {
                let row: Option<(String, Option<String>)> = get_stmt
                    .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .ok();
                if let Some((filepath, thumb_path)) = row {
                    del_tags.execute([id]).map_err(|e| e.to_string())?;
                    del_img.execute([id]).map_err(|e| e.to_string())?;
                    deleted_rows.push((id, filepath, thumb_path));
                }
            }
        }
        tags::prune_orphan_tags(&tx)?;
        tx.commit().map_err(|e| e.to_string())?;

        if let Ok(mut cache) = self.clip_frames_cache.lock() {
            for (id, _, _) in &deleted_rows {
                cache.remove(id);
            }
        }

        Ok(deleted_rows)
    }

    // ── Tags ──

    pub fn list_all_tags(&self, include_ai: bool) -> Result<Vec<TagWithCount>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        tags::list_all_tags(&conn, include_ai)
    }

    pub fn get_image_tags(&self, image_id: i64) -> Result<Vec<ImageTag>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        tags::get_image_tags(&conn, image_id)
    }

    pub fn get_image_tags_bulk(&self, ids: &[i64]) -> Result<Vec<ImageTagsEntry>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        tags::get_image_tags_bulk(&conn, ids)
    }

    pub fn add_tag(&self, image_id: i64, tag_name: &str, source: ImageTagSource) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        tags::add_tag(&mut conn, image_id, tag_name, source)
    }

    pub fn remove_tag(&self, image_id: i64, tag_name: &str) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        tags::remove_tag(&mut conn, image_id, tag_name)
    }

    pub fn add_tag_bulk(
        &self,
        image_ids: &[i64],
        tag_name: &str,
        source: ImageTagSource,
    ) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        tags::add_tag_bulk(&mut conn, image_ids, tag_name, source)
    }

    pub fn remove_tag_bulk(&self, image_ids: &[i64], tag_name: &str) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        tags::remove_tag_bulk(&mut conn, image_ids, tag_name)
    }

    pub fn remove_tag_from_all(&self, tag_name: &str) -> Result<i32, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        tags::remove_tag_from_all(&mut conn, tag_name)
    }

    // ── Timesheets ──

    pub fn get_timesheet(&self, image_id: i64) -> Result<Option<String>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT data FROM timesheets WHERE image_id = ?")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([image_id], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    pub fn save_timesheet(&self, image_id: i64, raw_data: &str) -> Result<(), String> {
        let clean = sanitize_timesheet_json(raw_data);
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if clean == "[]" {
            conn.execute("DELETE FROM timesheets WHERE image_id = ?", [image_id])
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
        let exists: bool = conn
            .query_row("SELECT 1 FROM images WHERE id = ?", [image_id], |_| Ok(true))
            .unwrap_or(false);
        if !exists {
            return Ok(());
        }
        conn.execute(
            "INSERT OR REPLACE INTO timesheets (image_id, data) VALUES (?, ?)",
            params![image_id, clean],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ── Media resolution & clip frames ──

    pub fn resolve_media_path(&self, id: i64, kind: &str, allowed_bases: &[PathBuf]) -> Option<PathBuf> {
        let (filepath, thumb_path): (String, Option<String>) = {
            let conn = self.conn.lock().ok()?;
            conn.query_row(
                "SELECT filepath, thumb_path FROM images WHERE id = ?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()?
        };

        if kind == "thumb" {
            if let Some(tp) = thumb_path {
                if let Some(safe) = self.paths.resolve_safe_media_path(Path::new(&tp), allowed_bases) {
                    return Some(safe);
                }
            }
        }
        self.paths
            .resolve_safe_media_path(Path::new(&filepath), allowed_bases)
    }

    pub fn get_clip_frames(
        &self,
        image_id: i64,
        ffmpeg_path: &Path,
        allowed_bases: &[PathBuf],
    ) -> (ClipFrames, Option<FramesVerifiedEvent>) {
        if let Ok(cache) = self.clip_frames_cache.lock() {
            if let Some(hit) = cache.get(&image_id) {
                return (hit.clone(), None);
            }
        }

        let empty = ClipFrames {
            pts: Vec::new(),
            dur: Vec::new(),
            source_based: false,
            quality: Vec::new(),
            gaps: Vec::new(),
        };

        let Some(video_path) = self.resolve_media_path(image_id, "media", allowed_bases) else {
            return (empty, None);
        };
        if !ffmpeg_path.exists() {
            return (empty, None);
        }

        let (table_json, stored_ambiguous): (Option<String>, Option<i32>) = self
            .conn
            .lock()
            .ok()
            .map(|c| {
                let tj = c
                    .query_row(
                        "SELECT data FROM video_frames WHERE image_id = ?",
                        [image_id],
                        |r| r.get::<_, String>(0),
                    )
                    .ok();
                let amb = c
                    .query_row(
                        "SELECT ambiguous_frames FROM images WHERE id = ?",
                        [image_id],
                        |r| r.get::<_, Option<i32>>(0),
                    )
                    .ok()
                    .flatten();
                (tj, amb)
            })
            .unwrap_or((None, None));

        let mut table = table_json.as_deref().and_then(decode_frames);
        let mut verified_event: Option<FramesVerifiedEvent> = None;
        let needs_anime_gap_est = table
            .as_deref()
            .map(|t| find_clip_gaps(t).iter().any(|g| g.anime_missing.is_none()))
            .unwrap_or(false);

        let pts = if needs_anime_gap_est {
            if let Ok(decoded) = get_frame_signatures(ffmpeg_path, &video_path) {
                if let Some(ref existing) = table {
                    let (updated, changed) =
                        apply_anime_gap_estimates(existing, &decoded.signatures, &decoded.pts);
                    if changed {
                        let counts = count_frame_table(&updated);
                        if self
                            .save_video_frames_and_counts(image_id, &updated, counts, None)
                            .is_ok()
                        {
                            verified_event = Some(FramesVerifiedEvent {
                                id: image_id,
                                uncaptured_frames: Some(counts.uncaptured),
                                ambiguous_frames: stored_ambiguous,
                                source_frames: Some(counts.source_frames),
                                unreported_frames: Some(counts.unreported),
                                misaligned_frames: Some(counts.misaligned),
                                anime_missing_frames: Some(counts.anime_missing),
                            });
                        }
                        table = Some(updated);
                    }
                }
                decoded.pts
            } else {
                get_video_frame_pts(ffmpeg_path, &video_path)
            }
        } else {
            get_video_frame_pts(ffmpeg_path, &video_path)
        };

        if pts.is_empty() {
            return (empty, verified_event);
        }

        let result = build_clip_frames(&pts, table.as_deref());

        // Mirror Electron ipc-video.ts syncFrameCountsToUsable: if the saved frame table has
        // out-of-range trailing rows, trim and sync counts so the detail panel matches the viewer.
        if let Some(ref existing) = table {
            if result.source_based {
                let usable: Vec<StoredFrame> = existing
                    .iter()
                    .filter(|f| f.frame_index < pts.len())
                    .cloned()
                    .collect();
                if !usable.is_empty() && usable.len() < existing.len() {
                    let counts = count_frame_table(&usable);
                    let next_amb = stored_ambiguous.map(|_| {
                        usable
                            .iter()
                            .filter(|f| !f.captured && f.verified != FrameVerify::Same)
                            .count() as i32
                    });
                    if self
                        .save_video_frames_and_counts(image_id, &usable, counts, next_amb)
                        .is_ok()
                    {
                        verified_event = Some(FramesVerifiedEvent {
                            id: image_id,
                            uncaptured_frames: Some(counts.uncaptured),
                            ambiguous_frames: next_amb,
                            source_frames: Some(counts.source_frames),
                            unreported_frames: Some(counts.unreported),
                            misaligned_frames: Some(counts.misaligned),
                            anime_missing_frames: Some(counts.anime_missing),
                        });
                    }
                }
            }
        }

        if let Ok(mut cache) = self.clip_frames_cache.lock() {
            cache.insert(image_id, result.clone());
        }
        (result, verified_event)
    }
}

fn parse_media_type(s: Option<String>) -> Option<MediaType> {
    match s.as_deref() {
        Some("video") => Some(MediaType::Video),
        Some("image") => Some(MediaType::Image),
        _ => None,
    }
}

fn parse_image_source(s: Option<String>) -> ImageSource {
    match s.as_deref() {
        Some("import") => ImageSource::Import,
        _ => ImageSource::Capture,
    }
}

fn row_to_image(r: &Row<'_>) -> rusqlite::Result<ImageRow> {
    let id: i64 = r.get(0)?;
    let captured_at: i64 = r.get(2)?;
    let original_captured_at: Option<i64> = r.get(3)?;
    let current_time: Option<f64> = r.get(5)?;
    let media_type: Option<String> = r.get(8)?;
    let duration: Option<f64> = r.get(9)?;
    let fps: Option<f64> = r.get(10)?;
    let source: Option<String> = r.get(20)?;

    Ok(ImageRow {
        id: JsInt(id),
        filepath: r.get(1)?,
        captured_at: JsInt(captured_at),
        original_captured_at: original_captured_at.map(JsInt),
        title: r.get(4)?,
        current_time: current_time.map(FiniteF64::from),
        url: r.get(6)?,
        memo: r.get(7)?,
        media_type: parse_media_type(media_type),
        duration: duration.map(FiniteF64::from),
        fps: fps.map(FiniteF64::from),
        width: r.get(11)?,
        height: r.get(12)?,
        uncaptured_frames: r.get(13)?,
        ambiguous_frames: r.get(14)?,
        source_frames: r.get(15)?,
        unreported_frames: r.get(16)?,
        misaligned_frames: r.get(17)?,
        anime_missing_frames: r.get(18)?,
        thumb_path: r.get(19)?,
        source: parse_image_source(source),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn make_test_db() -> (tempfile::TempDir, ShioriDb) {
        let tmp = tempdir().unwrap();
        let mut paths = AppPaths::resolve_from(tmp.path(), true, None, false).unwrap();
        paths.ensure_initialized().unwrap();
        let db = ShioriDb::open(paths).unwrap();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute_batch(
                "INSERT INTO images (id, filepath, captured_at, title, memo, media_type, host, search_text)
                 VALUES (1, 'C:\\a.png', 1700000000000, 'フリーレン 第1話', '作画すごい', 'image', 'abema.tv', 'ふりーれん第1話\n作画すごい'),
                        (2, 'C:\\b.webm', 1700000010000, 'ダンジョン飯', 'メモ2', 'video', 'nicovideo.jp', 'だんじょん飯\nめも2');",
            )
            .unwrap();
        }
        (tmp, db)
    }

    #[test]
    fn fts5_and_short_like_search_and_crud_work_end_to_end() {
        let (_tmp, db) = make_test_db();

        // FTS5 trigram match across Katakana/Hiragana
        let found = db
            .list_images(&ImageListRequest {
                search: Some("ふりーれん".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, JsInt(1));

        // Short (<3 chars) LIKE fallback
        let short = db
            .list_images(&ImageListRequest {
                search: Some("作画".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(short.len(), 1);
        assert_eq!(short[0].id, JsInt(1));

        // Update title & memo updates FTS5 index automatically
        db.update_image_title(1, "葬送のフリーレン 最終話").unwrap();
        db.update_image_memo(1, "アクションカット").unwrap();
        let updated = db
            .list_images(&ImageListRequest {
                search: Some("あくしょん 最終話".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].title.as_deref(), Some("葬送のフリーレン 最終話"));

        // Tags: AI -> manual promotion, bulk add/remove, remove_from_all
        db.add_tag(1, "背景", ImageTagSource::Ai).unwrap();
        db.add_tag(1, "背景", ImageTagSource::Manual).unwrap();
        let tags_1 = db.get_image_tags(1).unwrap();
        assert_eq!(tags_1.len(), 1);
        assert_eq!(tags_1[0].source, ImageTagSource::Manual);

        db.add_tag_bulk(&[1, 2], "お気に入り", ImageTagSource::Manual).unwrap();
        assert_eq!(db.remove_tag_from_all("お気に入り").unwrap(), 2);

        // Timesheet save & clear
        db.save_timesheet(2, r#"[[12,"1A"],[0,""]]"#).unwrap();
        assert_eq!(db.get_timesheet(2).unwrap().as_deref(), Some(r#"[[0],[12,"1A"]]"#));
        db.save_timesheet(2, "[]").unwrap();
        assert_eq!(db.get_timesheet(2).unwrap(), None);

        // Bulk delete prunes orphan tags
        let deleted = db.delete_images_bulk(&[1, 999]).unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].0, 1);
        assert_eq!(db.count_images(&ImageQuery::default()).unwrap(), 1);
        assert!(db.list_all_tags(true).unwrap().is_empty());
    }
}
