pub mod live_backup;
pub mod normalize;
pub mod schema;
pub mod tags;
pub mod timesheet;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::types::{Value, ValueRef};
use rusqlite::{params, params_from_iter, Connection, OpenFlags, Row};

use crate::db::normalize::{build_search_text, build_search_text_with_ocr, search_terms, url_host};
use crate::db::schema::{init_database, is_sqlite_corrupt_error, DbInitError};
use crate::db::timesheet::sanitize_timesheet_json;
use crate::system::paths::AppPaths;
use crate::types::{
    ClipFrames, FiniteF64, ImageListRequest, ImageQuery, ImageRow, ImageSource, ImageTag,
    ImageTagSource, ImageTagsEntry, JsInt, MediaType, SortOrder, TagMode, TagWithCount,
};
use crate::video::ffmpeg::{get_frame_signatures, get_video_frame_pts};
use crate::video::frames::{
    apply_anime_gap_estimates, build_clip_frames, count_frame_table, decode_frames, encode_frames,
    find_clip_gaps, read_unusable_frames, read_unusable_reason, FrameCounts, FrameVerify,
    StoredFrame, RECHECK_VERSION,
};
use crate::video::recorder::FramesVerifiedEvent;

const FTS_MIN_CHARS: usize = 3;
const MAX_MEMO_CHARS: usize = 5000;
const MAX_TITLE_CHARS: usize = 500;
const MAX_SEARCH_CHARS: usize = 500;
const MAX_SITE_CHARS: usize = 500;
const MAX_EXCLUDE_IDS: usize = 100_000;
const MAX_IMAGE_LIST_LIMIT: i32 = 200;
const DEFAULT_IMAGE_LIST_LIMIT: i32 = 50;
const MAX_TAGS_PER_FILTER: usize = 50;
const MAX_TAG_LOOKUP_CHARS: usize = 100;

// Keep the eight most recently viewed frame tables. At this size a small
// ordered vector avoids maintaining a second index for eviction.
#[derive(Default)]
struct ClipFramesCache(Vec<(i64, ClipFrames)>);

impl ClipFramesCache {
    const LIMIT: usize = 8;

    fn remove(&mut self, id: &i64) {
        self.0.retain(|(key, _)| key != id);
    }

    fn get(&mut self, id: &i64) -> Option<&ClipFrames> {
        let index = self.0.iter().position(|(key, _)| key == id)?;
        self.0[index..].rotate_left(1);
        self.0.last().map(|(_, frames)| frames)
    }

    fn insert(&mut self, id: i64, frames: ClipFrames) {
        self.remove(&id);
        if self.0.len() == Self::LIMIT {
            self.0.remove(0);
        }
        self.0.push((id, frames));
    }
}

pub struct RecheckTarget {
    pub image_id: i64,
    pub filepath: String,
    pub frames: Vec<StoredFrame>,
    pub captured_at: Option<i64>,
}

const PUBLIC_IMAGE_COLUMNS: &str = "i.id, i.filepath, i.captured_at, i.original_captured_at, \
    i.title, i.current_time, i.url, i.memo, i.media_type, i.duration, i.fps, i.width, i.height, \
    i.uncaptured_frames, i.ambiguous_frames, i.source_frames, i.unreported_frames, \
    i.misaligned_frames, i.anime_missing_frames, i.thumb_path, i.source";

type PendingClips = Arc<Mutex<HashMap<i64, tokio::sync::watch::Sender<()>>>>;

// Timesheet marks index source rows. Re-picking a recorded picture or revising
// a gap estimate does not move a mark. A newly inserted source row does.
fn row_key(rows: &[StoredFrame]) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for row in rows {
        hash.update(((row.media_time * 1_000_000.0).round() as i64).to_le_bytes());
        hash.update(row.presented_frames.unwrap_or(-1).to_le_bytes());
    }
    format!("{:x}", hash.finalize())
}

fn stored_row_key(conn: &Connection, id: i64, allow_unusable: bool) -> Result<String, String> {
    let raw: String = conn.query_row(
        "SELECT data FROM video_frames WHERE image_id = ?", [id], |row| row.get(0)
    ).map_err(|e| e.to_string())?;
    let rows = decode_frames(&raw)
        .or_else(|| if allow_unusable { read_unusable_frames(&raw) } else { None })
        .ok_or("Missing source frame rows")?;
    Ok(row_key(&rows))
}

/// Removing the only sender releases every reader, including on early return or panic.
pub(crate) struct ClipVerification {
    pending: PendingClips,
    id: i64,
}

impl Drop for ClipVerification {
    fn drop(&mut self) {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}

#[derive(Clone)]
pub struct ShioriDb {
    pub paths: AppPaths,
    backup_failed_on_init: Arc<AtomicBool>,
    conn: Arc<Mutex<Connection>>,
    /// Dedicated read-only WAL connection for high-frequency media/thumb path lookups so
    /// HTTP gallery scrolling never stalls behind background SQLite writers.
    read_conn: Arc<Mutex<Connection>>,
    clip_frames_cache: Arc<Mutex<ClipFramesCache>>,
    pending_clips: PendingClips,
    /// Locked before `conn`, never after it.
    live_backup: Arc<Mutex<Option<live_backup::LiveBackup>>>,
}

fn write_image_paths(conn: &mut Connection, updates: &[(i64, String)]) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare("UPDATE images SET filepath = ? WHERE id = ?")?;
        for (id, filepath) in updates {
            stmt.execute(params![filepath, id])?;
        }
    }
    tx.commit()
}

impl ShioriDb {
    // Publish the pending state atomically with registration. No database lock
    // is held while a viewer waits for the final frame table.
    pub(crate) fn register_verifying_clip(
        &self,
        register: impl FnOnce() -> Result<i64, String>,
    ) -> Result<(i64, ClipVerification), String> {
        let mut pending = self.pending_clips.lock().unwrap_or_else(|e| e.into_inner());
        let id = register()?;
        pending.insert(id, tokio::sync::watch::channel(()).0);
        Ok((id, ClipVerification { pending: self.pending_clips.clone(), id }))
    }

    pub(crate) async fn wait_for_clip_verification(&self, id: i64) {
        let wait = self.pending_clips.lock().unwrap_or_else(|e| e.into_inner())
            .get(&id).map(|sender| sender.subscribe());
        if let Some(mut wait) = wait {
            let _ = wait.changed().await;
        }
    }

    fn open_reader(path: &Path) -> rusqlite::Result<Connection> {
        let reader = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        reader.busy_timeout(std::time::Duration::from_millis(5_000))?;
        Ok(reader)
    }

    pub fn open(paths: AppPaths) -> Result<Self, DbInitError> {
        let mut conn = Connection::open_with_flags(
            &paths.db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| {
            let detail = format!("Failed to open DB ({}): {e}", paths.db_path.display());
            if is_sqlite_corrupt_error(&e) {
                DbInitError::Corrupt { detail }
            } else {
                DbInitError::Other { detail }
            }
        })?;

        let report = init_database(&mut conn, &paths.db_path)?;

        let read_conn = Self::open_reader(&paths.db_path)
            .map_err(|e| DbInitError::Other {
                detail: format!("Failed to open read-only DB ({}): {e}", paths.db_path.display()),
            })?;

        Ok(Self {
            paths,
            backup_failed_on_init: Arc::new(AtomicBool::new(report.backup_failed)),
            conn: Arc::new(Mutex::new(conn)),
            read_conn: Arc::new(Mutex::new(read_conn)),
            clip_frames_cache: Arc::new(Mutex::new(ClipFramesCache::default())),
            pending_clips: PendingClips::default(),
            live_backup: Arc::default(),
        })
    }

    /// Folds the WAL into Shiori.db. The process exits without closing its connections, so the
    /// WAL would stay behind, and a backup copied over Shiori.db by hand would then be damaged
    /// by it. Best-effort: exit must not hang on a busy database.
    pub fn checkpoint_for_exit(&self) {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(2);
        if let Err(err) = self.flush_until(Some(deadline)) {
            crate::system::diag_log::log_warn(&format!("[live-backup] exit: {err}"));
        }
        let conn = loop {
            match self.conn.try_lock() {
                Ok(conn) => break conn,
                Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => {
                    crate::system::diag_log::log_warn("[db] exit checkpoint skipped: database is busy");
                    return;
                }
            }
        };
        let _ = conn.busy_timeout(Duration::from_secs(1));
        match conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i64>(0)) {
            Ok(0) => {}
            Ok(_) => crate::system::diag_log::log_warn("[db] exit checkpoint incomplete: database is busy"),
            Err(err) => crate::system::diag_log::log_warn(&format!("[db] exit checkpoint failed: {err}")),
        }
    }

    pub fn consume_backup_failed(&self) -> bool {
        self.backup_failed_on_init.swap(false, Ordering::SeqCst)
    }

    pub fn is_open(&self) -> bool {
        self.paths.db_path.is_file()
    }

    fn build_where(q: &ImageQuery, params: &mut Vec<Value>) -> String {
        let mut clauses: Vec<String> = Vec::new();

        if let Some(ref ex) = q.exclude_ids {
            let mut seen = HashSet::new();
            let clean_ids: Vec<i64> = ex
                .iter()
                .map(|v| v.0)
                .filter(|&id| id > 0 && seen.insert(id))
                .take(MAX_EXCLUDE_IDS)
                .collect();
            if !clean_ids.is_empty() {
                if let Ok(json_arr) = serde_json::to_string(&clean_ids) {
                    clauses.push("i.id NOT IN (SELECT value FROM json_each(?))".to_string());
                    params.push(Value::Text(json_arr));
                }
            }
        }

        if let Some(ref search) = q.search {
            let capped: String = search.trim().chars().take(MAX_SEARCH_CHARS).collect();
            let terms = search_terms(&capped);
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
            let clean_site: String = site.trim().chars().take(MAX_SITE_CHARS).collect();
            if !clean_site.is_empty() {
                clauses.push("i.host = ?".to_string());
                params.push(Value::Text(clean_site));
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
                if let Some(before_id) = req.before_id.filter(|v| v.0 > 0) {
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
        // Keep moves cheap: a copy keeps this digest. Do file I/O outside the DB lock.
        let digest = crate::system::updater::file_sha256(Path::new(filepath));
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let host = url.and_then(url_host);
        let search_text = build_search_text(title, None);
        conn.execute(
            "INSERT INTO images (filepath, captured_at, original_captured_at, title, current_time, url, width, height, memo, media_type, duration, fps, thumb_path, host, source, search_text, managed_sha256)
             VALUES (?, ?, NULL, ?, ?, ?, ?, ?, NULL, ?, NULL, NULL, ?, ?, 'capture', ?, ?)",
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
                search_text,
                digest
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
        // Keep moves cheap: a copy keeps this digest. Do file I/O outside the DB lock.
        let digest = crate::system::updater::file_sha256(Path::new(filepath));
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let host = url.and_then(url_host);
        let search_text = build_search_text(title, None);
        conn.execute(
            "INSERT INTO images (filepath, captured_at, original_captured_at, title, current_time, url, width, height, memo, media_type, duration, fps, thumb_path, host, source, search_text, managed_sha256)
             VALUES (?, ?, NULL, ?, ?, ?, ?, ?, NULL, 'video', ?, ?, ?, ?, 'capture', ?, ?)",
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
                search_text,
                digest
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_media_full(
        &self,
        filepath: &str,
        captured_at: i64,
        original_captured_at: Option<i64>,
        title: Option<&str>,
        current_time: Option<f64>,
        url: Option<&str>,
        width: Option<i32>,
        height: Option<i32>,
        memo: Option<&str>,
        media_type: &str,
        duration: Option<f64>,
        fps: Option<f64>,
        thumb_path: Option<&str>,
        source: ImageSource,
    ) -> Result<i64, String> {
        self.insert_media_with_edits(filepath, captured_at, original_captured_at, title, current_time,
            url, width, height, memo, media_type, duration, fps, thumb_path, source, MediaEdits::default())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_media_with_edits(
        &self,
        filepath: &str,
        captured_at: i64,
        original_captured_at: Option<i64>,
        title: Option<&str>,
        current_time: Option<f64>,
        url: Option<&str>,
        width: Option<i32>,
        height: Option<i32>,
        memo: Option<&str>,
        media_type: &str,
        duration: Option<f64>,
        fps: Option<f64>,
        thumb_path: Option<&str>,
        source: ImageSource,
        edits: MediaEdits<'_>,
    ) -> Result<i64, String> {
        // Keep moves cheap: a copy keeps this digest. Do file I/O outside the DB lock.
        let digest = crate::system::updater::file_sha256(Path::new(filepath));
        let mut guard = self.conn.lock().map_err(|e| e.to_string())?;
        let conn = guard.transaction().map_err(|e| e.to_string())?;
        let host = url.and_then(url_host);
        let search_text = build_search_text(title, memo);
        let source_str = match source {
            ImageSource::Capture => "capture",
            ImageSource::Import => "import",
        };
        conn.execute(
            "INSERT INTO images (filepath, captured_at, original_captured_at, title, current_time, url, width, height, memo, media_type, duration, fps, thumb_path, host, source, search_text, managed_sha256)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                filepath,
                captured_at,
                original_captured_at,
                title,
                current_time,
                url,
                width,
                height,
                memo,
                media_type,
                duration,
                fps,
                thumb_path,
                host,
                source_str,
                search_text,
                digest
            ],
        )
        .map_err(|e| e.to_string())?;
        let id = conn.last_insert_rowid();
        tags::insert_tags(&conn, id, edits.tags)?;
        if let Some(data) = edits.frame_data {
            if let Some(frames) = decode_frames(data) {
                Self::write_frames(&conn, id, &frames, edits.ambiguous)?;
            } else if read_unusable_frames(data).is_some() && read_unusable_reason(data).is_some() {
                conn.execute("INSERT INTO video_frames (image_id, data) VALUES (?, ?)", params![id, data])
                    .map_err(|e| e.to_string())?;
            } else {
                return Err("Invalid frame table".into());
            }
        }
        if let Some(sheet) = edits.timesheet {
            conn.execute("INSERT INTO timesheets (image_id, data) VALUES (?, ?)", params![id, sheet])
                .map_err(|e| e.to_string())?;
        }
        conn.commit().map_err(|e| e.to_string())?;
        Ok(id)
    }

    pub(crate) fn export_edits(&self, id: i64) -> Result<(Option<String>, Option<String>), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row("SELECT v.data, t.data FROM images i
            LEFT JOIN video_frames v ON i.id=v.image_id
            LEFT JOIN timesheets t ON i.id=t.image_id WHERE i.id=?",
            [id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())
    }

    pub fn get_video_frames(&self, image_id: i64) -> Option<Vec<StoredFrame>> {
        let raw: String = self
            .conn
            .lock()
            .ok()?
            .query_row(
                "SELECT data FROM video_frames WHERE image_id = ?",
                [image_id],
                |r| r.get(0),
            )
            .ok()?;
        decode_frames(&raw)
    }

    /// Restores a clip's frame table and recomputes all 5 count columns + `ambiguous_frames`
    /// from the table itself in a single transaction (matching `db-video-frames.ts:285-298`).
    pub fn restore_video_frames(
        &self,
        image_id: i64,
        frames: &[StoredFrame],
        ambiguous_present: Option<i32>,
    ) -> Result<(), String> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        Self::write_frames(&tx, image_id, frames, ambiguous_present)?;
        tx.commit().map_err(|e| e.to_string())
    }

    fn write_frames(tx: &Connection, image_id: i64, frames: &[StoredFrame], ambiguous_present: Option<i32>) -> Result<(), String> {
        let counts = count_frame_table(frames);
        let recomputed_amb = ambiguous_present.map(|_| {
            frames
                .iter()
                .filter(|f| !f.captured && f.verified != FrameVerify::Same)
                .count() as i32
        });
        let encoded = encode_frames(frames);
        tx.execute(
            "INSERT OR REPLACE INTO video_frames (image_id, data) VALUES (?, ?)",
            params![image_id, encoded],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE images
             SET uncaptured_frames = ?,
                 source_frames = ?,
                 unreported_frames = ?,
                 misaligned_frames = ?,
                 anime_missing_frames = ?,
                 ambiguous_frames = ?
             WHERE id = ?",
            params![
                counts.uncaptured,
                counts.source_frames,
                counts.unreported,
                counts.misaligned,
                counts.anime_missing,
                recomputed_amb,
                image_id
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Lists all images (`ORDER BY captured_at ASC`) with their manual tags for library share export
    /// (matching `app/src/main/db/db.ts` `listImagesForExport`).
    pub fn list_images_for_export(&self) -> Result<Vec<(ImageRow, Vec<String>)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let sql = format!("SELECT {PUBLIC_IMAGE_COLUMNS} FROM images i ORDER BY i.captured_at ASC");
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_image)
            .map_err(|e| e.to_string())?;
        let mut images = Vec::new();
        for r in rows {
            images.push(r.map_err(|e| e.to_string())?);
        }
        if images.is_empty() {
            return Ok(Vec::new());
        }
        let mut tag_stmt = conn
            .prepare(
                "SELECT it.image_id, t.name FROM image_tags it
                 JOIN tags t ON t.id = it.tag_id
                 WHERE it.source = 'manual'",
            )
            .map_err(|e| e.to_string())?;
        let tag_rows = tag_stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut tags_map: HashMap<i64, Vec<String>> = HashMap::new();
        for tr in tag_rows {
            let tr = tr.map_err(|e| e.to_string())?;
            tags_map.entry(tr.0).or_default().push(tr.1);
        }
        Ok(images
            .into_iter()
            .map(|img| {
                let tags = tags_map.remove(&img.id.0).unwrap_or_default();
                (img, tags)
            })
            .collect())
    }

    pub(crate) fn has_media_path(&self, path: &str) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row("SELECT EXISTS(SELECT 1 FROM images WHERE filepath=?)", [path], |r| r.get(0))
            .map_err(|e| e.to_string())
    }

    pub fn list_image_paths(&self) -> Result<Vec<(i64, String)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT id, filepath FROM images")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn set_image_paths(&self, updates: &[(i64, String)]) -> Result<(), String> {
        if updates.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        // The caller deletes the originals at the old paths next. With NORMAL a power cut can
        // still roll this commit back, leaving every row pointing at a deleted file.
        conn.execute_batch("PRAGMA synchronous = FULL").map_err(|e| e.to_string())?;
        let result = write_image_paths(&mut conn, updates).map_err(|e| e.to_string());
        let _ = conn.execute_batch("PRAGMA synchronous = NORMAL");
        result
    }

    pub fn add_tags_for_image(&self, image_id: i64, tags_list: &[ImageTag]) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        tags::add_tags_bulk_for_image(&mut conn, image_id, tags_list)
    }

    pub fn delete_all_ai_tags(&self) -> Result<i32, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        tags::delete_all_ai_tags(&mut conn)
    }

    /// Lists all images without any AI tag, newest first (`app/src/main/db/db.ts` `listImagesForRetag`).
    pub fn list_images_for_retag(&self) -> Result<Vec<(i64, String, Option<String>)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, filepath, thumb_path FROM images
                 WHERE id NOT IN (SELECT DISTINCT image_id FROM image_tags WHERE source = 'ai')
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

    /// Only a new recording/replay can move its provisional start during matching.
    /// Trims already chose their start on insertion; maintenance must not rewrite old clips.
    pub(crate) fn save_verified_clip(
        &self,
        image_id: i64,
        frames: &[StoredFrame],
        counts: FrameCounts,
        ambiguous: Option<i32>,
        recording: bool,
    ) -> Result<FramesVerifiedEvent, String> {
        let current_time = if recording {
            crate::video::frames::confirmed_start(frames)
        } else {
            None
        };
        self.store_frame_table(image_id, frames, counts, ambiguous, current_time)?;
        Ok(FramesVerifiedEvent {
            id: image_id,
            current_time,
            uncaptured_frames: Some(counts.uncaptured),
            ambiguous_frames: ambiguous,
            source_frames: Some(counts.source_frames),
            unreported_frames: Some(counts.unreported),
            misaligned_frames: Some(counts.misaligned),
            anime_missing_frames: Some(counts.anime_missing),
        })
    }

    pub fn save_video_frames_and_counts(
        &self,
        image_id: i64,
        frames: &[StoredFrame],
        counts: FrameCounts,
        ambiguous: Option<i32>,
    ) -> Result<(), String> {
        self.store_frame_table(image_id, frames, counts, ambiguous, None)
    }

    fn store_frame_table(
        &self,
        image_id: i64,
        frames: &[StoredFrame],
        counts: FrameCounts,
        ambiguous: Option<i32>,
        current_time: Option<f64>,
    ) -> Result<(), String> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let edited: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM timesheets WHERE image_id = ?)", [image_id], |r| r.get(0)
        ).map_err(|e| e.to_string())?;
        if edited && stored_row_key(&tx, image_id, true)? != row_key(frames) {
            return Err("Frame row change would move existing timesheet marks".into());
        }
        let encoded = encode_frames(frames);
        tx.execute(
            "INSERT OR REPLACE INTO video_frames (image_id, data) VALUES (?, ?)",
            params![image_id, encoded],
        )
        .map_err(|e| e.to_string())?;

        tx.execute(
            "UPDATE images
             SET uncaptured_frames = ?,
                 ambiguous_frames = COALESCE(?, ambiguous_frames),
                 source_frames = ?,
                 unreported_frames = ?,
                 misaligned_frames = ?,
                 anime_missing_frames = ?,
                 current_time = COALESCE(?, images.current_time)
             WHERE id = ?",
            params![
                counts.uncaptured,
                ambiguous,
                counts.source_frames,
                counts.unreported,
                counts.misaligned,
                counts.anime_missing,
                current_time,
                image_id
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn mark_video_frames_unusable(&self, image_id: i64, reason: &str) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT data FROM video_frames WHERE image_id = ?",
                [image_id],
                |r| r.get(0),
            )
            .ok();
        if let Some(data) = existing {
            if read_unusable_reason(&data).is_none() {
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&data) {
                    let wrapped = serde_json::json!({
                        "unusable": reason,
                        "frames": parsed,
                    })
                    .to_string();
                    tx.execute(
                        "UPDATE video_frames SET data = ? WHERE image_id = ?",
                        params![wrapped, image_id],
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
        }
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

    /// One pass for both the displayed counts and startup rechecks. A dedicated
    /// WAL reader keeps JSON decoding off the media server's connection.
    pub(crate) fn scan_frame_tables(&self) -> rusqlite::Result<(usize, Vec<RecheckTarget>)> {
        let reader = Self::open_reader(&self.paths.db_path)?;
        let mut stmt = reader.prepare(
            "SELECT v.image_id, v.data, i.uncaptured_frames, i.source_frames,
                    i.unreported_frames, i.misaligned_frames, i.anime_missing_frames,
                    i.filepath, i.captured_at,
                    (i.frames_rechecked_with IS NULL OR i.frames_rechecked_with < ?)
             FROM video_frames v JOIN images i ON i.id = v.image_id",
        )?;
        let mut rows = stmt.query([RECHECK_VERSION])?;
        let mut targets = Vec::new();
        let mut updates = Vec::new();
        let mut fixed = 0;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let Ok(ValueRef::Text(bytes)) = row.get_ref(1) else { continue };
            let Ok(raw) = std::str::from_utf8(bytes) else { continue };
            let Some((frames, unusable)) = crate::video::frames::decode_for_maintenance(raw) else {
                continue;
            };
            if !unusable {
                let counts = count_frame_table(&frames);
                let wanted = [
                    counts.uncaptured, counts.source_frames, counts.unreported,
                    counts.misaligned, counts.anime_missing,
                ];
                if wanted.iter().enumerate().any(|(i, &value)| row.get::<_, i32>(i + 2).ok() != Some(value)) {
                    updates.push((id, counts, raw.to_owned()));
                    if updates.len() == 32 {
                        fixed += self.apply_frame_counts(&updates);
                        updates.clear();
                    }
                }
            }
            // Unconfirmed tables can report zero misaligned frames even when
            // individual rows need a recheck. Inspect the stored rows directly.
            if row.get::<_, bool>(9)? && (unusable || frames.iter().any(|f| f.misaligned)) {
                let Ok(filepath) = row.get::<_, String>(7) else { continue };
                if !filepath.is_empty() {
                    targets.push(RecheckTarget {
                        image_id: id, filepath, frames, captured_at: row.get(8).unwrap_or(None),
                    });
                }
            }
        }
        Ok((fixed + self.apply_frame_counts(&updates), targets))
    }

    fn apply_frame_counts(&self, updates: &[(i64, FrameCounts, String)]) -> usize {
        if updates.is_empty() {
            return 0;
        }
        let Ok(mut conn) = self.conn.lock() else { return 0 };
        let Ok(tx) = conn.transaction() else { return 0 };
        // Another task may have finished verification since the reader's snapshot.
        let mut fixed = 0;
        if let Ok(mut stmt) = tx.prepare(
            "UPDATE images
             SET uncaptured_frames = ?, source_frames = ?, unreported_frames = ?,
                 misaligned_frames = ?, anime_missing_frames = ?
             WHERE id = ? AND EXISTS (
                 SELECT 1 FROM video_frames WHERE image_id = images.id AND data = ?
             )",
        ) {
            for (id, counts, raw) in updates {
                fixed += stmt.execute(params![
                    counts.uncaptured, counts.source_frames, counts.unreported,
                    counts.misaligned, counts.anime_missing, id, raw,
                ]).unwrap_or(0);
            }
        }
        if tx.commit().is_ok() { fixed } else { 0 }
    }

    pub fn mark_frames_rechecked(&self, image_id: i64) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "UPDATE images SET frames_rechecked_with = ? WHERE id = ?",
                params![RECHECK_VERSION, image_id],
            );
        }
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
        let ocr: Option<String> = conn
            .query_row("SELECT text FROM image_ocr WHERE image_id = ?", [id], |r| {
                r.get(0)
            })
            .ok();
        let search_text = build_search_text_with_ocr(title_opt, memo.as_deref(), ocr.as_deref());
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
        let ocr: Option<String> = conn
            .query_row("SELECT text FROM image_ocr WHERE image_id = ?", [id], |r| {
                r.get(0)
            })
            .ok();
        let search_text = build_search_text_with_ocr(title.as_deref(), memo_opt, ocr.as_deref());
        conn.execute(
            "UPDATE images SET memo = ?, search_text = ? WHERE id = ?",
            params![memo_opt, search_text, id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_image_ocr(&self, id: i64) -> Result<Option<String>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        match conn.query_row(
            "SELECT text FROM image_ocr WHERE image_id = ?",
            [id],
            |r| r.get::<_, String>(0),
        ) {
            Ok(text) => Ok(Some(text)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn set_image_ocr(&self, id: i64, raw_text: &str) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let row: Option<(Option<String>, Option<String>)> = match tx.query_row(
            "SELECT title, memo FROM images WHERE id = ?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ) {
            Ok(v) => Some(v),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(e.to_string()),
        };
        let Some((title, memo)) = row else {
            return Ok(());
        };
        let cleaned = raw_text.trim();
        tx.execute(
            "INSERT OR REPLACE INTO image_ocr (image_id, text) VALUES (?, ?)",
            params![id, cleaned],
        )
        .map_err(|e| e.to_string())?;
        let search_text = build_search_text_with_ocr(
            title.as_deref(),
            memo.as_deref(),
            if cleaned.is_empty() { None } else { Some(cleaned) },
        );
        tx.execute(
            "UPDATE images SET search_text = ? WHERE id = ?",
            params![search_text, id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    // Keyset pagination keeps skipped files behind the cursor even as successful
    // rows disappear from the result set. The caller starts fresh on each launch.
    pub(crate) fn list_images_without_ocr(
        &self,
        limit: usize,
        before: Option<(i64, i64)>,
    ) -> Result<Vec<(i64, i64, String)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT i.captured_at, i.id, i.filepath FROM images i
                 LEFT JOIN image_ocr o ON o.image_id = i.id
                 WHERE (i.media_type IS NULL OR i.media_type = 'image')
                   AND o.image_id IS NULL
                   AND i.captured_at <= ?1
                   AND (?2 IS NULL OR i.captured_at < ?1 OR i.id < ?2)
                 ORDER BY i.captured_at DESC, i.id DESC
                 LIMIT ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![before.map_or(i64::MAX, |c| c.0), before.map(|c| c.1), limit as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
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

    pub(crate) fn copy_trimmed_timesheet(
        &self,
        source_id: i64,
        target_id: i64,
        source: &[StoredFrame],
        kept: Option<&[usize]>,
    ) -> Result<(), String> {
        use rusqlite::OptionalExtension;
        let mut guard = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = guard.transaction().map_err(|e| e.to_string())?;
        let raw: Option<String> = tx.query_row(
            "SELECT data FROM timesheets WHERE image_id = ?", [source_id], |r| r.get(0)
        ).optional().map_err(|e| e.to_string())?;
        let Some(raw) = raw else { return Ok(()); };
        let kept = kept.ok_or("Unverified trim timing")?;
        if kept.windows(2).any(|pair| pair[0] >= pair[1])
            || kept.last().is_some_and(|&n| n >= source.len())
            || stored_row_key(&tx, source_id, false)? != row_key(source)
        {
            return Err("Source rows changed during trim".into());
        }
        let selected: Vec<_> = kept.iter().map(|&n| source[n].clone()).collect();
        if stored_row_key(&tx, target_id, false)? != row_key(&selected) {
            return Err("Trimmed rows changed before copy".into());
        }
        let data = timesheet::trimmed_marks(&raw, source, kept)?;
        if data != "[]" {
            tx.execute("INSERT INTO timesheets (image_id, data) VALUES (?, ?)",
                params![target_id, data]).map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())
    }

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
        self.write_timesheet(image_id, raw_data, None)
    }

    pub(crate) fn write_timesheet(
        &self,
        image_id: i64,
        raw_data: &str,
        expected: Option<&str>,
    ) -> Result<(), String> {
        let clean = sanitize_timesheet_json(raw_data);
        if clean == "[]" {
            // Only an explicit empty array may clear an existing sheet.
            timesheet::validate_marks(raw_data)?;
        }
        let mut guard = self.conn.lock().map_err(|e| e.to_string())?;
        let conn = guard.transaction().map_err(|e| e.to_string())?;
        if let Some(key) = expected {
            if stored_row_key(&conn, image_id, false)? != key {
                return Err("Source frame rows changed while editing".into());
            }
        }
        if clean == "[]" {
            conn.execute("DELETE FROM timesheets WHERE image_id = ?", [image_id])
                .map_err(|e| e.to_string())?;
            return conn.commit().map_err(|e| e.to_string());
        }
        let exists: bool = conn
            .query_row("SELECT EXISTS(SELECT 1 FROM images WHERE id = ?)", [image_id], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if !exists {
            return Err("Timesheet target is missing".into());
        }
        conn.execute(
            "INSERT OR REPLACE INTO timesheets (image_id, data) VALUES (?, ?)",
            params![image_id, clean],
        )
        .map_err(|e| e.to_string())?;
        conn.commit().map_err(|e| e.to_string())
    }

    // ── Media resolution & clip frames ──

    pub fn resolve_media_path_canonical(
        &self,
        id: i64,
        kind: &str,
        canonical_bases: &[PathBuf],
    ) -> Option<PathBuf> {
        let (filepath, thumb_path): (String, Option<String>) = {
            let conn = self.read_conn.lock().ok()?;
            conn.query_row(
                "SELECT filepath, thumb_path FROM images WHERE id = ?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()?
        };

        if kind == "thumb" {
            if let Some(tp) = thumb_path {
                if let Some(safe) = self
                    .paths
                    .resolve_safe_media_path_canonical(Path::new(&tp), canonical_bases)
                {
                    return Some(safe);
                }
            }
        }
        self.paths
            .resolve_safe_media_path_canonical(Path::new(&filepath), canonical_bases)
    }

    pub fn resolve_media_path(&self, id: i64, kind: &str, allowed_bases: &[PathBuf]) -> Option<PathBuf> {
        let canonical = self.paths.canonicalize_allowed_bases(allowed_bases);
        self.resolve_media_path_canonical(id, kind, &canonical)
    }

    pub fn get_clip_frames(
        &self,
        image_id: i64,
        ffmpeg_path: &Path,
        allowed_bases: &[PathBuf],
    ) -> (ClipFrames, Option<FramesVerifiedEvent>) {
        if let Ok(mut cache) = self.clip_frames_cache.lock() {
            if let Some(hit) = cache.get(&image_id) {
                return (hit.clone(), None);
            }
        }

        let empty = ClipFrames {
            interrupted: false,
            file_pts_range: None,
            row_key: None,
            pts: Vec::new(),
            dur: Vec::new(),
            source_based: false,
            quality: Vec::new(),
            gaps: Vec::new(),
            unconfirmed: false,
        };

        let is_video = self
            .conn
            .lock()
            .ok()
            .and_then(|c| {
                c.query_row(
                    "SELECT media_type FROM images WHERE id = ?",
                    [image_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .ok()
                .flatten()
            })
            .as_deref()
            == Some("video");
        if !is_video {
            return (empty, None);
        }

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
                                current_time: None,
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

        let mut result = build_clip_frames(&pts, table.as_deref());

        // Mirror Electron ipc-video.ts syncFrameCountsToUsable: if the saved frame table has
        // out-of-range trailing rows, trim and sync counts so the detail panel matches the viewer.
        if let Some(ref existing) = table {
            if result.source_based {
                let usable: Vec<StoredFrame> = existing
                    .iter()
                    .filter(|f| f.frame_index < pts.len())
                    .cloned()
                    .collect();
                result.row_key = Some(row_key(&usable));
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
                            current_time: None,
                            id: image_id,
                            uncaptured_frames: Some(counts.uncaptured),
                            ambiguous_frames: next_amb,
                            source_frames: Some(counts.source_frames),
                            unreported_frames: Some(counts.unreported),
                            misaligned_frames: Some(counts.misaligned),
                            anime_missing_frames: Some(counts.anime_missing),
                        });
                    } else {
                        // Never display marks against a shorter, unsaved table.
                        return (build_clip_frames(&pts, None), verified_event);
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
    let current_time = match r.get_ref(5)? {
        ValueRef::Real(v) => FiniteF64::from_finite(v),
        ValueRef::Integer(v) => FiniteF64::from_finite(v as f64),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .and_then(FiniteF64::from_finite),
        _ => None,
    };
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
        current_time,
        url: r.get(6)?,
        memo: r.get(7)?,
        media_type: parse_media_type(media_type),
        duration: duration.and_then(FiniteF64::from_finite),
        fps: fps.and_then(FiniteF64::from_finite),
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

    #[test]
    fn a_backup_copied_over_the_library_after_exit_opens_cleanly() {
        let (_tmp, db) = make_test_db();
        let path = db.paths.db_path.clone();
        let add = |from: i64, to: i64| {
            for i in from..to {
                let name = format!("C:\\old\\{i}-{}.png", "x".repeat(200));
                db.insert_image(&name, i, None, None, None, None, None, "image", None).unwrap();
            }
        };
        let before: i64 = db.conn.lock().unwrap()
            .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0)).unwrap();
        add(0, 300);
        let backup = schema::backup_database(&db.conn.lock().unwrap(), &path).unwrap();
        add(300, 900);
        db.checkpoint_for_exit();

        // Exiting never closes the connections, so copy the files as the process leaves them.
        let left = tempdir().unwrap();
        let restored = left.path().join("Shiori.db");
        let wal = PathBuf::from(format!("{}-wal", path.display()));
        std::fs::copy(&wal, left.path().join("Shiori.db-wal")).unwrap();
        std::fs::copy(&path, &restored).unwrap();
        let count = || {
            let conn = Connection::open(&restored).unwrap();
            let ok: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0)).unwrap();
            assert_eq!(ok, "ok");
            conn.query_row("SELECT COUNT(*) FROM images", [], |r| r.get::<_, i64>(0)).unwrap()
        };
        std::fs::copy(&backup, &restored).unwrap();
        assert_eq!(count(), before + 300);
        // The main file alone must hold everything, in case only it is copied elsewhere.
        let _ = std::fs::remove_file(left.path().join("Shiori.db-wal"));
        std::fs::copy(&path, &restored).unwrap();
        assert_eq!(count(), before + 900);
    }

    #[test]
    fn exit_does_not_wait_forever_for_a_busy_database() {
        let (_tmp, db) = make_test_db();
        let _busy = db.conn.lock().unwrap();
        let started = std::time::Instant::now();
        db.checkpoint_for_exit();
        assert!(started.elapsed() < std::time::Duration::from_secs(4));
    }

    #[test]
    fn moved_paths_are_flushed_before_originals_are_removed() {
        let (_tmp, db) = make_test_db();
        let id = db
            .insert_image("C:\\old\\a.png", 1, None, None, None, None, None, "image", None)
            .unwrap();
        let level = |db: &ShioriDb| -> i64 {
            db.conn.lock().unwrap().query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap()
        };
        assert_eq!(level(&db), 1);
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TEMP TABLE seen(level);
                 CREATE TEMP TRIGGER t AFTER UPDATE OF filepath ON images BEGIN
                   INSERT INTO seen SELECT synchronous FROM pragma_synchronous;
                 END;",
            )
            .unwrap();
        db.set_image_paths(&[(id, "D:\\new\\a.png".into())]).unwrap();
        let during: i64 = db.conn.lock().unwrap()
            .query_row("SELECT level FROM seen", [], |r| r.get(0)).unwrap();
        assert_eq!(during, 2, "a power cut could keep the old path after its file is gone");
        assert_eq!(level(&db), 1);
    }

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
    fn frame_scan_repairs_stale_counts_without_skipping_unconfirmed_rechecks() {
        let (_tmp, db) = make_test_db();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute_batch(
                "INSERT INTO video_frames (image_id, data) VALUES (2, '[[0,0,1,0,1,1,-1,0,1]]');
                 UPDATE images SET source_frames=1, misaligned_frames=0,
                     uncaptured_frames=0, unreported_frames=0, anime_missing_frames=0 WHERE id=2;
                 WITH RECURSIVE ids(n) AS (VALUES(3) UNION ALL SELECT n+1 FROM ids WHERE n<36)
                 INSERT INTO images(id,filepath,captured_at,media_type,source_frames)
                 SELECT n,'test' || n || '.mp4',1,'video',99 FROM ids;
                 INSERT INTO video_frames(image_id,data)
                 SELECT id, CASE WHEN id=3 THEN 'broken' ELSE '[[0,0,1]]' END FROM images WHERE id>=3;",
            ).unwrap();
        }
        // 33 fixes cross the write batch boundary. The damaged table is untouched.
        let (fixed, targets) = db.scan_frame_tables().unwrap();
        assert_eq!(fixed, 33);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].image_id, 2);
        assert!(targets[0].frames[0].misaligned);
        assert_eq!(db.get_image(3).unwrap().unwrap().source_frames, Some(99));
        db.mark_frames_rechecked(2);
        let (fixed, targets) = db.scan_frame_tables().unwrap();
        assert_eq!(fixed, 0);
        assert!(targets.is_empty());
    }

    #[test]
    fn outdated_frame_scan_cannot_overwrite_new_counts() {
        let (_tmp, db) = make_test_db();
        let frames = decode_frames("[[0,0,1],[0.04,1,1]]").unwrap();
        db.save_video_frames_and_counts(2, &frames, count_frame_table(&frames), None).unwrap();
        let stale = (2, count_frame_table(&frames[..1]), encode_frames(&frames[..1]));
        assert_eq!(db.apply_frame_counts(&[stale]), 0);
        assert_eq!(db.get_image(2).unwrap().unwrap().source_frames, Some(2));
    }

    #[test]
    fn verified_clip_start_follows_the_picture_after_a_seek() {
        let (_tmp, db) = make_test_db();
        db.conn.lock().unwrap().execute("UPDATE images SET current_time = 16.183 WHERE id = 2", []).unwrap();
        let row = StoredFrame {
            media_time: 11.178, frame_index: 0, captured: true, verified: FrameVerify::Unknown,
            misaligned: false, after_seek: true, paused: false, unconfirmed: false, presented_frames: Some(101),
            anime_gap_missing: None,
        };
        let rows = [row];
        let position = || db.get_image(2).unwrap().unwrap().current_time.map(|t| t.0);
        db.save_video_frames_and_counts(2, &rows, count_frame_table(&rows), None).unwrap();
        assert_eq!(position(), Some(16.183)); // provisional / maintenance write
        let event = db.save_verified_clip(2, &rows, count_frame_table(&rows), Some(0), true).unwrap();
        assert_eq!(position(), Some(11.178));
        assert_eq!(serde_json::to_value(event).unwrap()["current_time"], 11.178);

        let mut missed = rows;
        missed[0].media_time = 4.0;
        db.save_verified_clip(2, &missed, count_frame_table(&missed), None, false).unwrap();
        assert_eq!(position(), Some(11.178)); // trim verification leaves the chosen IN intact
        missed[0].captured = false;
        missed[0].media_time = 2.0;
        let event = db.save_verified_clip(2, &missed, count_frame_table(&missed), None, true).unwrap();
        assert_eq!(position(), Some(11.178));
        assert!(serde_json::to_value(event).unwrap().get("current_time").is_none());
    }

    #[test]
    fn trim_copies_only_selected_marks_without_overwriting_or_guessing() {
        let (_tmp, db) = make_test_db();
        let src = decode_frames("[[1,0,1],[1.04,1,1],[1.08,1,0],[1,2,1],[1.04,3,1]]").unwrap();
        let save = |id, rows: &[StoredFrame]| {
            db.save_video_frames_and_counts(id, rows, count_frame_table(rows), None).unwrap()
        };
        save(2, &src);
        let raw = r#"[[0,"9"],[1],[1,"A7","",6],[2,"SYMBOL_TICK_1"],[3,"5"],[4,"8"]]"#;
        db.save_timesheet(2, raw).unwrap();
        let copy = |kept| db.copy_trimmed_timesheet(2, 1, &src, kept);
        save(1, &src);
        assert!(copy(None).is_err());
        assert!(copy(Some(&[1,2,3])).is_err());
        copy(Some(&[0,1,2,3,4])).unwrap();
        assert_eq!(db.get_timesheet(1).unwrap().as_deref(), Some(raw));
        db.save_timesheet(1, "[]").unwrap();
        save(1, &src[1..4]);
        copy(Some(&[1,2,3])).unwrap();
        assert!(copy(Some(&[1,2,3])).is_err());
        assert_eq!(db.get_timesheet(1).unwrap().unwrap(),
            r#"[[0],[0,"A7","",6],[1,"SYMBOL_TICK_1"],[2,"5"]]"#);
        assert_eq!(db.get_timesheet(2).unwrap().as_deref(), Some(raw));
    }

    #[test]
    fn timesheet_marks_cannot_move_when_a_missing_row_is_recovered() {
        let (_tmp, db) = make_test_db();
        let rows: Vec<_> = (0..48).map(|n| StoredFrame {
            media_time: n as f64 / 24.0,
            frame_index: n,
            captured: true,
            verified: FrameVerify::Unknown,
            misaligned: false,
            after_seek: false,
            paused: false,
            unconfirmed: false,
            presented_frames: Some(n as i64),
            anime_gap_missing: None,
        }).collect();
        let mut early = rows.clone();
        early.remove(5);
        early[4].anime_gap_missing = Some(1);
        let save = |table: &[StoredFrame]| {
            db.save_video_frames_and_counts(2, table, count_frame_table(table), None)
        };
        let mark = r#"[[8,"3"]]"#;
        save(&early).unwrap();
        let old_key = row_key(&early);
        db.write_timesheet(2, mark, Some(&old_key)).unwrap();
        // Row 8 means source frame 10. Inserting the sixth row would change it to 9.
        assert!(save(&rows).is_err());
        assert_eq!(db.get_video_frames(2).unwrap()[8].presented_frames, Some(9));
        assert_eq!(db.get_timesheet(2).unwrap().as_deref(), Some(mark));

        // A correction to the chosen picture must remain possible.
        early[8].frame_index += 1;
        early[4].anime_gap_missing = None;
        save(&early).unwrap();
        db.write_timesheet(2, "[]", Some(&old_key)).unwrap();
        save(&rows).unwrap();
        // If verification won the race, even a stale delete must be rejected.
        assert!(db.write_timesheet(2, mark, Some(&old_key)).is_err());
        db.write_timesheet(2, mark, Some(&row_key(&rows))).unwrap();
        assert!(db.write_timesheet(2, "[]", Some(&old_key)).is_err());
        assert_eq!(db.get_timesheet(2).unwrap().as_deref(), Some(mark));
        let mut shifted = rows.clone();
        shifted[8].media_time += 1.0 / 24.0;
        assert!(save(&shifted).is_err());
    }

    #[tokio::test]
    async fn only_the_new_clip_waits_and_all_readers_resume_when_verification_ends() {
        let (_tmp, db) = make_test_db();
        let (_, guard) = db.register_verifying_clip(|| Ok(2)).unwrap();
        let other = db.clone();
        let a = db.wait_for_clip_verification(2);
        let b = other.wait_for_clip_verification(2);
        tokio::pin!(a, b);
        tokio::select! {
            biased;
            _ = &mut a => panic!("reader saw the provisional table"),
            _ = &mut b => panic!("second reader saw the provisional table"),
            _ = db.wait_for_clip_verification(1) => {}
        }
        drop(guard);
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::join!(a, b);
            db.wait_for_clip_verification(2).await;
        }).await.unwrap();
        assert!(db.register_verifying_clip(|| Err("registration failed".into())).is_err());
        assert!(db.pending_clips.lock().unwrap().is_empty());
    }

    #[test]
    fn frame_cache_evicts_least_recently_viewed_and_replaces_updates() {
        let mut cache = ClipFramesCache::default();
        for id in 1..=8 {
            cache.insert(id, build_clip_frames(&[0.0], None));
        }
        assert!(cache.get(&1).is_some());
        for id in 9..=14 {
            cache.insert(id, build_clip_frames(&[0.0], None));
        }
        assert_eq!(cache.0.len(), 8);
        assert!(cache.get(&1).is_some());
        assert!((2..=7).all(|id| cache.get(&id).is_none()));
        cache.insert(1, build_clip_frames(&[0.0, 0.1], None));
        assert_eq!(cache.get(&1).unwrap().pts.len(), 2);
        assert!(cache.get(&8).is_some());
        cache.remove(&1);
        assert!(cache.get(&1).is_none());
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
        assert!(db.save_timesheet(2, "broken").is_err());
        assert!(db.save_timesheet(2, "[[-1]]").is_err());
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

    #[test]
    fn row_to_image_tolerates_legacy_text_current_time_and_large_exclude_ids() {
        let (_tmp, db) = make_test_db();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "UPDATE images SET current_time = '123.5' WHERE id = 1",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE images SET current_time = 'not-a-number' WHERE id = 2",
                [],
            )
            .unwrap();
        }
        let img1 = db.get_image(1).unwrap().unwrap();
        assert_eq!(img1.current_time.map(|v| v.0), Some(123.5));
        let img2 = db.get_image(2).unwrap().unwrap();
        assert_eq!(img2.current_time, None);

        // > 1000 exclude_ids must succeed via json_each without hitting SQLITE_MAX_VARIABLE_NUMBER
        let mut ex: Vec<JsInt> = (1000..3000).map(JsInt).collect();
        ex.push(JsInt(1));
        ex.push(JsInt(1)); // duplicate
        let listed = db
            .list_images(&ImageListRequest {
                exclude_ids: Some(ex),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, JsInt(2));
    }

    #[test]
    fn bulk_tags_preserve_entries_on_duplicate_ids_and_frame_backfill_works() {
        let (_tmp, db) = make_test_db();
        db.add_tag(1, "背景", ImageTagSource::Manual).unwrap();
        let bulk = db.get_image_tags_bulk(&[1, 1, 2]).unwrap();
        assert_eq!(bulk.len(), 2);
        let entry1 = bulk.iter().find(|e| e.image_id == JsInt(1)).unwrap();
        assert_eq!(entry1.tags.len(), 1);
        assert_eq!(entry1.tags[0].name, "背景");

        // Unestimated gap must NOT inflate anime_missing_frames
        let frames = vec![
            StoredFrame {
                media_time: 0.0,
                frame_index: 0,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: Some(1),
                anime_gap_missing: None,
            },
            StoredFrame {
                media_time: 1.0 / 24.0,
                frame_index: 1,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: Some(2),
                anime_gap_missing: None,
            },
            StoredFrame {
                media_time: 5.0 / 24.0,
                frame_index: 5,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: Some(6),
                anime_gap_missing: None,
            },
        ];
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO video_frames (image_id, data) VALUES (2, ?)",
                params![encode_frames(&frames)],
            )
            .unwrap();
        }
        assert_eq!(db.scan_frame_tables().unwrap().0, 1);
        let row2 = db.get_image(2).unwrap().unwrap();
        assert_eq!(row2.source_frames, Some(3));
        assert_eq!(row2.unreported_frames, Some(3));
        assert_eq!(row2.anime_missing_frames, Some(0));
        assert_eq!(db.scan_frame_tables().unwrap().0, 0);

        // mark_video_frames_unusable wraps once and never double-wraps
        db.mark_video_frames_unusable(2, "first-reason").unwrap();
        db.mark_video_frames_unusable(2, "second-reason").unwrap();
        let raw: String = db
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT data FROM video_frames WHERE image_id = 2", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(read_unusable_reason(&raw).as_deref(), Some("first-reason"));
        assert_eq!(db.scan_frame_tables().unwrap().1.len(), 1);
        db.mark_frames_rechecked(2);
        assert!(db.scan_frame_tables().unwrap().1.is_empty());
    }

    #[test]
    fn ai_tag_bulk_retag_list_and_delete_all_ai_tags_match_electron() {
        let (_tmp, db) = make_test_db();

        // Initially both images lack AI tags, ordered newest first (id=2 then id=1)
        let targets = db.list_images_for_retag().unwrap();
        assert_eq!(targets.iter().map(|t| t.0).collect::<Vec<_>>(), vec![2, 1]);

        // Manual tag + long (>64 char) AI tag + shared tag (manual must not downgrade to AI)
        let long_ai_tag = format!("{}_character_name", "a".repeat(60));
        assert!(long_ai_tag.len() > 64);
        db.add_tag(1, "shared_tag", ImageTagSource::Manual).unwrap();
        db.add_tags_for_image(
            1,
            &[
                ImageTag {
                    name: "shared_tag".to_string(),
                    source: ImageTagSource::Ai,
                },
                ImageTag {
                    name: long_ai_tag.clone(),
                    source: ImageTagSource::Ai,
                },
                ImageTag {
                    name: "1girl".to_string(),
                    source: ImageTagSource::Ai,
                },
            ],
        )
        .unwrap();
        // Missing image_id must silently succeed (no FK error on deleted image)
        db.add_tags_for_image(
            9999,
            &[ImageTag {
                name: "ghost".to_string(),
                source: ImageTagSource::Ai,
            }],
        )
        .unwrap();

        let tags1 = db.get_image_tags(1).unwrap();
        assert_eq!(tags1.len(), 3);
        assert!(tags1
            .iter()
            .any(|t| t.name == "shared_tag" && t.source == ImageTagSource::Manual));
        assert!(tags1
            .iter()
            .any(|t| t.name == long_ai_tag && t.source == ImageTagSource::Ai));

        // Image 1 now has AI tags, so only image 2 remains in list_images_for_retag
        let targets_after = db.list_images_for_retag().unwrap();
        assert_eq!(targets_after.iter().map(|t| t.0).collect::<Vec<_>>(), vec![2]);

        // delete_all_ai_tags removes only source='ai' (2 rows) and prunes orphan tags while keeping shared_tag
        let removed = db.delete_all_ai_tags().unwrap();
        assert_eq!(removed, 2);
        let tags1_after = db.get_image_tags(1).unwrap();
        assert_eq!(tags1_after.len(), 1);
        assert_eq!(tags1_after[0].name, "shared_tag");
        assert_eq!(tags1_after[0].source, ImageTagSource::Manual);
        let all_tags = db.list_all_tags(true).unwrap();
        assert_eq!(all_tags.len(), 1);
        assert_eq!(all_tags[0].name, "shared_tag");
    }

    #[test]
    fn ocr_text_is_indexed_in_fts5_and_preserved_across_memo_updates() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve_from(dir.path(), true, None, false).unwrap();
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        let db = ShioriDb::open(paths).unwrap();
        let id = db
            .insert_image(
                "C:\\cap\\scene1.png",
                1_700_000_000_000,
                Some("第1話"),
                Some(12.5),
                None,
                Some(1920),
                Some(1080),
                "image",
                None,
            )
            .unwrap();

        assert_eq!(db.get_image_ocr(id).unwrap(), None);
        assert_eq!(db.list_images_without_ocr(10, None).unwrap().len(), 1);

        db.set_image_ocr(id, "作画監督 山田太郎\n次回予告").unwrap();
        assert_eq!(
            db.get_image_ocr(id).unwrap().as_deref(),
            Some("作画監督 山田太郎\n次回予告")
        );
        assert!(db.list_images_without_ocr(10, None).unwrap().is_empty());

        // Searchable via both FTS5 (>=3 chars) and short LIKE (2 chars)
        let fts_hits = db
            .list_all_images(&ImageQuery {
                search: Some("作画監督".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(fts_hits.len(), 1);
        assert_eq!(fts_hits[0].id.0, id);

        let short_hits = db
            .list_all_images(&ImageQuery {
                search: Some("予告".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(short_hits.len(), 1);

        // Updating memo or title preserves OCR text in search_text
        db.update_image_memo(id, "良いカット").unwrap();
        db.update_image_title(id, "第1話 改").unwrap();
        let after_update = db
            .list_all_images(&ImageQuery {
                search: Some("山田太郎".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(after_update.len(), 1);
        assert_eq!(after_update[0].id.0, id);
    }
}
#[derive(Default)]
pub(crate) struct MediaEdits<'a> {
    pub tags: &'a [ImageTag],
    pub frame_data: Option<&'a str>,
    pub ambiguous: Option<i32>,
    pub timesheet: Option<&'a str>,
}
