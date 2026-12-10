use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection, OpenFlags, Row};

use crate::system::paths::AppPaths;
use crate::types::{
    ClipFrames, FiniteF64, ImageListRequest, ImageQuery, ImageRow, ImageSource, ImageTag,
    ImageTagSource, ImageTagsEntry, JsInt, MediaType, Settings, SortOrder, TagMode, TagWithCount,
};

#[derive(Clone)]
pub struct ShioriDb {
    pub paths: AppPaths,
    conn: Arc<Mutex<Option<Connection>>>,
    columns: Arc<HashSet<String>>,
    clip_frames_cache: Arc<Mutex<HashMap<i64, ClipFrames>>>,
}

impl ShioriDb {
    pub fn open(paths: AppPaths) -> Self {
        let (conn, columns) = if paths.db_path.is_file() {
            match Connection::open_with_flags(
                &paths.db_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ) {
                Ok(c) => {
                    let _ = c.busy_timeout(Duration::from_secs(3));
                    let cols = read_image_columns(&c);
                    (Some(c), cols)
                }
                Err(e) => {
                    eprintln!("[shiori] failed to open DB ({}): {e}", paths.db_path.display());
                    (None, HashSet::new())
                }
            }
        } else {
            (None, HashSet::new())
        };

        Self {
            paths,
            conn: Arc::new(Mutex::new(conn)),
            columns: Arc::new(columns),
            clip_frames_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn is_open(&self) -> bool {
        self.conn.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    pub fn read_settings(&self) -> Settings {
        if let Ok(text) = std::fs::read_to_string(&self.paths.settings_path) {
            if let Ok(parsed) = serde_json::from_str::<Settings>(&text) {
                return parsed;
            }
        }
        Settings::default()
    }

    fn select_columns_sql(&self) -> String {
        let has = |name: &str| self.columns.contains(name);
        let col = |name: &str, default_expr: &str| {
            if has(name) {
                format!("i.{name}")
            } else {
                format!("{default_expr} AS {name}")
            }
        };
        [
            "i.id".to_string(),
            "i.filepath".to_string(),
            "i.captured_at".to_string(),
            col("original_captured_at", "NULL"),
            col("title", "NULL"),
            col("current_time", "NULL"),
            col("url", "NULL"),
            col("memo", "NULL"),
            col("media_type", "'image'"),
            col("duration", "NULL"),
            col("fps", "NULL"),
            col("width", "NULL"),
            col("height", "NULL"),
            col("uncaptured_frames", "NULL"),
            col("ambiguous_frames", "NULL"),
            col("source_frames", "NULL"),
            col("unreported_frames", "NULL"),
            col("misaligned_frames", "NULL"),
            col("anime_missing_frames", "NULL"),
            col("thumb_path", "NULL"),
            col("source", "'capture'"),
        ]
        .join(", ")
    }

    fn build_where(&self, q: &ImageQuery, params: &mut Vec<Value>) -> String {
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
            let terms: Vec<&str> = search.split_whitespace().filter(|s| !s.is_empty()).collect();
            let has_search_text = self.columns.contains("search_text");
            for term in terms {
                let like = format!("%{}%", term.to_lowercase());
                if has_search_text {
                    clauses.push("(LOWER(COALESCE(i.search_text, '')) LIKE ? OR LOWER(COALESCE(i.title, '')) LIKE ? OR LOWER(COALESCE(i.memo, '')) LIKE ?)".to_string());
                    params.push(Value::Text(like.clone()));
                    params.push(Value::Text(like.clone()));
                    params.push(Value::Text(like));
                } else {
                    clauses.push("(LOWER(COALESCE(i.title, '')) LIKE ? OR LOWER(COALESCE(i.memo, '')) LIKE ?)".to_string());
                    params.push(Value::Text(like.clone()));
                    params.push(Value::Text(like));
                }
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
                if self.columns.contains("host") {
                    clauses.push("i.host = ?".to_string());
                    params.push(Value::Text(site.clone()));
                } else {
                    clauses.push("COALESCE(i.url, '') LIKE ?".to_string());
                    params.push(Value::Text(format!("%{site}%")));
                }
            }
        }

        if let Some(mt) = q.media_type {
            match mt {
                MediaType::Video => clauses.push("i.media_type = 'video'".to_string()),
                MediaType::Image => {
                    clauses.push("(i.media_type IS NULL OR i.media_type != 'video')".to_string())
                }
            }
        }

        if let Some(ref tags) = q.tags {
            if !tags.is_empty() {
                let is_or = q.tag_mode == Some(TagMode::Or);
                if is_or {
                    let placeholders = vec!["?"; tags.len()].join(",");
                    clauses.push(format!(
                        "EXISTS (SELECT 1 FROM image_tags it JOIN tags t ON t.id = it.tag_id WHERE it.image_id = i.id AND t.name IN ({placeholders}))"
                    ));
                    for tag in tags {
                        params.push(Value::Text(tag.clone()));
                    }
                } else {
                    for tag in tags {
                        clauses.push(
                            "EXISTS (SELECT 1 FROM image_tags it JOIN tags t ON t.id = it.tag_id WHERE it.image_id = i.id AND t.name = ?)".to_string(),
                        );
                        params.push(Value::Text(tag.clone()));
                    }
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
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let Some(conn) = guard.as_ref() else {
            return Ok(Vec::new());
        };

        let mut params: Vec<Value> = Vec::new();
        let mut where_sql = self.build_where(&req.as_query(), &mut params);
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
            i64::from(req.limit.unwrap_or(100).clamp(1, 500))
        };
        params.push(Value::Integer(limit));

        let sql = format!(
            "SELECT {} FROM images i WHERE {} {} LIMIT ?",
            self.select_columns_sql(),
            where_sql,
            order_sql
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
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let Some(conn) = guard.as_ref() else {
            return Ok(0);
        };
        let mut params: Vec<Value> = Vec::new();
        let where_sql = self.build_where(query, &mut params);
        let sql = format!("SELECT COUNT(*) FROM images i WHERE {where_sql}");
        let count: i64 = conn
            .query_row(&sql, params_from_iter(params), |r| r.get(0))
            .map_err(|e| e.to_string())?;
        Ok(count.min(i64::from(i32::MAX)) as i32)
    }

    pub fn list_all_images(&self, query: &ImageQuery) -> Result<Vec<ImageRow>, String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let Some(conn) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        let mut params: Vec<Value> = Vec::new();
        let where_sql = self.build_where(query, &mut params);
        let sql = format!(
            "SELECT {} FROM images i WHERE {} ORDER BY i.captured_at DESC, i.id DESC LIMIT 5000",
            self.select_columns_sql(),
            where_sql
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
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let Some(conn) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        if !self.columns.contains("host") {
            return Ok(Vec::new());
        }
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

    pub fn list_all_tags(&self, include_ai: bool) -> Result<Vec<TagWithCount>, String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let Some(conn) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        let sql = if include_ai {
            "SELECT t.name,
                    CASE WHEN SUM(CASE WHEN it.source = 'manual' THEN 1 ELSE 0 END) > 0 THEN 'manual' ELSE 'ai' END AS src,
                    COUNT(*) AS cnt
             FROM image_tags it
             JOIN tags t ON t.id = it.tag_id
             GROUP BY t.id
             ORDER BY (src = 'manual') DESC, cnt DESC, t.name ASC"
        } else {
            "SELECT t.name, 'manual' AS src, COUNT(*) AS cnt
             FROM image_tags it
             JOIN tags t ON t.id = it.tag_id
             WHERE it.source = 'manual'
             GROUP BY t.id
             ORDER BY cnt DESC, t.name ASC"
        };
        let mut stmt = match conn.prepare(sql) {
            Ok(s) => s,
            Err(_) => return Ok(Vec::new()),
        };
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

    pub fn get_image(&self, id: i64) -> Result<Option<ImageRow>, String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let Some(conn) = guard.as_ref() else {
            return Ok(None);
        };
        let sql = format!(
            "SELECT {} FROM images i WHERE i.id = ?",
            self.select_columns_sql()
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([id], row_to_image)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    pub fn get_image_tags(&self, image_id: i64) -> Result<Vec<ImageTag>, String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let Some(conn) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        let mut stmt = match conn.prepare(
            "SELECT t.name, it.source
             FROM image_tags it
             JOIN tags t ON t.id = it.tag_id
             WHERE it.image_id = ?
             ORDER BY (it.source = 'manual') DESC, t.name ASC",
        ) {
            Ok(s) => s,
            Err(_) => return Ok(Vec::new()),
        };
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

    pub fn get_image_tags_bulk(&self, ids: &[i64]) -> Result<Vec<ImageTagsEntry>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let Some(conn) = guard.as_ref() else {
            return Ok(ids
                .iter()
                .map(|&image_id| ImageTagsEntry {
                    image_id: JsInt(image_id),
                    tags: Vec::new(),
                })
                .collect());
        };

        let mut grouped: HashMap<i64, Vec<ImageTag>> = HashMap::new();
        for &id in ids {
            grouped.entry(id).or_default();
        }

        let placeholders = vec!["?"; ids.len()].join(",");
        let sql = format!(
            "SELECT it.image_id, t.name, it.source
             FROM image_tags it
             JOIN tags t ON t.id = it.tag_id
             WHERE it.image_id IN ({placeholders})
             ORDER BY (it.source = 'manual') DESC, t.name ASC"
        );
        if let Ok(mut stmt) = conn.prepare(&sql) {
            let params: Vec<Value> = ids.iter().map(|&id| Value::Integer(id)).collect();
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
        }

        Ok(ids
            .iter()
            .map(|&image_id| ImageTagsEntry {
                image_id: JsInt(image_id),
                tags: grouped.remove(&image_id).unwrap_or_default(),
            })
            .collect())
    }

    pub fn get_timesheet(&self, image_id: i64) -> Result<Option<String>, String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let Some(conn) = guard.as_ref() else {
            return Ok(None);
        };
        let mut stmt = match conn.prepare("SELECT data FROM timesheets WHERE image_id = ?") {
            Ok(s) => s,
            Err(_) => return Ok(None),
        };
        let mut rows = stmt
            .query_map([image_id], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    pub fn resolve_media_path(&self, id: i64, kind: &str) -> Option<PathBuf> {
        let guard = self.conn.lock().ok()?;
        let conn = guard.as_ref()?;
        let (filepath, thumb_path): (String, Option<String>) = conn
            .query_row(
                "SELECT filepath, thumb_path FROM images WHERE id = ?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()?;

        if kind == "thumb" {
            if let Some(tp) = thumb_path {
                let p = PathBuf::from(&tp);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        let p = PathBuf::from(&filepath);
        if p.is_file() {
            Some(p)
        } else {
            None
        }
    }

    pub fn get_clip_frames(&self, image_id: i64, ffmpeg_path: &Path) -> ClipFrames {
        if let Ok(cache) = self.clip_frames_cache.lock() {
            if let Some(hit) = cache.get(&image_id) {
                return hit.clone();
            }
        }

        let empty = ClipFrames {
            pts: Vec::new(),
            dur: Vec::new(),
            source_based: false,
            quality: Vec::new(),
            gaps: Vec::new(),
        };

        let Some(video_path) = self.resolve_media_path(image_id, "media") else {
            return empty;
        };
        if !ffmpeg_path.exists() {
            return empty;
        }

        let pts = extract_video_frame_pts(ffmpeg_path, &video_path);
        if pts.is_empty() {
            return empty;
        }

        let table_json: Option<String> = self.conn.lock().ok().and_then(|g| {
            g.as_ref().and_then(|c| {
                c.query_row(
                    "SELECT data FROM video_frames WHERE image_id = ?",
                    [image_id],
                    |r| r.get::<_, String>(0),
                )
                .ok()
            })
        });

        let result = build_clip_frames(&pts, table_json.as_deref());
        if let Ok(mut cache) = self.clip_frames_cache.lock() {
            cache.insert(image_id, result.clone());
        }
        result
    }
}

fn parse_tag_source(s: &str) -> ImageTagSource {
    if s.eq_ignore_ascii_case("ai") {
        ImageTagSource::Ai
    } else {
        ImageTagSource::Manual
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

fn read_image_columns(conn: &Connection) -> HashSet<String> {
    let mut set = HashSet::new();
    if let Ok(mut stmt) = conn.prepare("PRAGMA table_info(images)") {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) {
            for name in rows.flatten() {
                set.insert(name);
            }
        }
    }
    set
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

fn extract_video_frame_pts(ffmpeg: &Path, video_path: &Path) -> Vec<f64> {
    let output = match Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-i",
            &video_path.to_string_lossy(),
            "-vf",
            "showinfo",
            "-an",
            "-f",
            "null",
            "-",
        ])
        .output()
    {
        Ok(o) => o,
        Err(_) => return Vec::new(),
    };

    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut pts = Vec::new();
    for line in stderr.lines() {
        if let Some(pos) = line.find("pts_time:") {
            let rest = &line[pos + 9..];
            let token = rest.split_whitespace().next().unwrap_or("");
            if let Ok(v) = token.parse::<f64>() {
                if v.is_finite() {
                    pts.push(v);
                }
            }
        }
    }
    pts
}

fn file_frame_dur(pts: &[f64], i: usize) -> f64 {
    if i + 1 < pts.len() {
        pts[i + 1] - pts[i]
    } else if i > 0 {
        pts[i] - pts[i - 1]
    } else {
        0.0
    }
}

fn build_clip_frames(pts: &[f64], table_json: Option<&str>) -> ClipFrames {
    let fallback = || ClipFrames {
        pts: pts.iter().copied().map(FiniteF64::from).collect(),
        dur: (0..pts.len())
            .map(|i| FiniteF64::from(file_frame_dur(pts, i)))
            .collect(),
        source_based: false,
        quality: Vec::new(),
        gaps: Vec::new(),
    };

    let Some(raw) = table_json else {
        return fallback();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return fallback();
    };
    let Some(arr) = val.as_array() else {
        return fallback();
    };

    let mut out_pts = Vec::new();
    let mut out_dur = Vec::new();
    let mut out_quality = Vec::new();

    for item in arr {
        let Some(row) = item.as_array() else {
            return fallback();
        };
        if row.len() < 3 {
            return fallback();
        }
        let Some(frame_idx) = row[1].as_u64().map(|n| n as usize) else {
            continue;
        };
        if frame_idx >= pts.len() {
            continue;
        }
        let captured = row[2].as_i64().unwrap_or(0) == 1;
        let misaligned = row.len() >= 5 && row[4].as_i64().unwrap_or(0) == 1;
        let q = if misaligned {
            4
        } else if captured {
            0
        } else {
            1
        };
        out_pts.push(FiniteF64::from(pts[frame_idx]));
        out_dur.push(FiniteF64::from(file_frame_dur(pts, frame_idx)));
        out_quality.push(q);
    }

    if out_pts.is_empty() {
        return fallback();
    }

    ClipFrames {
        pts: out_pts,
        dur: out_dur,
        source_based: true,
        quality: out_quality,
        gaps: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn lists_and_counts_images_from_isolated_db() {
        let tmp = tempdir().unwrap();
        let mut paths = AppPaths::resolve_from(tmp.path(), true, None, false).unwrap();
        paths.ensure_initialized().unwrap();

        {
            let conn = Connection::open(&paths.db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE images (
                    id INTEGER PRIMARY KEY,
                    filepath TEXT NOT NULL,
                    captured_at INTEGER NOT NULL,
                    title TEXT,
                    media_type TEXT DEFAULT 'image',
                    host TEXT
                );
                INSERT INTO images (id, filepath, captured_at, title, media_type, host)
                VALUES (1, 'C:\\a.png', 1700000000000, 'Episode 1', 'image', 'abema.tv'),
                       (2, 'C:\\b.webm', 1700000010000, 'Episode 2', 'video', 'nicovideo.jp');",
            )
            .unwrap();
        }

        let db = ShioriDb::open(paths);
        assert!(db.is_open());
        assert_eq!(db.count_images(&ImageQuery::default()).unwrap(), 2);

        let videos = db
            .list_images(&ImageListRequest {
                media_type: Some(MediaType::Video),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0].id, JsInt(2));
        assert_eq!(db.list_sites().unwrap(), vec!["abema.tv", "nicovideo.jp"]);
    }
}
