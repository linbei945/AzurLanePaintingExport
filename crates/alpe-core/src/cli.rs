//! Headless entry points (`--cli` batch export and `--diag` diagnostics).

use crate::export::{export_painting, ExportOptions};
use crate::geometry::V2;
use crate::image::RgbaImage;
use crate::preview::{build_preview, PreviewOptions};
use crate::source::{list_paintings_static, Source};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

pub fn format_duration(seconds: f64) -> String {
    let s = if seconds <= 0.0 { 0i64 } else { seconds as i64 };
    if s < 60 {
        return format!("{s} 秒");
    }
    let (m, sec) = (s / 60, s % 60);
    if m < 60 {
        return format!("{m} 分 {sec} 秒");
    }
    let (h, m) = (m / 60, m % 60);
    format!("{h} 时 {m} 分")
}

pub fn default_workers() -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    (cpus / 2).clamp(1, 4)
}

fn take_value(argv: &[String], i: &mut usize, flag: &str, inline: Option<&str>) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    *i += 1;
    argv.get(*i)
        .cloned()
        .ok_or_else(|| format!("argument {flag}: expected one argument"))
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (arg, None),
    }
}

#[derive(Debug, Default)]
struct CliArgs {
    root: String,
    out: String,
    names: Vec<String>,
    limit: usize,
    workers: usize,
    no_faces: bool,
    face_names: String,
    parts: bool,
    base: bool,
    ui_scale: bool,
    overlay: bool,
    crop: bool,
    level: i64,
}

const CLI_USAGE: &str = "usage: AzurLanePaintingExport --cli --root ROOT --out OUT [--name NAME]... [--limit N] [--workers N] [--no-faces] [--face-names LIST] [--parts] [--base] [--ui-scale] [--overlay] [--crop] [--level N]";

fn parse_cli(argv: &[String]) -> Result<CliArgs, String> {
    let mut a = CliArgs {
        workers: default_workers(),
        ..Default::default()
    };
    let mut have_root = false;
    let mut have_out = false;
    let mut i = 0usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        let (flag, inline) = split_flag(arg);
        match flag {
            "--cli" | "-h" | "--help" => {}
            "--root" => {
                a.root = take_value(argv, &mut i, "--root", inline)?;
                have_root = true;
            }
            "--out" => {
                a.out = take_value(argv, &mut i, "--out", inline)?;
                have_out = true;
            }
            "--name" => a.names.push(take_value(argv, &mut i, "--name", inline)?),
            "--limit" => {
                a.limit = take_value(argv, &mut i, "--limit", inline)?
                    .parse()
                    .map_err(|_| "argument --limit: invalid int value".to_string())?;
            }
            "--workers" => {
                a.workers = take_value(argv, &mut i, "--workers", inline)?
                    .parse()
                    .map_err(|_| "argument --workers: invalid int value".to_string())?;
            }
            "--face-names" => a.face_names = take_value(argv, &mut i, "--face-names", inline)?,
            "--level" => {
                a.level = take_value(argv, &mut i, "--level", inline)?
                    .parse()
                    .map_err(|_| "argument --level: invalid int value".to_string())?;
            }
            "--no-faces" => a.no_faces = true,
            "--parts" => a.parts = true,
            "--base" => a.base = true,
            "--ui-scale" => a.ui_scale = true,
            "--overlay" => a.overlay = true,
            "--crop" => a.crop = true,
            _ => return Err(format!("unrecognized arguments: {arg}")),
        }
        i += 1;
    }
    if !have_root {
        return Err("the following arguments are required: --root".into());
    }
    if !have_out {
        return Err("the following arguments are required: --out".into());
    }
    Ok(a)
}

/// Batch export without UI.
pub fn run_cli(argv: &[String]) -> i32 {
    let parsed = match parse_cli(argv) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            eprintln!("{CLI_USAGE}");
            return 2;
        }
    };
    let mut names = if !parsed.names.is_empty() {
        parsed.names.clone()
    } else {
        list_paintings_static(Path::new(&parsed.root))
    };
    if parsed.limit > 0 {
        names.truncate(parsed.limit);
    }
    let face_names: Vec<String> = parsed
        .face_names
        .replace('，', ",")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let opts = ExportOptions {
        export_faces: !parsed.no_faces,
        export_parts: parsed.parts,
        crop: parsed.crop,
        png_level: parsed.level.clamp(0, 9) as u8,
        native: !parsed.ui_scale,
        face_names: if face_names.is_empty() {
            None
        } else {
            Some(face_names)
        },
        face_offset: (0, 0),
        export_base: parsed.base,
        overwrite: true,
        keep_overlay: parsed.overlay,
    };

    let source = Source::new(&parsed.root);
    let out_dir = Path::new(&parsed.out).to_path_buf();
    let total = names.len();
    let ok = AtomicU32::new(0);
    let failed = AtomicU32::new(0);
    let done = AtomicUsize::new(0);
    let print_lock = Mutex::new(());
    let started = Instant::now();

    let run = || {
        use rayon::prelude::*;
        names.par_iter().for_each(|name| {
            let res = export_painting(&source, name, &out_dir, &opts);
            let i = done.fetch_add(1, Ordering::SeqCst) + 1;
            match res {
                Ok(_) => {
                    ok.fetch_add(1, Ordering::SeqCst);
                }
                Err(e) => {
                    failed.fetch_add(1, Ordering::SeqCst);
                    let _g = print_lock.lock();
                    println!("[失败] {name}: RuntimeError: {e}");
                }
            }
            if i % 20 == 0 || i == total {
                let okc = ok.load(Ordering::SeqCst);
                let failc = failed.load(Ordering::SeqCst);
                let speed = i as f64 / started.elapsed().as_secs_f64().max(1e-6);
                let _g = print_lock.lock();
                println!(
                    "{i}/{total} 成功 {okc} 失败 {failc} ({speed:.2} 项/秒)"
                );
            }
        });
    };
    let workers = parsed.workers.max(1);
    if let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
        pool.install(run);
    } else {
        run();
    }

    let okc = ok.load(Ordering::SeqCst);
    let failc = failed.load(Ordering::SeqCst);
    println!(
        "完成：成功 {okc}，失败 {failc}，用时 {}",
        format_duration(started.elapsed().as_secs_f64())
    );
    if failc == 0 { 0 } else { 1 }
}

fn fmt_v2(v: &V2) -> String {
    format!("({:.1},{:.1})", v.x, v.y)
}

/// Diagnostic dump (`--diag`).
pub fn run_diag(argv: &[String]) -> i32 {
    let mut root = String::new();
    let mut name = "2b".to_string();
    let mut i = 0usize;
    while i < argv.len() {
        let (flag, inline) = split_flag(argv[i].as_str());
        match flag {
            "--root" => match take_value(argv, &mut i, "--root", inline) {
                Ok(v) => root = v,
                Err(e) => {
                    eprintln!("error: {e}");
                    return 2;
                }
            },
            "--name" => match take_value(argv, &mut i, "--name", inline) {
                Ok(v) => name = v,
                Err(e) => {
                    eprintln!("error: {e}");
                    return 2;
                }
            },
            _ => {}
        }
        i += 1;
    }
    if root.is_empty() {
        eprintln!("error: the following arguments are required: --root");
        return 2;
    }
    match diag_impl(&root, &name) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Error: {e}");
            1
        }
    }
}

fn diag_impl(root: &str, name: &str) -> anyhow::Result<()> {
    println!("alpe-core {}", crate::APP_VERSION);
    let src = Source::new(root);
    println!("deps {}", src.table.len());
    let (env, analysis) = src.analyze(name)?;
    let parts: Vec<String> = analysis
        .parts
        .iter()
        .map(|p| format!("('{}', {})", p.name, fmt_v2(&p.size)))
        .collect();
    println!("parts [{}]", parts.join(", "));
    for (idx, p) in analysis.parts.iter().enumerate() {
        if let Some(tex) = p.texture {
            match env.texture_data(tex.0, tex.1) {
                Ok(obj) => {
                    println!("tex {} {} {} {}", obj.name, obj.width, obj.height, obj.format);
                    let lsf = &env.sfs[tex.0];
                    let ver = (lsf.unity_version.major, lsf.unity_version.minor);
                    match crate::texture::decode_texture(&obj.data, obj.width, obj.height, obj.format, ver) {
                        Ok(img) => println!("img {}x{}", img.width, img.height),
                        Err(e) => println!("img error: {e}"),
                    }
                }
                Err(e) => println!("tex error: {e}"),
            }
        }
        let mut store = crate::export::ImageStore::new();
        match crate::export::rebuild_part(&env, &analysis, idx, &mut store) {
            Some(img) => println!("part Some({})", fmt_v2(&V2::new(img.width as f64, img.height as f64))),
            None => println!("part None"),
        }
    }
    let _ = RgbaImage::new(0, 0);
    let opts = PreviewOptions {
        overlay: false,
        native: true,
    };
    let res = build_preview(&src, name, &opts);
    match res {
        Ok(p) => {
            println!(
                "preview true {} {} {} ",
                p.width,
                p.height,
                p.png.len()
            );
            for f in p.faces.iter().take(3) {
                println!("  face {} {} {:?}", f.name, f.png.len(), f.rect);
            }
        }
        Err(e) => println!("preview false None None None Some({e})"),
    }
    Ok(())
}

/// Dispatch `--diag` / `--cli` if present in `argv` (skipping `argv[0]`).
pub fn maybe_run(argv: &[String]) -> Option<i32> {
    let args = if argv.is_empty() { argv } else { &argv[1..] };
    if args.iter().any(|a| a == "--diag") {
        return Some(run_diag(args));
    }
    if args.iter().any(|a| a == "--cli") {
        if args.iter().any(|a| a == "-h" || a == "--help") {
            println!("{CLI_USAGE}");
            return Some(0);
        }
        return Some(run_cli(args));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(format_duration(0.0), "0 秒");
        assert_eq!(format_duration(59.9), "59 秒");
        assert_eq!(format_duration(60.0), "1 分 0 秒");
        assert_eq!(format_duration(3600.0), "1 时 0 分");
        assert_eq!(format_duration(3725.0), "1 时 2 分");
    }

    #[test]
    fn parse_flags() {
        let args: Vec<String> = [
            "--cli", "--root", "/a", "--out=/b", "--name", "x", "--name=y", "--limit", "3",
            "--no-faces", "--ui-scale", "--level=4",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let a = parse_cli(&args).unwrap();
        assert_eq!(a.root, "/a");
        assert_eq!(a.out, "/b");
        assert_eq!(a.names, vec!["x", "y"]);
        assert_eq!(a.limit, 3);
        assert_eq!(a.level, 4);
        assert!(a.no_faces && a.ui_scale && !a.parts);
    }
}
