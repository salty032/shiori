use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use image::imageops::FilterType;
use image::DynamicImage;
use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};
use tokio::sync::{watch, Mutex as TokioMutex};

use crate::db::ShioriDb;
use crate::system::busy::{BusyTaskKind, BusyTasks};
use crate::system::settings::SettingsStore;
use crate::system::tasks::{ExclusiveTask, ProgressThrottle};
use crate::types::{
    ImageTag, ImageTagSource, JsInt, ProgressEvent, TaggerDoneEvent, TaggerRetagDoneEvent,
};

pub const MODEL_SUBDIR: &str = "wd-vit-tagger-v3";
pub const MODEL_FILENAME: &str = "model.onnx";
pub const TAGS_FILENAME: &str = "selected_tags.csv";

pub const MODEL_URL: &str =
    "https://huggingface.co/SmilingWolf/wd-vit-tagger-v3/resolve/main/model.onnx";
pub const TAGS_URL: &str =
    "https://huggingface.co/SmilingWolf/wd-vit-tagger-v3/resolve/main/selected_tags.csv";

/// Pinned SHA-256 digests from HuggingFace main (matches `app/src/main/capture/tagger.ts`).
pub const MODEL_SHA256: &str = "35f23693620b668f4d53fd3c62bf65e40af739bc52c7eb0fbc49258b58d065b6";
pub const TAGS_SHA256: &str = "298633d94d0031d2081c0893f29c82eab7f0df00b08483ba8f29d1e979441217";

pub const THRESHOLD_GENERAL: f32 = 0.35;
pub const THRESHOLD_CHARACTER: f32 = 0.85;
pub const INPUT_SIZE: u32 = 448;

const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_MODEL_BYTES: u64 = 600 * 1024 * 1024;
const MAX_CSV_BYTES: u64 = 5 * 1024 * 1024;
const IDLE_UNLOAD_DURATION: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagEntry {
    pub name: String,
    pub category: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TagResult {
    pub name: String,
    pub category: i32,
    pub score: f32,
}

/// Abstract inference backend so unit tests can verify idle-unload recovery, serialized
/// execution, and delete-during-run ordering without needing a 360MB ONNX file.
pub trait InferenceSessionBackend: Send {
    fn run(&mut self, nhwc_f32: Vec<f32>) -> Result<Vec<f32>, String>;
}

pub trait SessionFactory: Send + Sync {
    fn create(&self, model_path: &Path) -> Result<Box<dyn InferenceSessionBackend>, String>;
}

struct OrtSessionBackend {
    session: Session,
}

impl InferenceSessionBackend for OrtSessionBackend {
    fn run(&mut self, nhwc_f32: Vec<f32>) -> Result<Vec<f32>, String> {
        let size = INPUT_SIZE as usize;
        let tensor = Tensor::<f32>::from_array(([1usize, size, size, 3], nhwc_f32))
            .map_err(|e| format!("Failed to construct input tensor: {e}"))?;
        let outputs = self
            .session
            .run(ort::inputs![tensor])
            .map_err(|e| format!("ONNX inference failed: {e}"))?;
        if outputs.len() == 0 {
            return Err("ONNX session returned no outputs".to_string());
        }
        let (_shape, data) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("Failed to extract output scores: {e}"))?;
        Ok(data.to_vec())
    }
}

struct OrtSessionFactory {
    env: OnceLock<Result<Environment, String>>,
}

impl OrtSessionFactory {
    fn new() -> Self {
        Self {
            env: OnceLock::new(),
        }
    }

    fn environment(&self) -> Result<&Environment, String> {
        self.env
            .get_or_init(|| {
                ort::init()
                    .with_name("shiori-tagger")
                    .build()
                    .map_err(|e| format!("Failed to initialize ONNX Runtime: {e}"))
            })
            .as_ref()
            .map_err(|e| e.clone())
    }
}

impl SessionFactory for OrtSessionFactory {
    fn create(&self, model_path: &Path) -> Result<Box<dyn InferenceSessionBackend>, String> {
        let env = self.environment()?;
        let session = Session::builder(env)
            .map_err(|e| format!("Failed to create ONNX SessionBuilder: {e}"))?
            .commit_from_file(model_path)
            .map_err(|e| format!("Failed to load ONNX model ({}): {e}", model_path.display()))?;
        Ok(Box::new(OrtSessionBackend { session }))
    }
}

struct InferenceState {
    session: Option<Box<dyn InferenceSessionBackend>>,
    tag_list: Vec<TagEntry>,
}

struct InFlightEnsure {
    done_rx: watch::Receiver<Option<Result<(), String>>>,
}

#[derive(Default)]
struct Downloads {
    closing: bool,
    active: Option<watch::Sender<bool>>,
}

struct TaggerInner {
    model_dir: PathBuf,
    factory: Arc<dyn SessionFactory>,
    inference: Arc<TokioMutex<InferenceState>>,
    verified_paths: Arc<StdMutex<HashSet<PathBuf>>>,
    ensure_lock: Arc<TokioMutex<Option<InFlightEnsure>>>,
    downloads: StdMutex<Downloads>,
    idle_generation: Arc<AtomicU64>,
    idle_unload_duration: Duration,
}

#[derive(Clone)]
pub struct TaggerService {
    inner: Arc<TaggerInner>,
}

impl TaggerService {
    pub fn new(models_root_dir: &Path) -> Self {
        Self::with_factory(
            models_root_dir.join(MODEL_SUBDIR),
            Arc::new(OrtSessionFactory::new()),
            IDLE_UNLOAD_DURATION,
        )
    }

    pub fn with_factory(
        model_dir: PathBuf,
        factory: Arc<dyn SessionFactory>,
        idle_unload_duration: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(TaggerInner {
                model_dir,
                factory,
                inference: Arc::new(TokioMutex::new(InferenceState {
                    session: None,
                    tag_list: Vec::new(),
                })),
                verified_paths: Arc::new(StdMutex::new(HashSet::new())),
                ensure_lock: Arc::new(TokioMutex::new(None)),
                downloads: StdMutex::default(),
                idle_generation: Arc::new(AtomicU64::new(0)),
                idle_unload_duration,
            }),
        }
    }

    pub fn model_dir(&self) -> &Path {
        &self.inner.model_dir
    }

    pub fn model_path(&self) -> PathBuf {
        self.inner.model_dir.join(MODEL_FILENAME)
    }

    pub fn tags_path(&self) -> PathBuf {
        self.inner.model_dir.join(TAGS_FILENAME)
    }

    pub fn is_model_downloaded(&self) -> bool {
        self.model_path().is_file() && self.tags_path().is_file()
    }

    pub async fn is_model_loaded(&self) -> bool {
        self.inner.inference.lock().await.session.is_some()
    }

    pub(crate) fn set_closing(&self, closing: bool) {
        self.inner.downloads.lock().unwrap_or_else(|e| e.into_inner()).closing = closing;
    }

    /// Cancels any active model download immediately (safe to call synchronously from shutdown/IPC).
    pub fn cancel_model_download(&self) {
        if let Ok(guard) = self.inner.downloads.lock() {
            if let Some(ref tx) = guard.active {
                let _ = tx.send(true);
            }
        }
    }

    /// Ensures the WD Tagger model + CSV are downloaded, SHA-256 verified, and loaded into memory.
    /// Concurrent callers share the same in-flight download/load task (matching `tagger.ts`).
    pub async fn ensure_model(&self, app: Option<AppHandle>) -> Result<(), String> {
        {
            let inf = self.inner.inference.lock().await;
            if inf.session.is_some() && !inf.tag_list.is_empty() {
                return Ok(());
            }
        }

        let mut rx = {
            let mut slot = self.inner.ensure_lock.lock().await;
            if let Some(ref existing) = *slot {
                existing.done_rx.clone()
            } else {
                let (cancel_tx, cancel_rx) = watch::channel(false);
                let (done_tx, done_rx) = watch::channel::<Option<Result<(), String>>>(None);
                {
                    let mut downloads = self.inner.downloads.lock().map_err(|_| "Download canceled")?;
                    if downloads.closing {
                        return Err("Download canceled".into());
                    }
                    downloads.active = Some(cancel_tx);
                }
                *slot = Some(InFlightEnsure {
                    done_rx: done_rx.clone(),
                });

                let svc = self.clone();
                tokio::spawn(async move {
                    let result = svc.load_model_inner(app, cancel_rx).await;
                    if let Ok(mut ac) = svc.inner.downloads.lock() {
                        ac.active = None;
                    }
                    {
                        let mut s = svc.inner.ensure_lock.lock().await;
                        *s = None;
                    }
                    let _ = done_tx.send(Some(result));
                });

                done_rx
            }
        };

        loop {
            if let Some(res) = rx.borrow().clone() {
                return res;
            }
            if rx.changed().await.is_err() {
                return Err("Model loader interrupted".to_string());
            }
        }
    }

    async fn load_model_inner(
        &self,
        app: Option<AppHandle>,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<(), String> {
        let dir = self.model_dir().to_path_buf();
        let mp = self.model_path();
        let tp = self.tags_path();
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create model directory {}: {e}", dir.display()))?;

        // 1. Ensure selected_tags.csv (no progress bar, matching tagger.ts:239)
        self.ensure_verified_file(TAGS_URL, &tp, TAGS_SHA256, None, MAX_CSV_BYTES, &mut cancel_rx)
            .await?;
        // 2. Ensure model.onnx (reports 0..1 progress to renderer)
        self.ensure_verified_file(
            MODEL_URL,
            &mp,
            MODEL_SHA256,
            app.clone(),
            MAX_MODEL_BYTES,
            &mut cancel_rx,
        )
        .await?;

        if *cancel_rx.borrow() {
            return Err("Download canceled".to_string());
        }

        // 3. Parse CSV & build ONNX Runtime session on blocking worker thread
        let tp_read = tp.clone();
        let mp_load = mp.clone();
        let factory = self.inner.factory.clone();
        let (parsed_tags, session) = tokio::task::spawn_blocking(move || {
            let csv = std::fs::read_to_string(&tp_read)
                .map_err(|e| format!("Failed to read {}: {e}", tp_read.display()))?;
            let tags = parse_tags_csv(&csv);
            if tags.is_empty() {
                return Err("selected_tags.csv is empty or invalid".to_string());
            }
            let session = factory.create(&mp_load)?;
            Ok::<_, String>((tags, session))
        })
        .await
        .map_err(|e| format!("Model load worker failed: {e}"))??;

        if *cancel_rx.borrow() {
            return Err("Download canceled".to_string());
        }

        {
            let mut inf = self.inner.inference.lock().await;
            inf.tag_list = parsed_tags;
            inf.session = Some(session);
        }
        self.schedule_idle_unload();
        Ok(())
    }

    async fn ensure_verified_file(
        &self,
        url: &str,
        dest: &Path,
        expected_sha256: &str,
        app: Option<AppHandle>,
        max_bytes: u64,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<(), String> {
        if *cancel_rx.borrow() {
            return Err("Download canceled".to_string());
        }

        let already_verified = self
            .inner
            .verified_paths
            .lock()
            .map(|set| set.contains(dest))
            .unwrap_or(false);
        if already_verified && dest.is_file() {
            return Ok(());
        }

        if dest.is_file() {
            let dest_clone = dest.to_path_buf();
            let actual = tokio::task::spawn_blocking(move || sha256_file(&dest_clone))
                .await
                .map_err(|e| format!("Hash worker failed: {e}"))??;
            if actual == expected_sha256 {
                if let Ok(mut set) = self.inner.verified_paths.lock() {
                    set.insert(dest.to_path_buf());
                }
                return Ok(());
            }
            crate::system::diag_log::log_warn(&format!(
                "[tagger] cached file failed hash check, re-downloading: {}",
                dest.display()
            ));
            if let Ok(mut set) = self.inner.verified_paths.lock() {
                set.remove(dest);
            }
            let _ = std::fs::remove_file(dest);
        }

        let mut last_emit = Instant::now() - Duration::from_secs(1);
        let mut last_pct: i32 = -1;
        download_file_verified(
            url,
            dest,
            max_bytes,
            Some(expected_sha256),
            DOWNLOAD_STALL_TIMEOUT,
            cancel_rx,
            move |progress| {
                if let Some(ref handle) = app {
                    let pct = (progress * 100.0).floor() as i32;
                    let now = Instant::now();
                    if progress >= 1.0
                        || pct != last_pct
                        || now.duration_since(last_emit) >= Duration::from_millis(25)
                    {
                        last_pct = pct;
                        last_emit = now;
                        let _ = handle.emit("shiori://tagger-download-progress", progress);
                    }
                }
            },
        )
        .await?;

        if let Ok(mut set) = self.inner.verified_paths.lock() {
            set.insert(dest.to_path_buf());
        }
        Ok(())
    }

    fn schedule_idle_unload(&self) {
        let gen = self.inner.idle_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let svc = self.clone();
        let delay = self.inner.idle_unload_duration;
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if svc.inner.idle_generation.load(Ordering::SeqCst) != gen {
                return;
            }
            let mut inf = svc.inner.inference.lock().await;
            if svc.inner.idle_generation.load(Ordering::SeqCst) != gen {
                return;
            }
            inf.session = None;
        });
    }

    /// Runs serialized ONNX tagging on `image_path` without blocking the async runtime or UI.
    /// Automatically reloads the model if it was unloaded due to idle timeout while downloaded.
    pub async fn run_tagger(&self, image_path: &Path) -> Result<Vec<TagResult>, String> {
        // Cancel any pending idle unload before entering the serialized queue
        self.inner.idle_generation.fetch_add(1, Ordering::SeqCst);

        // Self-heal if idle unload cleared the session between ensure_model() and run_tagger()
        {
            let needs_reload = {
                let inf = self.inner.inference.lock().await;
                inf.session.is_none() || inf.tag_list.is_empty()
            };
            if needs_reload {
                if !self.is_model_downloaded() {
                    return Err("Model not loaded (not downloaded)".to_string());
                }
                self.ensure_model(None).await?;
            }
        }

        // Acquire owned lock on the serialized inference state and run decode + inference on blocking pool
        let guard = self.inner.inference.clone().lock_owned().await;
        let path_owned = image_path.to_path_buf();
        let run_res = tokio::task::spawn_blocking(move || -> Result<Vec<TagResult>, String> {
            let mut guard = guard;
            let InferenceState {
                ref mut session,
                ref tag_list,
            } = *guard;
            let Some(sess) = session.as_mut() else {
                return Err("Model not loaded".to_string());
            };
            if tag_list.is_empty() {
                return Err("Tag list is empty".to_string());
            }

            let img = image::open(&path_owned)
                .map_err(|e| format!("Cannot decode image ({}): {e}", path_owned.display()))?;
            let input = preprocess_image_to_nhwc_f32(&img)?;
            let scores = sess.run(input)?;
            Ok(filter_tag_scores(tag_list, &scores))
        })
        .await
        .map_err(|e| format!("Tagger worker panicked: {e}"))?;

        self.schedule_idle_unload();
        run_res
    }

    /// Cancels any active download, waits for in-flight inference to finish, unloads session,
    /// clears verification cache, and removes model files from disk (matching `tagger.ts` S3-9).
    pub async fn delete_model(&self) {
        // Cancel idle timer
        self.inner.idle_generation.fetch_add(1, Ordering::SeqCst);

        // Cancel active download and wait for it to finish so .tmp -> rename cannot resurrect files
        self.cancel_model_download();
        let in_flight_rx = {
            let slot = self.inner.ensure_lock.lock().await;
            slot.as_ref().map(|e| e.done_rx.clone())
        };
        if let Some(mut rx) = in_flight_rx {
            while rx.borrow().is_none() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }

        // Wait for any in-flight inference job to finish before dropping session
        {
            let mut inf = self.inner.inference.lock().await;
            inf.session = None;
            inf.tag_list.clear();
        }

        let mp = self.model_path();
        let tp = self.tags_path();
        if let Ok(mut set) = self.inner.verified_paths.lock() {
            set.remove(&mp);
            set.remove(&tp);
        }

        let _ = std::fs::remove_file(&mp);
        let _ = std::fs::remove_file(&tp);
        let _ = std::fs::remove_file(tmp_path_for(&mp));
        let _ = std::fs::remove_file(tmp_path_for(&tp));
    }
}

/// Spawns non-blocking background auto-tagging after media registration
/// (direct port of `app/src/main/capture/captured-media.ts:75-86`).
pub fn spawn_auto_tag(
    app: AppHandle,
    db: ShioriDb,
    tagger: TaggerService,
    image_id: i64,
    image_path: PathBuf,
    report_error: bool,
) {
    if !tagger.is_model_downloaded() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let res = async {
            tagger.ensure_model(None).await?;
            tagger.run_tagger(&image_path).await
        }
        .await;

        match res {
            Ok(tags) => {
                let image_tags: Vec<ImageTag> = tags
                    .into_iter()
                    .map(|t| ImageTag {
                        name: t.name,
                        source: ImageTagSource::Ai,
                    })
                    .collect();
                let db_write = db.clone();
                let write_res = tokio::task::spawn_blocking(move || -> Result<bool, String> {
                    // Skip silently if image was deleted before tagging finished
                    if !matches!(db_write.get_image(image_id), Ok(Some(_))) {
                        return Ok(false);
                    }
                    db_write.add_tags_for_image(image_id, &image_tags)?;
                    Ok(true)
                })
                .await
                .map_err(|e| format!("DB task failed: {e}"))
                .and_then(|r| r);

                match write_res {
                    Ok(true) => {
                        let _ = app.emit(
                            "shiori://tagger-done",
                            TaggerDoneEvent {
                                image_id: JsInt(image_id),
                            },
                        );
                    }
                    Ok(false) => {}
                    Err(err) => {
                        crate::system::diag_log::log_error(&format!("[tagger] add_tags_for_image failed id={image_id}: {err}"));
                        if report_error {
                            let _ = app.emit("shiori://tagger-error", err);
                        }
                    }
                }
            }
            Err(err) => {
                crate::system::diag_log::log_error(&format!("[tagger] runTagger failed id={image_id}: {err}"));
                if report_error {
                    let _ = app.emit("shiori://tagger-error", err);
                }
            }
        }
    });
}

/// Runs batch AI tagging on all images that do not yet have any AI tags
/// (direct port of `app/src/main/ipc/ipc-tagger.ts` `taggerRetagAll`).
pub async fn run_retag_all(
    app: AppHandle,
    db: ShioriDb,
    settings_store: SettingsStore,
    tagger: TaggerService,
    busy: BusyTasks,
    retag_task: ExclusiveTask,
) {
    let Some(run) = retag_task.try_begin(Some((&busy, BusyTaskKind::Retag))) else {
        return;
    };

    let db_list = db.clone();
    let targets = tokio::task::spawn_blocking(move || db_list.list_images_for_retag().unwrap_or_default())
        .await
        .unwrap_or_default();
    let total = targets.len();
    let _ = app.emit(
        "shiori://tagger-retag-progress",
        ProgressEvent {
            current: 0,
            total: total as i32,
        },
    );

    let allowed_bases = db.paths.allowed_media_bases(&settings_store.get());
    let canonical_bases = db.paths.canonicalize_allowed_bases(&allowed_bases);
    let mut throttle = ProgressThrottle::new(total);
    let mut tagged: i32 = 0;

    let is_image_file = |p: &Path| -> bool {
        matches!(
            p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .as_deref(),
            Some("png" | "jpg" | "jpeg" | "webp" | "gif")
        )
    };

    for (idx, (id, filepath, thumb_path)) in targets.into_iter().enumerate() {
        if run.is_canceled() {
            break;
        }
        // Prefer thumbnail when present on disk; fall back to original filepath ONLY for images
        // (never feed a .webm/.mp4 directly to image::open when a video's thumbnail is missing).
        let resolved = thumb_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .and_then(|tp| {
                db.paths
                    .resolve_safe_media_path_canonical(Path::new(tp), &canonical_bases)
            })
            .or_else(|| {
                let fp = Path::new(filepath.as_str());
                if is_image_file(fp) {
                    db.paths
                        .resolve_safe_media_path_canonical(fp, &canonical_bases)
                } else {
                    None
                }
            });

        if let Some(resolved) = resolved {
            match tagger.run_tagger(&resolved).await {
                Ok(tags) => {
                    let image_tags: Vec<ImageTag> = tags
                        .into_iter()
                        .map(|t| ImageTag {
                            name: t.name,
                            source: ImageTagSource::Ai,
                        })
                        .collect();
                    let db_write = db.clone();
                    let write_res = tokio::task::spawn_blocking(move || {
                        db_write.add_tags_for_image(id, &image_tags)
                    })
                    .await
                    .map_err(|e| format!("DB task failed: {e}"))
                    .and_then(|r| r);
                    if let Err(err) = write_res {
                        crate::system::diag_log::log_error(&format!("[tagger] retagAll db write failed id={id}: {err}"));
                    } else {
                        tagged += 1;
                    }
                }
                Err(err) => {
                    crate::system::diag_log::log_warn(&format!("[tagger] retagAll skip id={id}: {err}"));
                }
            }
        } else {
            crate::system::diag_log::log_warn(&format!("[tagger] retagAll skip id={id}: path not resolvable"));
        }

        if throttle.should_send(idx + 1) {
            let _ = app.emit(
                "shiori://tagger-retag-progress",
                ProgressEvent {
                    current: (idx + 1) as i32,
                    total: total as i32,
                },
            );
        }
    }

    let _ = app.emit(
        "shiori://tagger-retag-done",
        TaggerRetagDoneEvent {
            tagged,
            canceled: run.is_canceled(),
        },
    );
}

/// Direct port of `parseTagsCSV` in `app/src/main/capture/tagger.ts`.
pub fn parse_tags_csv(csv: &str) -> Vec<TagEntry> {
    csv.lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| {
            let mut parts = line.split(',');
            let _row_id = parts.next()?;
            let name = parts.next()?.trim();
            let category_raw = parts.next()?.trim();
            if name.is_empty() {
                return None;
            }
            let category = category_raw.parse::<i32>().ok()?;
            Some(TagEntry {
                name: name.to_string(),
                category,
            })
        })
        .collect()
}

/// Preprocesses any decoded image to WD Tagger's `[1, 448, 448, 3]` NHWC float32 (0..=255)
/// aspect-preserving white-padded square tensor (exact port of `tagger.ts:304-327`).
pub fn preprocess_image_to_nhwc_f32(img: &DynamicImage) -> Result<Vec<f32>, String> {
    let ow = img.width();
    let oh = img.height();
    if ow == 0 || oh == 0 {
        return Err("Cannot preprocess empty image".to_string());
    }

    let size = INPUT_SIZE as usize;
    let scale = (f64::from(INPUT_SIZE) / f64::from(ow)).min(f64::from(INPUT_SIZE) / f64::from(oh));
    let rw = ((f64::from(ow) * scale).round() as i64).clamp(1, i64::from(INPUT_SIZE)) as u32;
    let rh = ((f64::from(oh) * scale).round() as i64).clamp(1, i64::from(INPUT_SIZE)) as u32;

    let resized = img.resize_exact(rw, rh, FilterType::Lanczos3).to_rgba8();
    let off_x = (size - rw as usize) / 2;
    let off_y = (size - rh as usize) / 2;

    let mut out = vec![255.0_f32; size * size * 3];
    for y in 0..rh as usize {
        for x in 0..rw as usize {
            let px = resized.get_pixel(x as u32, y as u32);
            let dst = ((y + off_y) * size + (x + off_x)) * 3;
            let a = px[3];
            if a == 255 {
                out[dst] = f32::from(px[0]);
                out[dst + 1] = f32::from(px[1]);
                out[dst + 2] = f32::from(px[2]);
            } else {
                // Composite semi-transparent pixels over white (255)
                let alpha = f32::from(a) / 255.0;
                let inv = 1.0 - alpha;
                out[dst] = f32::from(px[0]) * alpha + 255.0 * inv;
                out[dst + 1] = f32::from(px[1]) * alpha + 255.0 * inv;
                out[dst + 2] = f32::from(px[2]) * alpha + 255.0 * inv;
            }
        }
    }
    Ok(out)
}

/// Applies WD Tagger category filters & confidence thresholds (exact port of `tagger.ts:334-343`).
pub fn filter_tag_scores(tag_list: &[TagEntry], scores: &[f32]) -> Vec<TagResult> {
    let mut results = Vec::new();
    let len = tag_list.len().min(scores.len());
    for i in 0..len {
        let entry = &tag_list[i];
        if entry.category == 9 {
            continue; // skip rating
        }
        let score = scores[i];
        let threshold = if entry.category == 4 {
            THRESHOLD_CHARACTER
        } else {
            THRESHOLD_GENERAL
        };
        if score >= threshold {
            results.push(TagResult {
                name: entry.name.clone(),
                category: entry.category,
                score,
            });
        }
    }
    results.sort_by(|a, b| b.score.total_cmp(&a.score));
    results
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let file = File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format_hex_lower(&hasher.finalize()))
}

fn format_hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn tmp_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

fn replace_file_atomic(tmp_src: &Path, dest: &Path) -> Result<(), String> {
    #[cfg(windows)]
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(tmp_src, dest)
        .map_err(|e| format!("Failed to finalize {}: {e}", dest.display()))
}

async fn wait_canceled(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    while cancel_rx.changed().await.is_ok() {
        if *cancel_rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

/// Streams an HTTP response to `<dest>.tmp` while computing SHA-256, enforcing `max_bytes`,
/// per-chunk stall timeout, and instant cancellation. Cleans up `<dest>.tmp` on any failure.
pub async fn download_file_verified<F>(
    url: &str,
    dest: &Path,
    max_bytes: u64,
    expected_sha256: Option<&str>,
    stall_timeout: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(f64),
{
    if *cancel_rx.borrow() {
        return Err("Download canceled".to_string());
    }

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

    let mut resp = tokio::select! {
        biased;
        _ = wait_canceled(cancel_rx) => return Err("Download canceled".to_string()),
        res = tokio::time::timeout(stall_timeout, client.get(url).send()) => {
            res.map_err(|_| format!("Download timed out for {url}"))?
                .map_err(|e| format!("HTTP request failed for {url}: {e}"))?
        }
    };

    if !resp.status().is_success() {
        return Err(format!("HTTP {} downloading {url}", resp.status().as_u16()));
    }

    let total = resp.content_length().unwrap_or(0);
    if total > max_bytes {
        return Err(format!("Download too large (>{max_bytes} bytes): {url}"));
    }

    let temp_dest = tmp_path_for(dest);
    let write_res: Result<(u64, String), String> = async {
        let file = File::create(&temp_dest)
            .map_err(|e| format!("Failed to create {}: {e}", temp_dest.display()))?;
        let mut writer = BufWriter::with_capacity(256 * 1024, file);
        let mut hasher = Sha256::new();
        let mut received: u64 = 0;

        loop {
            if *cancel_rx.borrow() {
                return Err("Download canceled".to_string());
            }
            let chunk_opt = tokio::select! {
                biased;
                _ = wait_canceled(cancel_rx) => return Err("Download canceled".to_string()),
                res = tokio::time::timeout(stall_timeout, resp.chunk()) => {
                    res.map_err(|_| format!("Download stalled for {url}"))?
                        .map_err(|e| format!("Download read error for {url}: {e}"))?
                }
            };
            let Some(chunk) = chunk_opt else {
                break;
            };
            received = received.saturating_add(chunk.len() as u64);
            if received > max_bytes {
                return Err(format!("Download too large (>{max_bytes} bytes): {url}"));
            }
            writer
                .write_all(&chunk)
                .map_err(|e| format!("Write failed for {}: {e}", temp_dest.display()))?;
            hasher.update(&chunk);
            if total > 0 {
                on_progress((received as f64 / total as f64).clamp(0.0, 1.0));
            }
        }

        if total > 0 && received != total {
            return Err(format!(
                "Incomplete download for {url}: {received}/{total} bytes"
            ));
        }

        writer
            .flush()
            .map_err(|e| format!("Flush failed for {}: {e}", temp_dest.display()))?;
        drop(writer);

        Ok((received, format_hex_lower(&hasher.finalize())))
    }
    .await;

    let (_received, actual_sha256) = match write_res {
        Ok(v) => v,
        Err(err) => {
            let _ = std::fs::remove_file(&temp_dest);
            return Err(err);
        }
    };

    if let Some(expected) = expected_sha256 {
        if actual_sha256 != expected {
            let _ = std::fs::remove_file(&temp_dest);
            return Err(format!(
                "SHA-256 mismatch for {url}: expected {expected}, got {actual_sha256}"
            ));
        }
    }

    if let Err(err) = replace_file_atomic(&temp_dest, dest) {
        let _ = std::fs::remove_file(&temp_dest);
        return Err(err);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn closing_blocks_model_setup_even_after_cancel_was_sent() {
        let dir = tempfile::tempdir().unwrap();
        let service = TaggerService::new(dir.path());
        service.set_closing(true);
        service.cancel_model_download();
        assert_eq!(service.ensure_model(None).await.unwrap_err(), "Download canceled");
        assert!(service.inner.ensure_lock.lock().await.is_none());
    }
    use image::{ImageBuffer, Rgb};
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use tempfile::tempdir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const SAMPLE_CSV: &str = "row_id,name,category,count,aliases\n\
0,rating_safe,9,1000000,\"[]\"\n\
1,1girl,0,4000000,\"[]\"\n\
2,solo,0,2000000,\"[]\"\n\
3,aqua_(konosuba),4,50000,\"[]\"\n\
4,blonde_hair,0,1000000,\"[]\"";

    #[test]
    fn parse_tags_csv_matches_all_electron_cases() {
        let res = parse_tags_csv(SAMPLE_CSV);
        assert_eq!(res.len(), 5);
        assert!(res.iter().all(|e| e.name != "row_id"));
        assert!(res.contains(&TagEntry { name: "1girl".into(), category: 0 }));
        assert!(res.contains(&TagEntry { name: "aqua_(konosuba)".into(), category: 4 }));
        assert!(res.contains(&TagEntry { name: "rating_safe".into(), category: 9 }));

        // Skips empty lines, < 3 columns, empty names, header-only, empty CSV
        assert_eq!(parse_tags_csv("header,name,category\n\n0,1girl,0\n\n1,solo,0").len(), 2);
        assert_eq!(parse_tags_csv("header,name,category\n0,1girl").len(), 0);
        let empty_name = parse_tags_csv("header,name,category\n0,,0\n1,solo,0");
        assert_eq!(empty_name.len(), 1);
        assert_eq!(empty_name[0].name, "solo");
        assert_eq!(parse_tags_csv("row_id,name,category").len(), 0);
        assert_eq!(parse_tags_csv("").len(), 0);
        assert_eq!(parse_tags_csv("h,name,cat\r\n0,my_tag,0\r\n")[0].name, "my_tag");
    }

    #[test]
    fn filter_tag_scores_respects_rating_and_category_thresholds() {
        let tags = parse_tags_csv(SAMPLE_CSV);
        // rating_safe=0.99 (cat 9 skipped), 1girl=0.80, solo=0.34 (<0.35),
        // aqua=0.84 (<0.85 char), blonde_hair=0.90
        let out = filter_tag_scores(&tags, &[0.99, 0.80, 0.34, 0.84, 0.90]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].name, "blonde_hair");
        assert_eq!(out[1].name, "1girl");

        // Character at exact threshold 0.85 passes
        let out2 = filter_tag_scores(&tags, &[0.99, 0.35, 0.10, 0.85, 0.0]);
        assert_eq!(out2.len(), 2);
        assert_eq!(out2[0].name, "aqua_(konosuba)");
        assert_eq!(out2[1].name, "1girl");
    }

    #[test]
    fn preprocess_preserves_aspect_and_pads_white() {
        // 200x100 wide red image -> resized to 448x224, off_x=0, off_y=112
        let img = DynamicImage::ImageRgb8(ImageBuffer::from_pixel(200, 100, Rgb([200, 10, 20])));
        let tensor = preprocess_image_to_nhwc_f32(&img).unwrap();
        assert_eq!(tensor.len(), 448 * 448 * 3);

        // Top-left padding pixel (y=0, x=0) must be white (255, 255, 255)
        assert_eq!(&tensor[0..3], &[255.0, 255.0, 255.0]);
        // Bottom padding pixel (y=447, x=0) must be white
        let bot = (447 * 448) * 3;
        assert_eq!(&tensor[bot..bot + 3], &[255.0, 255.0, 255.0]);
        // Center pixel (y=224, x=224) must be near (200, 10, 20)
        let mid = (224 * 448 + 224) * 3;
        assert!((tensor[mid] - 200.0).abs() <= 2.0);
        assert!((tensor[mid + 1] - 10.0).abs() <= 2.0);
        assert!((tensor[mid + 2] - 20.0).abs() <= 2.0);
    }

    struct FakeBackend {
        scores: Vec<f32>,
        events: Arc<StdMutex<Vec<&'static str>>>,
        gate: Option<Arc<StdMutex<Option<std::sync::mpsc::Receiver<()>>>>>,
        started: Option<Arc<AtomicBool>>,
    }

    impl InferenceSessionBackend for FakeBackend {
        fn run(&mut self, _nhwc_f32: Vec<f32>) -> Result<Vec<f32>, String> {
            self.events.lock().unwrap().push("run:start");
            if let Some(ref s) = self.started {
                s.store(true, Ordering::SeqCst);
            }
            if let Some(ref g) = self.gate {
                if let Some(rx) = g.lock().unwrap().take() {
                    let _ = rx.recv();
                }
            }
            self.events.lock().unwrap().push("run:done");
            Ok(self.scores.clone())
        }
    }

    impl Drop for FakeBackend {
        fn drop(&mut self) {
            self.events.lock().unwrap().push("release");
        }
    }

    struct FakeFactory {
        creates: Arc<AtomicUsize>,
        scores: Vec<f32>,
        events: Arc<StdMutex<Vec<&'static str>>>,
        gate: Option<Arc<StdMutex<Option<std::sync::mpsc::Receiver<()>>>>>,
        started: Option<Arc<AtomicBool>>,
    }

    impl SessionFactory for FakeFactory {
        fn create(&self, _model_path: &Path) -> Result<Box<dyn InferenceSessionBackend>, String> {
            self.creates.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeBackend {
                scores: self.scores.clone(),
                events: self.events.clone(),
                gate: self.gate.clone(),
                started: self.started.clone(),
            }))
        }
    }

    fn write_sample_png(path: &Path) {
        let img = ImageBuffer::from_pixel(32, 32, Rgb([100u8, 150, 200]));
        img.save(path).unwrap();
    }

    #[tokio::test]
    async fn run_tagger_self_heals_after_idle_unload_using_verified_cache() {
        let tmp = tempdir().unwrap();
        let model_dir = tmp.path().join(MODEL_SUBDIR);
        std::fs::create_dir_all(&model_dir).unwrap();
        let mp = model_dir.join(MODEL_FILENAME);
        let tp = model_dir.join(TAGS_FILENAME);
        std::fs::write(&mp, b"fake-onnx").unwrap();
        std::fs::write(&tp, "row_id,name,category\n0,rating_safe,9\n1,test_tag,0\n").unwrap();
        let img_path = tmp.path().join("thumb.png");
        write_sample_png(&img_path);

        let creates = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(StdMutex::new(Vec::new()));
        let svc = TaggerService::with_factory(
            model_dir,
            Arc::new(FakeFactory {
                creates: creates.clone(),
                scores: vec![0.9, 0.5],
                events: events.clone(),
                gate: None,
                started: None,
            }),
            Duration::from_millis(80),
        );
        // Mark paths as already verified (simulating prior load before idle unload; S3-2)
        {
            let mut v = svc.inner.verified_paths.lock().unwrap();
            v.insert(mp.clone());
            v.insert(tp.clone());
        }

        // First call with session=None self-heals via verified cache without network/re-hash
        let res = svc.run_tagger(&img_path).await.unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].name, "test_tag");
        assert!(svc.is_model_loaded().await);
        assert_eq!(creates.load(Ordering::SeqCst), 1);

        // Wait for idle unload (80ms)
        tokio::time::sleep(Duration::from_millis(160)).await;
        assert!(!svc.is_model_loaded().await);

        // Next call reloads seamlessly
        let res2 = svc.run_tagger(&img_path).await.unwrap();
        assert_eq!(res2[0].name, "test_tag");
        assert_eq!(creates.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn delete_model_waits_for_in_flight_inference_before_releasing() {
        let tmp = tempdir().unwrap();
        let model_dir = tmp.path().join(MODEL_SUBDIR);
        std::fs::create_dir_all(&model_dir).unwrap();
        let mp = model_dir.join(MODEL_FILENAME);
        let tp = model_dir.join(TAGS_FILENAME);
        std::fs::write(&mp, b"fake-onnx").unwrap();
        std::fs::write(&tp, "row_id,name,category\n0,test_tag,0\n").unwrap();
        let img_path = tmp.path().join("thumb.png");
        write_sample_png(&img_path);

        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let events = Arc::new(StdMutex::new(Vec::new()));
        let started = Arc::new(AtomicBool::new(false));
        let svc = TaggerService::with_factory(
            model_dir,
            Arc::new(FakeFactory {
                creates: Arc::new(AtomicUsize::new(0)),
                scores: vec![0.7],
                events: events.clone(),
                gate: Some(Arc::new(StdMutex::new(Some(rx)))),
                started: Some(started.clone()),
            }),
            Duration::from_secs(60),
        );
        {
            let mut v = svc.inner.verified_paths.lock().unwrap();
            v.insert(mp.clone());
            v.insert(tp.clone());
        }

        let svc_run = svc.clone();
        let img_run = img_path.clone();
        let run_handle = tokio::spawn(async move { svc_run.run_tagger(&img_run).await });

        while !started.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let svc_del = svc.clone();
        let del_handle = tokio::spawn(async move { svc_del.delete_model().await });
        tokio::time::sleep(Duration::from_millis(40)).await;
        // Must NOT release while inference is still running (S3-9)
        assert!(!events.lock().unwrap().contains(&"release"));

        let _ = tx.send(());
        let tags = run_handle.await.unwrap().unwrap();
        assert_eq!(tags[0].name, "test_tag");
        del_handle.await.unwrap();

        let log = events.lock().unwrap().clone();
        let done_pos = log.iter().position(|&e| e == "run:done").unwrap();
        let rel_pos = log.iter().position(|&e| e == "release").unwrap();
        assert!(done_pos < rel_pos);
        assert!(!svc.is_model_loaded().await);
        assert!(!mp.exists());
        assert!(!tp.exists());
    }

    async fn spawn_test_http_server(body: Vec<u8>, content_length_override: Option<usize>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let cl = content_length_override.unwrap_or(body.len());
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {cl}\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.shutdown().await;
            }
        });
        format!("http://{addr}/file")
    }

    #[tokio::test]
    async fn download_verifies_sha256_max_bytes_incomplete_and_cleans_tmp() {
        let tmp = tempdir().unwrap();
        let payload = b"hello wd-tagger payload".to_vec();
        let expected_sha = format_hex_lower(&Sha256::digest(&payload));

        // 1. Happy path + progress reaches 1.0
        let url_ok = spawn_test_http_server(payload.clone(), None).await;
        let dest_ok = tmp.path().join("ok.bin");
        let (_tx, mut cancel_rx) = watch::channel(false);
        let mut last_p = 0.0;
        download_file_verified(
            &url_ok,
            &dest_ok,
            1024,
            Some(&expected_sha),
            Duration::from_secs(5),
            &mut cancel_rx,
            |p| last_p = p,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&dest_ok).unwrap(), payload);
        assert!((last_p - 1.0).abs() < 1e-6);
        assert!(!tmp_path_for(&dest_ok).exists());

        // 2. SHA-256 mismatch cleans .tmp and leaves no dest
        let url_bad = spawn_test_http_server(payload.clone(), None).await;
        let dest_bad = tmp.path().join("bad.bin");
        let err = download_file_verified(
            &url_bad,
            &dest_bad,
            1024,
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            Duration::from_secs(5),
            &mut cancel_rx,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(err.contains("SHA-256 mismatch"));
        assert!(!dest_bad.exists());
        assert!(!tmp_path_for(&dest_bad).exists());

        // 3. Max bytes exceeded rejects and cleans .tmp
        let url_big = spawn_test_http_server(payload.clone(), None).await;
        let dest_big = tmp.path().join("big.bin");
        let err_big = download_file_verified(
            &url_big,
            &dest_big,
            4,
            None,
            Duration::from_secs(5),
            &mut cancel_rx,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(err_big.contains("too large"));
        assert!(!dest_big.exists());
        assert!(!tmp_path_for(&dest_big).exists());

        // 4. Pre-canceled returns "Download canceled" (suppressed by useTagger.ts toast filter)
        let (_tx_yes, mut cancel_yes) = watch::channel(true);
        let err_cancel = download_file_verified(
            "http://127.0.0.1:1/never",
            &tmp.path().join("c.bin"),
            1024,
            None,
            Duration::from_secs(5),
            &mut cancel_yes,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(err_cancel.to_lowercase().contains("cancel"));
    }

    #[test]
    fn ort_runtime_initializes_cleanly() {
        let factory = OrtSessionFactory::new();
        let env = factory.environment().expect("ONNX Runtime environment must initialize");
        let _ = env.execution_providers();
    }
}
