#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Tauri 2 shell of 碧蓝航线立绘导出器; the heavy lifting lives in `alpe-core`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

use alpe_core::export::{export_painting, ExportOptions};
use alpe_core::faces::{clear_face_slot_cache, face_bundle_exists, face_names_in_bundle};
use alpe_core::preview::{build_preview, PreviewOptions};
use alpe_core::source::{cached_source, clear_source_cache, list_paintings_static, safe_name};

fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

#[derive(Default)]
struct AppState {
    count_stop: Mutex<Arc<AtomicBool>>,
    export_stop: Mutex<Arc<AtomicBool>>,
}

impl AppState {
    fn new_count_token(&self) -> Arc<AtomicBool> {
        let token = Arc::new(AtomicBool::new(false));
        *self.count_stop.lock().unwrap() = token.clone();
        token
    }

    fn stop_counting(&self) {
        let token = self.count_stop.lock().unwrap().clone();
        token.store(true, Ordering::SeqCst);
    }

    fn new_export_token(&self) -> Arc<AtomicBool> {
        let token = Arc::new(AtomicBool::new(false));
        *self.export_stop.lock().unwrap() = token.clone();
        token
    }

    fn stop_export(&self) {
        let token = self.export_stop.lock().unwrap().clone();
        token.store(true, Ordering::SeqCst);
    }
}

// ------------------------------------------------------------------ paths

fn config_dir(app: &AppHandle) -> PathBuf {
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("AzurLanePaintingExport"))
}

/// `%LOCALAPPDATA%/AzurLanePaintingExport/face_counts.json` (or `~` on other platforms).
fn face_cache_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    base.join("AzurLanePaintingExport").join("face_counts.json")
}

/// `FACE_RULE_VERSION:paintingface file count:mtime`
fn face_signature(root: &Path) -> String {
    let folder = root.join("paintingface");
    match (fs::metadata(&folder), fs::read_dir(&folder)) {
        (Ok(md), Ok(rd)) => {
            let count = rd.count();
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("{}:{}:{}", alpe_core::FACE_RULE_VERSION, count, mtime)
        }
        _ => String::new(),
    }
}

// ------------------------------------------------------------------ settings

#[tauri::command]
fn load_settings(app: AppHandle) -> Value {
    let p = config_dir(&app).join("settings.json");
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}))
}

#[tauri::command]
fn save_settings(app: AppHandle, data: Value) -> Result<(), String> {
    let dir = config_dir(&app);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?;
    fs::write(dir.join("settings.json"), text).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ listing

#[tauri::command]
async fn load_paintings(root: String) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root_path = PathBuf::from(&root);
        let names = list_paintings_static(&root_path);
        let has_bundle: Vec<bool> = names
            .iter()
            .map(|n| face_bundle_exists(&root_path, n))
            .collect();
        json!({ "names": names, "hasBundle": has_bundle })
    })
    .await
    .map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ face counting

#[tauri::command]
fn start_face_counting(
    app: AppHandle,
    state: State<'_, AppState>,
    gen: u64,
    root: String,
    names: Vec<String>,
) {
    // Frontend-provided generation id: events can never outrun the command return.
    let token = state.new_count_token();
    std::thread::spawn(move || {
        let source = cached_source(Path::new(&root));
        let total = names.len();
        let mut done = 0usize;
        let mut batch: Vec<(String, Vec<String>)> = Vec::new();
        for name in names {
            if token.load(Ordering::SeqCst) {
                return;
            }
            let faces: Vec<String> = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                face_names_in_bundle(&source, &name)
            }))
            .unwrap_or_default();
            done += 1;
            batch.push((name, faces));
            if batch.len() >= 80 {
                let _ = app.emit(
                    "face-counts",
                    json!({ "gen": gen, "batch": batch, "done": done, "total": total }),
                );
                batch = Vec::new();
            }
        }
        if !batch.is_empty() {
            let _ = app.emit(
                "face-counts",
                json!({ "gen": gen, "batch": batch, "done": done, "total": total }),
            );
        }
        let _ = app.emit("face-counts-done", json!({ "gen": gen }));
    });
}

#[tauri::command]
fn stop_face_counting(state: State<'_, AppState>) {
    state.stop_counting();
}

#[tauri::command]
fn load_face_cache(root: String) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let Ok(text) = fs::read_to_string(face_cache_path()) else {
        return out;
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return out;
    };
    let Some(entry) = data.get(&root) else {
        return out;
    };
    let sig_ok = entry.get("sig").and_then(|v| v.as_str()) == Some(face_signature(Path::new(&root)).as_str());
    if !sig_ok {
        return out;
    }
    if let Some(faces) = entry.get("faces").and_then(|v| v.as_object()) {
        for (name, list) in faces {
            if let Some(arr) = list.as_array() {
                let names: Vec<String> = arr
                    .iter()
                    .map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_default())
                    .collect();
                out.insert(name.clone(), names);
            }
        }
    }
    out
}

#[tauri::command]
fn save_face_cache(root: String, faces: HashMap<String, Vec<String>>) {
    if root.is_empty() || faces.is_empty() {
        return;
    }
    let path = face_cache_path();
    let mut data: Value = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}));
    let faces_val = serde_json::to_value(&faces).unwrap_or_else(|_| json!({}));
    if let Some(obj) = data.as_object_mut() {
        obj.insert(
            root.clone(),
            json!({ "sig": face_signature(Path::new(&root)), "faces": faces_val }),
        );
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string(&data) {
        let _ = fs::write(&path, text);
    }
}

// ------------------------------------------------------------------ preview

#[derive(Deserialize)]
struct PreviewReq {
    root: String,
    name: String,
    native: bool,
    overlay: bool,
}

#[tauri::command]
async fn preview(req: PreviewReq) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let source = cached_source(Path::new(&req.root));
        let opts = PreviewOptions {
            overlay: req.overlay,
            native: req.native,
        };
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            build_preview(&source, &req.name, &opts)
        }));
        match res {
            Ok(Ok(p)) => Ok(json!({
                "name": p.name,
                "width": p.width,
                "height": p.height,
                "png": b64(&p.png),
                "parts": p.parts,
                "faces": p.faces.iter().map(|f| json!({
                    "name": f.name,
                    "png": b64(&f.png),
                    "thumb": b64(&f.thumb),
                    "rect": f.rect,
                })).collect::<Vec<_>>(),
                "face_rect": p.face_rect,
                "base_thumb": b64(&p.base_thumb),
            })),
            Ok(Err(e)) => Err(format!("RuntimeError: {e}")),
            Err(_) => Err("RuntimeError: preview worker panicked".to_string()),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

// ------------------------------------------------------------------ export

#[derive(Deserialize)]
struct SkipReq {
    out_dir: String,
    name: String,
    requested: Vec<String>,
    available: Option<Vec<String>>,
    parts: bool,
}

#[derive(Serialize)]
struct SkipResp {
    expected: Vec<String>,
    done: bool,
}

/// Expected output files for a job.
#[tauri::command]
fn check_skip(req: SkipReq) -> SkipResp {
    let mut expected: Vec<String> = Vec::new();
    for item in &req.requested {
        if item == "0" {
            expected.push(format!("{}.png", req.name));
        } else {
            let known = match &req.available {
                None => true,
                Some(av) => av.iter().any(|s| s == item),
            };
            if known {
                expected.push(format!("{}_{}.png", req.name, safe_name(item)));
            }
        }
    }
    let folder = Path::new(&req.out_dir).join(&req.name);
    let mut done = false;
    if folder.is_dir() {
        if expected.is_empty() {
            done = req.available.is_some();
        } else {
            done = expected.iter().all(|f| folder.join(f).is_file());
            if done && req.parts {
                let parts = folder.join("parts");
                done = parts.is_dir()
                    && fs::read_dir(&parts)
                        .map(|rd| {
                            rd.flatten().any(|e| {
                                e.file_name()
                                    .to_string_lossy()
                                    .to_lowercase()
                                    .ends_with(".png")
                            })
                        })
                        .unwrap_or(false);
            }
        }
    }
    SkipResp { expected, done }
}

#[derive(Deserialize)]
struct ExportJobDto {
    name: String,
    face_names: Vec<String>,
    #[serde(default)]
    face_offset: [i32; 2],
    overwrite: bool,
}

#[derive(Deserialize)]
struct ExportRunDto {
    root: String,
    out_dir: String,
    parts: bool,
    crop: bool,
    level: i32,
    native: bool,
    overlay: bool,
    workers: usize,
    jobs: Vec<ExportJobDto>,
}

#[tauri::command]
fn start_export(
    app: AppHandle,
    state: State<'_, AppState>,
    gen: u64,
    run: ExportRunDto,
) {
    let token = state.new_export_token();
    let _ = fs::create_dir_all(&run.out_dir);
    std::thread::spawn(move || {
        let source = cached_source(Path::new(&run.root));
        let out_dir = PathBuf::from(&run.out_dir);
        let workers = run.workers.clamp(1, 32);
        let total = run.jobs.len();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap_or_else(|_| rayon::ThreadPoolBuilder::new().build().unwrap());
        let level = run.level.clamp(0, 9) as u8;
        pool.install(|| {
            use rayon::prelude::*;
            run.jobs.par_iter().for_each(|job| {
                if token.load(Ordering::SeqCst) {
                    return;
                }
                let started = Instant::now();
                let opts = ExportOptions {
                    export_faces: true,
                    export_parts: run.parts,
                    crop: run.crop,
                    png_level: level,
                    native: run.native,
                    face_names: Some(job.face_names.clone()),
                    face_offset: (job.face_offset[0], job.face_offset[1]),
                    export_base: false,
                    overwrite: job.overwrite,
                    keep_overlay: run.overlay,
                };
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    export_painting(&source, &job.name, &out_dir, &opts)
                }));
                if token.load(Ordering::SeqCst) {
                    return;
                }
                let seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
                let payload = match res {
                    Ok(Ok(r)) => json!({
                        "gen": gen, "name": job.name, "ok": true,
                        "count": r.saved.len(), "skipped": r.skipped,
                        "seconds": seconds, "error": "",
                    }),
                    Ok(Err(e)) => json!({
                        "gen": gen, "name": job.name, "ok": false,
                        "count": 0, "skipped": 0, "seconds": seconds,
                        "error": format!("RuntimeError: {e}"),
                    }),
                    Err(_) => json!({
                        "gen": gen, "name": job.name, "ok": false,
                        "count": 0, "skipped": 0, "seconds": seconds,
                        "error": "RuntimeError: export worker panicked",
                    }),
                };
                let _ = app.emit("export-progress", payload);
            });
        });
        if !token.load(Ordering::SeqCst) {
            let _ = app.emit("export-finished", json!({ "gen": gen, "total": total }));
        }
    });
}

#[tauri::command]
fn stop_export(state: State<'_, AppState>) {
    state.stop_export();
}

// ------------------------------------------------------------------ misc

#[tauri::command]
fn open_path(path: String) -> Result<(), String> {
    tauri_plugin_opener::open_path(&path, None::<&str>).map_err(|e| e.to_string())
}

/// Drop cached bundle / face-slot state after the source root changes.
#[tauri::command]
fn reset_caches() {
    clear_source_cache();
    clear_face_slot_cache();
}

#[tauri::command]
fn path_is_dir(path: String) -> bool {
    Path::new(&path).is_dir()
}

#[tauri::command]
async fn choose_folder(
    app: AppHandle,
    title: String,
    default_path: Option<String>,
) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let mut builder = app.dialog().file().set_title(&title);
    if let Some(p) = default_path {
        if !p.is_empty() {
            builder = builder.set_directory(p);
        }
    }
    tauri::async_runtime::spawn_blocking(move || {
        builder
            .blocking_pick_folder()
            .and_then(|fp| fp.into_path().ok())
            .map(|p| p.to_string_lossy().to_string())
    })
    .await
    .ok()
    .flatten()
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    app.exit(0);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = alpe_core::cli::maybe_run(&args) {
        std::process::exit(code);
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            load_settings,
            save_settings,
            load_paintings,
            start_face_counting,
            stop_face_counting,
            load_face_cache,
            save_face_cache,
            preview,
            check_skip,
            start_export,
            stop_export,
            open_path,
            reset_caches,
            path_is_dir,
            choose_folder,
            quit_app,
        ])
        .run(tauri::generate_context!())
        .expect("error while running AzurLanePaintingExport");
}
