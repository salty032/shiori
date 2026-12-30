//! Differential parity probe CLI (`Rust Anything` style):
//! Reads a JSON command on stdin, runs the real `shiori_lib` Rust implementation against an
//! isolated temp directory/SQLite DB, and prints canonical JSON results on stdout so
//! `tauri/tests/differential-parity.test.ts` can assert 100% behavioral equivalence with
//! Electron's original TypeScript code in `app/src/`.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{json, Value};

use shiori_lib::browser::hotkey::normalize_capture_hotkey;
use shiori_lib::capture::share::{parse_share_entry, ShareEntryParse};
use shiori_lib::db::normalize::{
    build_search_text, normalize_search_text, search_terms, url_host,
};
use shiori_lib::db::timesheet::{sanitize_timesheet_json, sanitize_timesheet_json_max_frame};
use shiori_lib::db::ShioriDb;
use shiori_lib::system::move_captures::plan_capture_move;
use shiori_lib::system::paths::AppPaths;
use shiori_lib::system::settings::SettingsStore;
use shiori_lib::system::updater::{stale_pending_files, stale_root_files};
use shiori_lib::system::version_notice::{decide_version_notice, VersionNotice};
use shiori_lib::types::{
    ImageListRequest, ImageQuery, ImageSource, ImageTag, ImageTagSource, Lang, LibraryImportMode,
    MediaType, SettingsLoadProblem, SettingsPatch,
};
use shiori_lib::video::frames::{
    check_table_against_file, count_frame_table, find_clip_gaps, find_frame_divergence,
    match_frames_detailed, slice_frame_table, video_bitrate_for, FrameVerify, SourceFrame,
    StoredFrame,
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ProbeRequest {
    Normalize {
        texts: Vec<String>,
        urls: Vec<String>,
        pairs: Vec<(Option<String>, Option<String>)>,
        queries: Vec<String>,
    },
    Hotkey {
        inputs: Vec<String>,
    },
    Timesheet {
        inputs: Vec<String>,
        max_frames: Option<usize>,
    },
    Frames {
        sources: Vec<SourceFrameIn>,
        drawn_at: Vec<f64>,
        picture_changed: Option<Vec<bool>>,
        original_pts: Vec<f64>,
        trimmed_pts: Vec<f64>,
        in_sec: f64,
        bitrate_cases: Vec<(f64, Option<f64>)>,
    },
    ShareEntry {
        cases: Vec<ShareEntryCase>,
    },
    MovePlan {
        rows: Vec<(i64, String)>,
        roots: Vec<String>,
        new_root: String,
    },
    Updater {
        pending_names: Vec<String>,
        app_name: String,
        current_version: String,
        root_names: Vec<String>,
    },
    VersionNotice {
        cases: Vec<VersionNoticeCase>,
    },
    Settings {
        raw_json: Option<String>,
        patch: Option<SettingsPatch>,
    },
    Upgrade {
        database: PathBuf,
        settings: String,
    },
    DbScenario {
        steps: Vec<DbStep>,
    },
}

#[derive(Deserialize)]
struct SourceFrameIn {
    #[serde(rename = "mediaTime")]
    media_time: f64,
    #[serde(rename = "displayAt")]
    display_at: f64,
    #[serde(rename = "presentedFrames")]
    presented_frames: Option<i64>,
    #[serde(rename = "seekId")]
    seek_id: Option<u64>,
}

#[derive(Deserialize)]
struct ShareEntryCase {
    line: String,
    now_ms: i64,
    mode: LibraryImportMode,
}

#[derive(Deserialize)]
struct VersionNoticeCase {
    prev: Option<String>,
    current: String,
    notes: Option<Vec<String>>,
    lang: Lang,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum DbStep {
    Insert {
        filepath: String,
        captured_at: i64,
        original_captured_at: Option<i64>,
        title: Option<String>,
        current_time: Option<f64>,
        url: Option<String>,
        width: Option<i32>,
        height: Option<i32>,
        memo: Option<String>,
        media_type: String,
        duration: Option<f64>,
        fps: Option<f64>,
        thumb_path: Option<String>,
        source: ImageSource,
    },
    UpdateTitle {
        id: i64,
        title: String,
    },
    UpdateMemo {
        id: i64,
        memo: String,
    },
    AddTag {
        image_id: i64,
        name: String,
        source: ImageTagSource,
    },
    AddTagsForImage {
        image_id: i64,
        tags: Vec<ImageTag>,
    },
    AddTagBulk {
        image_ids: Vec<i64>,
        name: String,
        source: ImageTagSource,
    },
    RemoveTag {
        image_id: i64,
        name: String,
    },
    RemoveTagBulk {
        image_ids: Vec<i64>,
        name: String,
    },
    RemoveTagFromAll {
        name: String,
    },
    DeleteAllAiTags,
    SaveTimesheet {
        image_id: i64,
        data: String,
    },
    GetTimesheet {
        image_id: i64,
    },
    ListImages {
        req: ImageListRequest,
    },
    CountImages {
        query: ImageQuery,
    },
    ListSites,
    ListAllTags {
        include_ai: bool,
    },
    GetImageTagsBulk {
        image_ids: Vec<i64>,
    },
    DeleteImages {
        ids: Vec<i64>,
    },
}

fn temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "shiori-parity-{prefix}-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create parity temp dir");
    dir
}

struct CleanDir(PathBuf);
impl Drop for CleanDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_probe(req: ProbeRequest) -> Result<Value, String> {
    match req {
        ProbeRequest::Normalize {
            texts,
            urls,
            pairs,
            queries,
        } => {
            let normalized: Vec<String> = texts.iter().map(|s| normalize_search_text(s)).collect();
            let hosts: Vec<Option<String>> = urls.iter().map(|u| url_host(u)).collect();
            let search_texts: Vec<String> = pairs
                .iter()
                .map(|(t, m)| build_search_text(t.as_deref(), m.as_deref()))
                .collect();
            let terms: Vec<Vec<String>> = queries.iter().map(|q| search_terms(q)).collect();
            Ok(json!({
                "normalized": normalized,
                "hosts": hosts,
                "searchTexts": search_texts,
                "terms": terms,
            }))
        }
        ProbeRequest::Hotkey { inputs } => {
            let results: Vec<Option<String>> =
                inputs.iter().map(|s| normalize_capture_hotkey(s)).collect();
            Ok(json!({ "results": results }))
        }
        ProbeRequest::Timesheet { inputs, max_frames } => {
            let sanitized: Vec<String> = inputs
                .iter()
                .map(|s| match max_frames {
                    Some(max) => sanitize_timesheet_json_max_frame(s, max),
                    None => sanitize_timesheet_json(s),
                })
                .collect();
            Ok(json!({ "sanitized": sanitized }))
        }
        ProbeRequest::Frames {
            sources,
            drawn_at,
            picture_changed,
            original_pts,
            trimmed_pts,
            in_sec,
            bitrate_cases,
        } => {
            let src_frames: Vec<SourceFrame> = sources
                .into_iter()
                .map(|s| SourceFrame {
                    media_time: s.media_time,
                    display_at: s.display_at,
                    presented_at: None,
                    called_at: None,
                    presented_frames: s.presented_frames,
                    seek_id: s.seek_id,
                    thumb: None,
                })
                .collect();
            let matched = match_frames_detailed(&src_frames, &drawn_at, picture_changed.as_deref());
            let matched_rows = matched.as_ref().map(|m| m.matches.clone()).unwrap_or_default();
            let offset_ms = matched.as_ref().map(|m| m.offset_ms);
            let checked = check_table_against_file(&matched_rows, &original_pts);
            let counts = count_frame_table(&checked);
            let gaps = find_clip_gaps(&checked);
            let sliced = slice_frame_table(&checked, &original_pts, &trimmed_pts, in_sec);
            let divergence = find_frame_divergence(&drawn_at, &original_pts, None);
            let bitrates: Vec<u32> = bitrate_cases
                .into_iter()
                .map(|(supply, src)| video_bitrate_for(supply, src))
                .collect();

            let ser_frame = |f: &StoredFrame| {
                json!({
                    "mediaTime": f.media_time,
                    "frameIndex": f.frame_index,
                    "captured": f.captured,
                    "verified": match f.verified {
                        FrameVerify::Unknown => 0,
                        FrameVerify::Same => 1,
                        FrameVerify::Changed => 2,
                    },
                    "misaligned": f.misaligned,
                    "presentedFrames": f.presented_frames,
                    "animeGapMissing": f.anime_gap_missing,
                })
            };

            Ok(json!({
                "offsetMs": offset_ms,
                "matched": matched_rows.iter().map(ser_frame).collect::<Vec<_>>(),
                "checked": checked.iter().map(ser_frame).collect::<Vec<_>>(),
                "counts": {
                    "uncaptured": counts.uncaptured,
                    "sourceFrames": counts.source_frames,
                    "unreported": counts.unreported,
                    "misaligned": counts.misaligned,
                    "animeMissing": counts.anime_missing,
                },
                "gaps": gaps,
                "sliced": sliced.iter().map(ser_frame).collect::<Vec<_>>(),
                "divergence": divergence,
                "bitrates": bitrates,
            }))
        }
        ProbeRequest::ShareEntry { cases } => {
            let results: Vec<Value> = cases
                .into_iter()
                .map(|c| match parse_share_entry(&c.line, c.now_ms, c.mode) {
                    ShareEntryParse::Skip => json!({ "kind": "skip" }),
                    ShareEntryParse::Error(msg) => json!({ "kind": "error", "error": msg }),
                    ShareEntryParse::Ok(e) => json!({
                        "kind": "ok",
                        "value": {
                            "file": e.file,
                            "ext": e.ext,
                            "thumbFile": e.thumb_file,
                            "thumbExt": e.thumb_ext,
                            "capturedAt": e.captured_at,
                            "originalCapturedAt": e.original_captured_at,
                            "source": match e.source {
                                ImageSource::Capture => "capture",
                                ImageSource::Import => "import",
                            },
                            "title": e.title,
                            "currentTime": e.current_time,
                            "url": e.url,
                            "tags": e.tags,
                            "memo": e.memo,
                            "mediaType": match e.media_type {
                                MediaType::Image => "image",
                                MediaType::Video => "video",
                            },
                            "fps": e.fps,
                            "width": e.width,
                            "height": e.height,
                            "frameTableData": e.frame_table_data,
                            "frameTableFile": e.frame_table_file,
                            "ambiguousFrames": e.ambiguous_frames,
                            "timesheetData": e.timesheet_data,
                        }
                    }),
                })
                .collect();
            Ok(json!({ "results": results }))
        }
        ProbeRequest::MovePlan {
            rows,
            roots,
            new_root,
        } => {
            let root_paths: Vec<PathBuf> = roots.into_iter().map(PathBuf::from).collect();
            let targets = plan_capture_move(&rows, &root_paths, Path::new(&new_root));
            let items: Vec<Value> = targets
                .into_iter()
                .map(|t| {
                    json!({
                        "id": t.id,
                        "from": t.from.to_string_lossy(),
                        "to": t.to.to_string_lossy(),
                    })
                })
                .collect();
            Ok(json!({ "targets": items }))
        }
        ProbeRequest::Updater {
            pending_names,
            app_name,
            current_version,
            root_names,
        } => {
            let stale_pending = stale_pending_files(&pending_names, &app_name, &current_version);
            let stale_root = stale_root_files(&root_names);
            Ok(json!({
                "stalePending": stale_pending,
                "staleRoot": stale_root,
            }))
        }
        ProbeRequest::VersionNotice { cases } => {
            let results: Vec<Value> = cases
                .into_iter()
                .map(|c| {
                    match decide_version_notice(
                        c.prev.as_deref(),
                        &c.current,
                        c.notes.as_deref(),
                        c.lang,
                    ) {
                        VersionNotice::None => json!({ "kind": "none" }),
                        VersionNotice::WhatsNew { version, notes } => {
                            json!({ "kind": "whats-new", "version": version, "notes": notes })
                        }
                        VersionNotice::Toast { message } => {
                            json!({ "kind": "toast", "message": message })
                        }
                    }
                })
                .collect();
            Ok(json!({ "results": results }))
        }
        ProbeRequest::Settings { raw_json, patch } => {
            let dir = CleanDir(temp_dir("settings"));
            let path = dir.0.join("settings.json");
            if let Some(raw) = raw_json {
                std::fs::write(&path, raw).map_err(|e| e.to_string())?;
            }
            let store = SettingsStore::load(path);
            let loaded = store.get();
            let problem = store.consume_load_problem().map(|p| match p {
                SettingsLoadProblem::Corrupt => "corrupt",
                SettingsLoadProblem::Unreadable => "unreadable",
            });
            let patched = if let Some(p) = patch {
                let (updated, _) = store.apply_patch(p)?;
                Some(serde_json::to_value(updated).map_err(|e| e.to_string())?)
            } else {
                None
            };
            Ok(json!({
                "settings": loaded,
                "loadProblem": problem,
                "patched": patched,
            }))
        }
        ProbeRequest::Upgrade { database, settings } => {
            // Work exclusively on a copy. The test closes Electron's WAL connection first.
            let root = CleanDir(temp_dir("upgrade"));
            let mut paths = AppPaths::resolve_from(&root.0, false, None, false)?;
            paths.ensure_initialized()?;
            std::fs::copy(database, &paths.db_path).map_err(|e| e.to_string())?;
            std::fs::write(&paths.settings_path, &settings).map_err(|e| e.to_string())?;
            let mut compared = 0;
            for pass in 0..2 {
                let snap = shiori_lib::system::diag_log::backup_pre_v2_if_needed(
                    &paths.db_path, &paths.settings_path, &paths.backups_dir, "2.0.0",
                )?;
                if snap.is_some() != (pass == 0) {
                    return Err("Unexpected upgrade snapshot count".into());
                }
                let backup = paths.backups_dir.join("pre-v2");
                if std::fs::read_to_string(backup.join("settings.json")).map_err(|e| e.to_string())? != settings {
                    return Err("Settings snapshot changed".into());
                }
                let store = SettingsStore::load(paths.settings_path.clone());
                let db = ShioriDb::open(paths.clone()).map_err(|e| e.to_string())?;
                store.record_last_run_version("2.0.0");
                let bases = paths.allowed_media_bases(&store.get());
                for id in 1..=3 {
                    let path = db.resolve_media_path(id, "media", &bases).ok_or("missing original")?;
                    if std::fs::read_to_string(path).map_err(|e| e.to_string())? != format!("original {id}") {
                        return Err("Original changed".into());
                    }
                }
                let conn = rusqlite::Connection::open(&paths.db_path).map_err(|e| e.to_string())?;
                conn.execute("ATTACH DATABASE ? AS old", [backup.join("Shiori.db").to_string_lossy()])
                    .map_err(|e| e.to_string())?;
                for table in ["images", "tags", "image_tags", "timesheets", "video_frames", "app_meta"] {
                    for (a, b) in [("old", "main"), ("main", "old")] {
                        // Existing media must never acquire a deletion digest on upgrade.
                        // Compare every original column and require NULL in the added one.
                        let select = |schema: &str| {
                            let extra = if schema == "old" && table == "images" { ", NULL" } else { "" };
                            format!("SELECT *{extra} FROM {schema}.{table}")
                        };
                        let sql = format!("SELECT EXISTS({} EXCEPT {})", select(a), select(b));
                        let changed: bool = conn.query_row(&sql, [], |r| r.get(0)).map_err(|e| e.to_string())?;
                        if changed {
                            return Err(format!("{table} changed on launch {pass}"));
                        }
                    }
                    compared += 1;
                }
            }
            Ok(json!({ "compared": compared, "settings": SettingsStore::load(paths.settings_path).get() }))
        }
        ProbeRequest::DbScenario { steps } => {
            let root = CleanDir(temp_dir("db"));
            let data_dir = root.0.join("data");
            let mut paths = AppPaths::resolve_from(&root.0, false, Some(data_dir), true)?;
            paths.ensure_initialized()?;
            let db = ShioriDb::open(paths).map_err(|e| format!("{e:?}"))?;

            let mut outputs = Vec::new();
            for step in steps {
                let out = match step {
                    DbStep::Insert {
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
                        source,
                    } => {
                        let id = db.insert_media_full(
                            &filepath,
                            captured_at,
                            original_captured_at,
                            title.as_deref(),
                            current_time,
                            url.as_deref(),
                            width,
                            height,
                            memo.as_deref(),
                            &media_type,
                            duration,
                            fps,
                            thumb_path.as_deref(),
                            source,
                        )?;
                        json!({ "id": id })
                    }
                    DbStep::UpdateTitle { id, title } => {
                        db.update_image_title(id, &title)?;
                        json!({ "ok": true })
                    }
                    DbStep::UpdateMemo { id, memo } => {
                        db.update_image_memo(id, &memo)?;
                        json!({ "ok": true })
                    }
                    DbStep::AddTag {
                        image_id,
                        name,
                        source,
                    } => {
                        db.add_tag(image_id, &name, source)?;
                        json!({ "ok": true })
                    }
                    DbStep::AddTagsForImage { image_id, tags } => {
                        db.add_tags_for_image(image_id, &tags)?;
                        json!({ "ok": true })
                    }
                    DbStep::AddTagBulk {
                        image_ids,
                        name,
                        source,
                    } => {
                        db.add_tag_bulk(&image_ids, &name, source)?;
                        json!({ "ok": true })
                    }
                    DbStep::RemoveTag { image_id, name } => {
                        db.remove_tag(image_id, &name)?;
                        json!({ "ok": true })
                    }
                    DbStep::RemoveTagBulk { image_ids, name } => {
                        db.remove_tag_bulk(&image_ids, &name)?;
                        json!({ "ok": true })
                    }
                    DbStep::RemoveTagFromAll { name } => {
                        let removed = db.remove_tag_from_all(&name)?;
                        json!({ "removed": removed })
                    }
                    DbStep::DeleteAllAiTags => {
                        let removed = db.delete_all_ai_tags()?;
                        json!({ "removed": removed })
                    }
                    DbStep::SaveTimesheet { image_id, data } => {
                        db.save_timesheet(image_id, &data)?;
                        json!({ "ok": true })
                    }
                    DbStep::GetTimesheet { image_id } => {
                        let data = db.get_timesheet(image_id)?;
                        json!({ "data": data })
                    }
                    DbStep::ListImages { req } => {
                        let rows = db.list_images(&req)?;
                        serde_json::to_value(rows).map_err(|e| e.to_string())?
                    }
                    DbStep::CountImages { query } => {
                        let count = db.count_images(&query)?;
                        json!({ "count": count })
                    }
                    DbStep::ListSites => {
                        let sites = db.list_sites()?;
                        json!({ "sites": sites })
                    }
                    DbStep::ListAllTags { include_ai } => {
                        let tags = db.list_all_tags(include_ai)?;
                        serde_json::to_value(tags).map_err(|e| e.to_string())?
                    }
                    DbStep::GetImageTagsBulk { image_ids } => {
                        let entries = db.get_image_tags_bulk(&image_ids)?;
                        serde_json::to_value(entries).map_err(|e| e.to_string())?
                    }
                    DbStep::DeleteImages { ids } => {
                        let outcomes = db.delete_images_bulk(&ids)?;
                        serde_json::to_value(outcomes).map_err(|e| e.to_string())?
                    }
                };
                outputs.push(out);
            }
            Ok(json!({ "outputs": outputs }))
        }
    }
}

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("read stdin");
    let req: ProbeRequest = serde_json::from_str(&input).expect("parse ProbeRequest JSON");
    match run_probe(req) {
        Ok(val) => {
            println!("{}", serde_json::to_string(&val).unwrap());
        }
        Err(err) => {
            eprintln!("parity_probe error: {err}");
            std::process::exit(1);
        }
    }
}
