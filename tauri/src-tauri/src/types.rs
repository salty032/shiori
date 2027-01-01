use serde::{Deserialize, Serialize};
use specta::datatype::DataType;
use specta::{Type, Types};

/// 64-bit integer (SQLite row IDs, epoch-ms timestamps) serialized as a standard JSON number.
/// Exports to TypeScript as non-nullable `number` (safe up to 2^53 - 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct JsInt(pub i64);

impl Type for JsInt {
    fn definition(types: &mut Types) -> DataType {
        i32::definition(types)
    }
}

impl From<i64> for JsInt {
    fn from(v: i64) -> Self {
        Self(v)
    }
}

impl From<JsInt> for i64 {
    fn from(v: JsInt) -> Self {
        v.0
    }
}

/// Finite 64-bit float (durations, timestamps, PTS seconds) exported as non-nullable `number`.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct FiniteF64(pub f64);

impl Type for FiniteF64 {
    fn definition(types: &mut Types) -> DataType {
        i32::definition(types)
    }
}

impl FiniteF64 {
    pub fn from_finite(v: f64) -> Option<Self> {
        if v.is_finite() {
            Some(Self(v))
        } else {
            None
        }
    }
}

impl From<f64> for FiniteF64 {
    fn from(v: f64) -> Self {
        Self(if v.is_finite() { v } else { 0.0 })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Ja,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum VideoExportFormat {
    Original,
    H264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum CaptureResize {
    Source,
    Fhd,
    Hd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum TagMode {
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    DateDesc,
    DateAsc,
    Random,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum MediaType {
    Image,
    Video,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum ImageTagSource {
    Manual,
    Ai,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum ImageSource {
    Capture,
    Import,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ImageRow {
    pub id: JsInt,
    pub filepath: String,
    pub captured_at: JsInt,
    pub original_captured_at: Option<JsInt>,
    pub title: Option<String>,
    pub current_time: Option<FiniteF64>,
    pub url: Option<String>,
    pub memo: Option<String>,
    pub media_type: Option<MediaType>,
    pub duration: Option<FiniteF64>,
    pub fps: Option<FiniteF64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub uncaptured_frames: Option<i32>,
    pub ambiguous_frames: Option<i32>,
    pub source_frames: Option<i32>,
    pub unreported_frames: Option<i32>,
    pub misaligned_frames: Option<i32>,
    pub anime_missing_frames: Option<i32>,
    pub thumb_path: Option<String>,
    pub source: ImageSource,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ImageTag {
    pub name: String,
    pub source: ImageTagSource,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ImageTagsEntry {
    pub image_id: JsInt,
    pub tags: Vec<ImageTag>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct TagWithCount {
    pub name: String,
    pub source: ImageTagSource,
    pub count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, Type)]
#[serde(rename_all = "camelCase")]
pub struct ImageQuery {
    pub exclude_ids: Option<Vec<JsInt>>,
    pub search: Option<String>,
    pub after: Option<JsInt>,
    pub site: Option<String>,
    pub media_type: Option<MediaType>,
    pub tags: Option<Vec<String>>,
    pub tag_mode: Option<TagMode>,
    pub to_date: Option<JsInt>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, Type)]
#[serde(rename_all = "camelCase")]
pub struct ImageListRequest {
    pub exclude_ids: Option<Vec<JsInt>>,
    pub search: Option<String>,
    pub after: Option<JsInt>,
    pub site: Option<String>,
    pub media_type: Option<MediaType>,
    pub tags: Option<Vec<String>>,
    pub tag_mode: Option<TagMode>,
    pub to_date: Option<JsInt>,
    pub limit: Option<i32>,
    pub before: Option<JsInt>,
    pub before_id: Option<JsInt>,
    pub sort_order: Option<SortOrder>,
}

impl ImageListRequest {
    pub fn as_query(&self) -> ImageQuery {
        ImageQuery {
            exclude_ids: self.exclude_ids.clone(),
            search: self.search.clone(),
            after: self.after,
            site: self.site.clone(),
            media_type: self.media_type,
            tags: self.tags.clone(),
            tag_mode: self.tag_mode,
            to_date: self.to_date,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ClipGap {
    pub after_index: u32,
    pub missing: i32,
    pub measured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anime_missing: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ClipFrames {
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub interrupted: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub file_pts_range: Option<[FiniteF64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub row_key: Option<String>,
    pub pts: Vec<FiniteF64>,
    pub dur: Vec<FiniteF64>,
    pub source_based: bool,
    pub quality: Vec<u8>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub gaps: Vec<ClipGap>,
    /// Pictures and source frames could not be confirmed to belong together (`StoredFrame`).
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub unconfirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub thumbnail_size: i32,
    pub capture_hotkey: String,
    pub clip_hotkey: String,
    pub clip_max_seconds: i32,
    pub clip_notify: bool,
    pub capture_notify: bool,
    pub replay_enabled: bool,
    pub replay_seconds: i32,
    pub replay_hotkey: String,
    pub low_memory_mode: bool,
    pub allowed_extension_ids: Vec<String>,
    pub show_ai_tags: bool,
    pub theme: Theme,
    pub language: Lang,
    pub video_export_format: VideoExportFormat,
    pub capture_resize: CaptureResize,
    pub video_resize: CaptureResize,
    pub capture_root: Option<String>,
    pub previous_capture_roots: Vec<String>,
    pub last_run_version: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            thumbnail_size: 230,
            capture_hotkey: "Alt+S".to_string(),
            clip_hotkey: "Alt+D".to_string(),
            clip_max_seconds: 30,
            clip_notify: true,
            capture_notify: true,
            replay_enabled: false,
            replay_seconds: 10,
            replay_hotkey: "Alt+R".to_string(),
            low_memory_mode: false,
            allowed_extension_ids: Vec::new(),
            show_ai_tags: false,
            theme: Theme::System,
            language: Lang::Ja,
            video_export_format: VideoExportFormat::Original,
            capture_resize: CaptureResize::Source,
            video_resize: CaptureResize::Fhd,
            capture_root: None,
            previous_capture_roots: Vec::new(),
            last_run_version: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, Type)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    pub thumbnail_size: Option<i32>,
    pub clip_max_seconds: Option<i32>,
    pub clip_notify: Option<bool>,
    pub capture_notify: Option<bool>,
    pub replay_enabled: Option<bool>,
    pub replay_seconds: Option<i32>,
    pub low_memory_mode: Option<bool>,
    pub show_ai_tags: Option<bool>,
    pub theme: Option<Theme>,
    pub language: Option<Lang>,
    pub video_export_format: Option<VideoExportFormat>,
    pub capture_resize: Option<CaptureResize>,
    pub video_resize: Option<CaptureResize>,
    pub last_run_version: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DeleteImageOutcome {
    pub ok: bool,
    pub id: JsInt,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct StorageInfo {
    pub capture_dir: String,
    pub capture_bytes: JsInt,
    pub thumbnail_bytes: JsInt,
    pub db_bytes: JsInt,
    pub model_bytes: JsInt,
    pub image_count: i32,
    pub video_count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DragResult {
    pub requested: i32,
    pub copied: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct RepairThumbsResult {
    pub repaired: i32,
    pub failed: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum SettingsLoadProblem {
    Corrupt,
    Unreadable,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PendingNotice {
    pub level: String,
    pub message: String,
    pub sticky: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BootInfo {
    pub first_run: bool,
    pub app_version: String,
    pub http_port: u16,
    pub data_dir: String,
    pub db_path: String,
    pub db_found: bool,
    pub is_dev_isolated: bool,
    pub cloned_from_prod: bool,
    pub total_images: i32,
    pub settings: Settings,
    pub settings_load_problem: Option<SettingsLoadProblem>,
    pub db_backup_failed: bool,
    pub pending_notices: Vec<PendingNotice>,
    pub open_settings_on_boot: bool,
    pub updated_to_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum LibraryImportMode {
    Restore,
    Receive,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TrimVideoResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_id: Option<JsInt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TrimProgress {
    pub ratio: FiniteF64,
    pub phase: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ProgressEvent {
    pub current: i32,
    pub total: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ExportImagesResult {
    pub canceled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exportable: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_failed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_converted: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ShareExportResult {
    pub canceled: bool,
    /// Set together with `exportable` when nothing was written because originals are missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exportable: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ShareImportResult {
    pub canceled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ImportFilesResult {
    pub count: i32,
    pub errors: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardPasteResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<JsInt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ChooseCaptureRootResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<JsInt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TaggerDeleteResult {
    pub removed_tags: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TaggerDoneEvent {
    pub image_id: JsInt,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TaggerRetagDoneEvent {
    pub tagged: i32,
    pub canceled: bool,
}
