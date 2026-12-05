//! 可复现的微基准：把 Rust 编解码与博文引用的 Node.js 基线放在同一张表上。
//!
//! 运行：`cargo run --release -p rhine-bench -- <geometry 根目录> [--json]`
//! 默认根目录 `public/assets/geometry`，相对仓库根（本程序会把 cwd 向上找）。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use sha2::{Digest, Sha256};

use rhine_geom::{decode_view, encode_json, precompress};

/// Node.js 24 在同类 aarch64 手机上的 `JSON.parse` 参考耗时（毫秒）。
///
/// 这是一次手测留下的量级参照，**没有生成脚本，也不参与断言**：同一台机器
/// 连跑多次的波动可达 3 倍（见 `rust/README.md` 的说明），把它当成精确基线
/// 会误导。要重新测量请就地改这里的数值，或直接用 Node 跑 `JSON.parse` 对比。
///
/// 第三个字段（字节数）当前无人读取，保留是因为未来若要按体积换算吞吐会用上。
const NODE_BASELINES_MS: &[(&str, f64, u64)] = &[
    ("tree_room/tree.json", 92.5, 31_790_000),
    ("tree_room/tree_trunk.json", 59.2, 19_700_000),
    ("tree_room/structure.json", 63.8, 12_500_000),
    ("daily/monogram-home.json", 25.0, 10_300_000),
    ("home/jellyfish.json", 5.4, 1_700_000),
];

#[derive(serde::Serialize)]
struct Row {
    file: String,
    json_bytes: u64,
    rgeom_bytes: u64,
    gzip_bytes: u64,
    brotli_bytes: u64,
    attributes: usize,
    elements: u64,
    encode_ms: f64,
    decode_ms: f64,
    node_parse_ms: Option<f64>,
    /// RGEOM 体积 / JSON 体积
    binary_ratio: f64,
    /// brotli 体积 / JSON 体积
    wire_ratio: f64,
    /// 相对 Node `JSON.parse` 的解码加速比
    decode_speedup: Option<f64>,
    sha256: String,
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let as_json = args.iter().any(|arg| arg == "--json");
    let root_arg = args
        .iter()
        .find(|arg| !arg.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| "public/assets/geometry".to_string());
    let root = resolve_root(&root_arg);
    if !root.exists() {
        eprintln!("找不到几何目录：{}", root.display());
        std::process::exit(2);
    }

    let mut files = Vec::new();
    collect_json(&root, &mut files);
    files.sort();
    if files.is_empty() {
        eprintln!("{} 下没有 .json", root.display());
        std::process::exit(2);
    }

    let mut rows: Vec<Row> = Vec::with_capacity(files.len());
    for path in &files {
        let relative = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned();
        let source = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) => {
                eprintln!("跳过 {}: {err}", path.display());
                continue;
            }
        };

        let started = Instant::now();
        let encoded = match encode_json(&source) {
            Ok(encoded) => encoded,
            Err(err) => {
                eprintln!("编码失败 {}: {err:?}", path.display());
                continue;
            }
        };
        let encode_ms = started.elapsed().as_secs_f64() * 1e3;

        // 解码做 200 次取均值；RGEOM 是零拷贝解析，时间应该远小于编码。
        let rounds = 200u32;
        let started = Instant::now();
        let mut sink = 0usize;
        for _ in 0..rounds {
            match decode_view(&encoded.bytes) {
                Ok(view) => {
                    for attr in view.attrs() {
                        sink += attr.count as usize;
                    }
                    if let Some(position) = view.as_f32("position") {
                        sink = sink.wrapping_add(position.len());
                    }
                }
                Err(err) => {
                    eprintln!("解码失败 {}: {err:?}", path.display());
                    break;
                }
            }
        }
        let decode_ms = started.elapsed().as_secs_f64() * 1e3 / rounds as f64;
        if sink == 0 {
            eprintln!("警告：{} 解码后没有属性", path.display());
        }

        let compressed = match precompress(&encoded.bytes) {
            Ok(compressed) => compressed,
            Err(err) => {
                eprintln!("压缩失败 {}: {err:?}", path.display());
                continue;
            }
        };

        let node_parse_ms = NODE_BASELINES_MS
            .iter()
            .find(|(name, _, _)| *name == relative)
            .map(|(_, ms, _)| *ms);

        let mut hasher = Sha256::new();
        hasher.update(&encoded.bytes);

        rows.push(Row {
            file: relative,
            json_bytes: source.len() as u64,
            rgeom_bytes: encoded.bytes.len() as u64,
            gzip_bytes: compressed.gzip_len as u64,
            brotli_bytes: compressed.brotli_len as u64,
            attributes: encoded.stats.attr_count,
            elements: encoded.stats.total_elements,
            encode_ms,
            decode_ms,
            node_parse_ms,
            binary_ratio: encoded.bytes.len() as f64 / source.len() as f64,
            wire_ratio: compressed.brotli_len as f64 / source.len() as f64,
            decode_speedup: if decode_ms > 0.0 {
                node_parse_ms.map(|baseline| baseline / decode_ms)
            } else {
                None
            },
            sha256: format!("{:x}", hasher.finalize()),
        });
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&rows).unwrap());
        return;
    }

    print_table(&rows);
}

fn print_table(rows: &[Row]) {
    println!(
        "{:<38} {:>10} {:>10} {:>9} {:>9} {:>8} {:>8} {:>10}",
        "文件", "JSON", "RGEOM", "gzip", "brotli", "编码ms", "解码ms", "加速比"
    );
    println!("{}", "-".repeat(112));
    let mut totals = [0u64; 4];
    let mut encode_total = 0.0;
    for row in rows {
        totals[0] += row.json_bytes;
        totals[1] += row.rgeom_bytes;
        totals[2] += row.gzip_bytes;
        totals[3] += row.brotli_bytes;
        encode_total += row.encode_ms;
        println!(
            "{:<38} {:>9.2}M {:>9.2}M {:>8.2}M {:>8.2}M {:>8.2} {:>8.4} {:>9}",
            row.file,
            row.json_bytes as f64 / 1_048_576.0,
            row.rgeom_bytes as f64 / 1_048_576.0,
            row.gzip_bytes as f64 / 1_048_576.0,
            row.brotli_bytes as f64 / 1_048_576.0,
            row.encode_ms,
            row.decode_ms,
            row.decode_speedup
                .map(|value| format!("{value:.0}x"))
                .unwrap_or_else(|| "-".to_string())
        );
    }
    println!("{}", "-".repeat(112));
    println!(
        "合计 {} 个文件：JSON {:.1} MB → RGEOM {:.1} MB ({:.1}%) → gzip {:.1} MB / brotli {:.1} MB ({:.1}%)，编码总耗时 {:.2} s",
        rows.len(),
        totals[0] as f64 / 1_048_576.0,
        totals[1] as f64 / 1_048_576.0,
        totals[1] as f64 / totals[0] as f64 * 100.0,
        totals[2] as f64 / 1_048_576.0,
        totals[3] as f64 / 1_048_576.0,
        totals[3] as f64 / totals[0] as f64 * 100.0,
        encode_total / 1000.0
    );
}

fn resolve_root(argument: &str) -> PathBuf {
    let direct = PathBuf::from(argument);
    if direct.exists() {
        return direct;
    }
    // 从当前目录向上找，便于在 rust/ 子目录里直接运行。
    let mut current = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    loop {
        let candidate = current.join(argument);
        if candidate.exists() {
            return candidate;
        }
        if !current.pop() {
            return direct;
        }
    }
}

fn collect_json(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => collect_json(&path, out),
            Ok(kind)
                if kind.is_file()
                    && path.extension().and_then(|ext| ext.to_str()) == Some("json") =>
            {
                out.push(path)
            }
            _ => {}
        }
    }
}
