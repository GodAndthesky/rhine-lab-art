//! `rhine-encode`：把站点的几何 JSON 转成 RGEOM v2 二进制，并给出体积账本。
//!
//! 两种用法：
//! - `rhine-encode <input.json> [--out <output.rgeom>]`：单文件，默认同名换扩展名。
//! - `rhine-encode --dir <geometry 根目录> [--manifest <path>]`：递归处理所有 `.json`，
//!   每个源文件的 mtime+size 未变则跳过（幂等），把账本写成 JSON。
//!
//! 退出码：0 成功；1 参数错误；2 至少一个文件转换失败（其余照常写出）。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use sha2::{Digest, Sha256};

use rhine_geom::{encode_json, precompress, GeomError};

/// 账本里单个文件的记录。
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
struct Entry {
    json: String,
    json_bytes: u64,
    rgeom_bytes: u64,
    gzip_bytes: u64,
    brotli_bytes: u64,
    attributes: usize,
    elements: u64,
    sha256: String,
    source_mtime_ms: u128,
    encode_ms: f64,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Default)]
struct Manifest {
    version: u32,
    files: Vec<Entry>,
}

impl Manifest {
    fn load(path: &Path) -> Self {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    fn get(&self, json: &str) -> Option<&Entry> {
        self.files.iter().find(|entry| entry.json == json)
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "用法:\n  rhine-encode <input.json> [--out <output.rgeom>]\n  rhine-encode --dir <geometry-dir> [--manifest <.artifacts/rgeom-manifest.json>] [--force]\n\n退出码: 0 成功, 1 参数错误, 2 有文件失败"
    );
    ExitCode::from(1)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return usage();
    }
    match args[0].as_str() {
        "-h" | "--help" => {
            let _ = usage();
            ExitCode::SUCCESS
        }
        "--dir" => {
            let Some(dir) = args.get(1) else {
                eprintln!("--dir 需要目录参数");
                return usage();
            };
            let manifest_path = flag_value(&args, "--manifest")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(".artifacts/rgeom-manifest.json"));
            let force = args.iter().any(|arg| arg == "--force");
            match encode_dir(Path::new(dir), &manifest_path, force) {
                Ok(failed) => {
                    if failed > 0 {
                        ExitCode::from(2)
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(err) => {
                    eprintln!("目录处理失败: {err}");
                    ExitCode::from(2)
                }
            }
        }
        input => {
            let input_path = PathBuf::from(input);
            let out_path = match flag_value(&args, "--out") {
                Some(value) => PathBuf::from(value),
                None => input_path.with_extension("rgeom"),
            };
            match encode_file(&input_path, &out_path) {
                Ok(Outcome::NotGeometry(reason)) => {
                    eprintln!("{} 不是几何数据，跳过：{reason}", input_path.display());
                    ExitCode::SUCCESS
                }
                Ok(Outcome::Encoded(entry)) => {
                    println!(
                        "{} -> {}  {} B -> {} B (gzip {} B, brotli {} B) {:.2} ms",
                        entry.json,
                        out_path.display(),
                        entry.json_bytes,
                        entry.rgeom_bytes,
                        entry.gzip_bytes,
                        entry.brotli_bytes,
                        entry.encode_ms
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("转换失败 {}: {err}", input_path.display());
                    ExitCode::from(2)
                }
            }
        }
    }
}

fn flag_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .map(String::as_str)
}

/// 单文件转换的三种结局。spline 曲线不是 BufferGeometry，属于正常跳过而不是失败。
enum Outcome {
    Encoded(Entry),
    NotGeometry(String),
}

/// 转换单个文件：读 JSON、编码、预压缩、写 `.rgeom`，返回账本条目。
fn encode_file(input: &Path, output: &Path) -> Result<Outcome, String> {
    let source = fs::read(input).map_err(|err| err.to_string())?;
    let mtime_ms = file_mtime_ms(input);
    let started = Instant::now();
    let encoded = match encode_json(&source) {
        Ok(encoded) => encoded,
        Err(GeomError::NotGeometry(reason)) => return Ok(Outcome::NotGeometry(reason.to_string())),
        Err(error) => return Err(describe(error)),
    };
    let compressed = precompress(&encoded.bytes).map_err(describe)?;
    let encode_ms = started.elapsed().as_secs_f64() * 1e3;

    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    write_if_changed(output, &encoded.bytes)?;
    // 预压缩兄弟文件：服务端只做静态分发（等价于 nginx 的 gzip_static），
    // 请求路径上不再有任何压缩 CPU 开销。
    write_if_changed(&with_suffix(output, ".gz"), &compressed.gzip)?;
    write_if_changed(&with_suffix(output, ".br"), &compressed.brotli)?;

    let mut hasher = Sha256::new();
    hasher.update(&encoded.bytes);
    Ok(Outcome::Encoded(Entry {
        json: input.to_string_lossy().into_owned(),
        json_bytes: source.len() as u64,
        rgeom_bytes: encoded.bytes.len() as u64,
        gzip_bytes: compressed.gzip_len as u64,
        brotli_bytes: compressed.brotli_len as u64,
        attributes: encoded.stats.attr_count,
        elements: encoded.stats.total_elements,
        sha256: format!("{:x}", hasher.finalize()),
        source_mtime_ms: mtime_ms,
        encode_ms,
    }))
}

/// 在文件名后追加后缀（不是替换扩展名）：`a.rgeom` → `a.rgeom.br`。
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// 先写临时文件再 rename，避免构建中途中断留下半个 `.rgeom`。
fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Ok(existing) = fs::metadata(path) {
        if existing.len() == bytes.len() as u64 {
            if let Ok(current) = fs::read(path) {
                if current == bytes {
                    return Ok(());
                }
            }
        }
    }
    let temporary = path.with_extension("rgeom.tmp");
    fs::write(&temporary, bytes).map_err(|err| err.to_string())?;
    fs::rename(&temporary, path).map_err(|err| err.to_string())
}

fn file_mtime_ms(path: &Path) -> u128 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

fn describe(err: GeomError) -> String {
    format!("{err:?}")
}

fn encode_dir(root: &Path, manifest_path: &Path, force: bool) -> Result<usize, String> {
    let mut sources = Vec::new();
    collect_json(root, &mut sources)?;
    sources.sort();
    if sources.is_empty() {
        return Err(format!("{} 下没有找到 .json", root.display()));
    }

    let previous = Manifest::load(manifest_path);
    let manifest_dir = manifest_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    fs::create_dir_all(&manifest_dir).map_err(|err| err.to_string())?;

    let started = Instant::now();
    let mut entries = Vec::with_capacity(sources.len());
    let mut failed = 0usize;
    let mut skipped = 0usize;
    let mut skipped_shapes = 0usize;

    for source in &sources {
        let key = source.to_string_lossy().into_owned();
        let mtime_ms = file_mtime_ms(source);
        let output = source.with_extension("rgeom");
        let reusable = !force
            && output.exists()
            && previous
                .get(&key)
                .is_some_and(|entry| entry.source_mtime_ms == mtime_ms)
            && previous.get(&key).is_some_and(|entry| {
                fs::metadata(&output)
                    .map(|meta| meta.len() == entry.rgeom_bytes)
                    .unwrap_or(false)
            });

        if reusable {
            let mut entry = previous.get(&key).cloned().expect("检查过存在");
            // 源文件未变，但账本里可能来自不同机器；以当前时间为准只更新路径。
            entry.json = key;
            entries.push(entry);
            skipped += 1;
            continue;
        }

        match encode_file(source, &output) {
            Ok(Outcome::Encoded(entry)) => entries.push(entry),
            Ok(Outcome::NotGeometry(reason)) => {
                skipped_shapes += 1;
                eprintln!("跳过 {}（非几何数据）：{reason}", source.display());
            }
            Err(err) => {
                eprintln!("失败 {}: {err}", source.display());
                failed += 1;
            }
        }
    }

    let manifest = Manifest {
        version: rhine_geom::VERSION,
        files: entries,
    };
    let serialized = serde_json::to_vec_pretty(&manifest).map_err(|err| err.to_string())?;
    fs::write(manifest_path, serialized).map_err(|err| err.to_string())?;

    let json_bytes: u64 = manifest.files.iter().map(|entry| entry.json_bytes).sum();
    let rgeom_bytes: u64 = manifest.files.iter().map(|entry| entry.rgeom_bytes).sum();
    let gzip_bytes: u64 = manifest.files.iter().map(|entry| entry.gzip_bytes).sum();
    let brotli_bytes: u64 = manifest.files.iter().map(|entry| entry.brotli_bytes).sum();
    println!(
        "RGEOM: {} 个文件（{skipped} 个未变跳过，{skipped_shapes} 个非几何跳过），JSON {:.1} MB -> RGEOM {:.1} MB -> gzip {:.1} MB / brotli {:.1} MB，耗时 {:.2} s",
        manifest.files.len(),
        json_bytes as f64 / 1_048_576.0,
        rgeom_bytes as f64 / 1_048_576.0,
        gzip_bytes as f64 / 1_048_576.0,
        brotli_bytes as f64 / 1_048_576.0,
        started.elapsed().as_secs_f64()
    );
    Ok(failed)
}

fn collect_json(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let read = fs::read_dir(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    for entry in read {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|err| err.to_string())?;
        if file_type.is_dir() {
            collect_json(&path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            out.push(path);
        }
    }
    Ok(())
}
