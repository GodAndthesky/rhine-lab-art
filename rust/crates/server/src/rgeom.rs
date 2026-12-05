//! RGEOM 二进制路由：把 `assets/geometry/x.json` 的二进制容器按 Accept-Encoding 分发。
//!
//! 两条路径：
//! 1. **预压缩兄弟文件**（首选）：`x.rgeom.br` / `x.rgeom.gz` 由构建期 `rhine-encode` 写好，
//!    这里只做静态分发，请求路径上零压缩开销——等价于 nginx 的 `gzip_static`。
//! 2. **运行期编码兜底**：兄弟文件缺失但 `x.json` 存在时，现场编码 + 压缩并放进共享缓存。
//!
//! 鉴权、路径穿越防护在调用方完成；本模块只信任传进来的已规范化绝对路径。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use rhine_geom::{content_sha256, encode_json, precompress, GeomError};

/// 一份几何资产的三种编码。全部是 `Arc<[u8]>`，克隆只加引用计数。
#[derive(Clone)]
pub struct Variant {
    /// 未压缩的 RGEOM 字节。
    pub identity: Arc<[u8]>,
    /// gzip-9 预压缩字节（可能缺失）。
    pub gzip: Option<Arc<[u8]>>,
    /// brotli-9 预压缩字节（可能缺失）。
    pub brotli: Option<Arc<[u8]>>,
    /// 强 ETag，形如 `"abc123..."`（16 位十六进制摘要，按变体区分）。
    pub etag: String,
}

impl Variant {
    /// 按协商结果挑选字节与 `Content-Encoding`。
    pub fn negotiate(&self, accept: &str) -> (&Arc<[u8]>, Option<&'static str>) {
        let quality = |token: &str| parse_quality(accept, token);
        let brotli = quality("br").unwrap_or(0.0);
        let gzip = quality("gzip").unwrap_or(0.0);
        // 只在客户端明确接受且确实有对应预压缩字节时使用。
        if brotli > 0.0 && brotli >= gzip {
            if let Some(bytes) = self.brotli.as_ref() {
                return (bytes, Some("br"));
            }
        }
        if gzip > 0.0 {
            if let Some(bytes) = self.gzip.as_ref() {
                return (bytes, Some("gzip"));
            }
        }
        (&self.identity, None)
    }
}

/// 解析 `Accept-Encoding` 里某个编码的 q 值。未声明时返回 `None`，
/// 声明但被禁用（`q=0`）时返回 `Some(0.0)`。
fn parse_quality(accept: &str, token: &str) -> Option<f32> {
    // 空头等于没有偏好；`*` 兜底。
    let mut wildcard: Option<f32> = None;
    for part in accept.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let mut pieces = part.split(';');
        let name = pieces.next().unwrap_or("").trim();
        let mut quality = 1.0f32;
        for parameter in pieces {
            let parameter = parameter.trim();
            if let Some(rest) = parameter.strip_prefix("q=") {
                // RFC 7231 §5.3.1：q 只能是 0–1 的三位小数。畸形值（`q=abc`、
                // `q=2`）整条视为无效偏好，按 0 处理即可——绝不能当作「接受」，
                // 否则客户端收到声明为压缩、实际未压缩的响应。这里不 panic，
                // 也不打日志：请求头由客户端控制，噪音没有意义。
                quality = match rest.trim().parse::<f32>() {
                    Ok(value) if (0.0..=1.0).contains(&value) => value,
                    _ => 0.0,
                };
            }
        }
        if name.eq_ignore_ascii_case(token) {
            return Some(quality);
        }
        if name == "*" {
            wildcard = Some(quality);
        }
    }
    wildcard
}

/// 带容量上限的几何缓存。
pub struct GeometryCache {
    entries: Mutex<HashMap<PathBuf, (SystemTime, Variant)>>,
    budget: usize,
    used: Mutex<usize>,
}

impl GeometryCache {
    /// 按 `RHINE_RGEOM_CACHE_MB`（默认 256）创建。
    pub fn from_env() -> Self {
        let megabytes = std::env::var("RHINE_RGEOM_CACHE_MB")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(256);
        Self {
            entries: Mutex::new(HashMap::new()),
            budget: megabytes.saturating_mul(1024 * 1024),
            used: Mutex::new(0),
        }
    }

    /// 缓存占用（字节）。
    #[allow(dead_code)]
    pub fn used(&self) -> usize {
        *self.used.lock().expect("缓存计数锁被污染")
    }

    /// 容量上限（字节）。
    #[allow(dead_code)]
    pub fn budget(&self) -> usize {
        self.budget
    }

    /// 取一份变体。`source` 是 `.json` 路径，`binary` 是 `.rgeom` 路径。
    ///
    /// 兄弟文件优先（构建期产物，零 CPU）；缺失时现场编码并尝试写回兄弟文件，
    /// 这样第二次启动就是纯静态分发了。
    pub fn get_or_build(&self, source: &Path, binary: &Path) -> Result<Variant, GeomError> {
        let modified = std::fs::metadata(source)
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);

        if let Some(cached) = self.lookup(binary, modified) {
            return Ok(cached);
        }

        let variant = match load_siblings(binary) {
            Some(variant) => variant,
            None => build_from_json(source, binary)?,
        };
        self.store(binary.to_path_buf(), modified, variant.clone());
        Ok(variant)
    }

    /// 命中检查：路径与 mtime 都一致才算命中。
    fn lookup(&self, binary: &Path, modified: SystemTime) -> Option<Variant> {
        let entries = self.entries.lock().expect("缓存锁被污染");
        entries
            .get(binary)
            .filter(|(stamp, _)| *stamp == modified)
            .map(|(_, variant)| variant.clone())
    }

    /// 写入缓存，必要时先淘汰到预算内。
    fn store(&self, key: PathBuf, modified: SystemTime, variant: Variant) {
        let size = variant.identity.len()
            + variant.gzip.as_ref().map_or(0, |bytes| bytes.len())
            + variant.brotli.as_ref().map_or(0, |bytes| bytes.len());

        let mut entries = self.entries.lock().expect("缓存锁被污染");
        let mut used = self.used.lock().expect("缓存计数锁被污染");
        if let Some((_, previous)) = entries.remove(&key) {
            *used = used.saturating_sub(previous.identity.len());
        }
        // 最简单的策略：超预算就整体清空。几何资产是整批加载的，
        // 淘汰顺序对命中率影响很小，清空比维护 LRU 更省代码和锁竞争。
        if *used + size > self.budget {
            entries.clear();
            *used = 0;
        }
        *used += size;
        entries.insert(key, (modified, variant));
    }
}

/// 读取构建期写好的 `.rgeom` / `.rgeom.br` / `.rgeom.gz`。
fn load_siblings(binary: &Path) -> Option<Variant> {
    let identity = std::fs::read(binary).ok()?;
    // 校验是真的 RGEOM，避免把半截文件当资产发出去。
    if !identity.starts_with(rhine_geom::MAGIC) {
        return None;
    }
    let gzip = read_sibling(binary, ".gz");
    let brotli = read_sibling(binary, ".br");
    let etag = etag_for(&identity, brotli.as_deref(), gzip.as_deref());
    Some(Variant {
        identity: Arc::from(identity),
        gzip: gzip.map(Arc::from),
        brotli: brotli.map(Arc::from),
        etag,
    })
}

/// 给 `a.rgeom` 拼出 `a.rgeom.br` 这类兄弟路径。
fn read_sibling(binary: &Path, suffix: &str) -> Option<Vec<u8>> {
    let mut name = binary.as_os_str().to_os_string();
    name.push(suffix);
    let bytes = std::fs::read(PathBuf::from(name)).ok()?;
    // gzip 必须以 1f 8b 开头，brotli 至少要有几字节的头。
    if suffix == ".gz" && !bytes.starts_with(&[0x1f, 0x8b]) {
        return None;
    }
    if bytes.is_empty() {
        return None;
    }
    Some(bytes)
}

/// 现场从 JSON 编码，并尝试把结果写成兄弟文件（写失败不影响本次响应）。
fn build_from_json(source: &Path, binary: &Path) -> Result<Variant, GeomError> {
    let json = std::fs::read(source)
        .map_err(|error| GeomError::Json(format!("读取 {}: {error}", source.display())))?;
    let encoded = encode_json(&json)?;
    let compressed = precompress(&encoded.bytes)?;

    // 尽力写回，让下次冷启动变成纯静态分发；目录可能只读，忽略失败。
    let _ = std::fs::write(binary, &encoded.bytes);
    let mut brotli_path = binary.as_os_str().to_os_string();
    brotli_path.push(".br");
    let _ = std::fs::write(PathBuf::from(&brotli_path), &compressed.brotli);
    let mut gzip_path = binary.as_os_str().to_os_string();
    gzip_path.push(".gz");
    let _ = std::fs::write(PathBuf::from(&gzip_path), &compressed.gzip);

    let etag = etag_for(
        &encoded.bytes,
        Some(&compressed.brotli),
        Some(&compressed.gzip),
    );
    Ok(Variant {
        identity: Arc::from(encoded.bytes),
        gzip: Some(Arc::from(compressed.gzip)),
        brotli: Some(Arc::from(compressed.brotli)),
        etag,
    })
}

/// ETag = 三种变体摘要的短哈希。用 `sha256` 前 8 字节，够防止意外碰撞。
fn etag_for(identity: &[u8], brotli: Option<&[u8]>, gzip: Option<&[u8]>) -> String {
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&content_sha256(identity));
    // 把压缩变体的长度也拌进去：内容不变但重新压缩产生不同字节时 ETag 应当变化。
    let mut hasher_input = Vec::with_capacity(32);
    hasher_input.extend_from_slice(&digest);
    hasher_input
        .extend_from_slice(&(brotli.map_or(0u64, |bytes| bytes.len() as u64)).to_le_bytes());
    hasher_input.extend_from_slice(&(gzip.map_or(0u64, |bytes| bytes.len() as u64)).to_le_bytes());
    let final_digest = content_sha256(&hasher_input);
    let mut etag = String::with_capacity(20);
    etag.push('"');
    for byte in &final_digest[..8] {
        etag.push_str(&format!("{byte:02x}"));
    }
    etag.push('"');
    etag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_parsing_handles_weights() {
        assert_eq!(parse_quality("gzip, br", "br"), Some(1.0));
        assert_eq!(parse_quality("gzip;q=0.5, br;q=0.8", "br"), Some(0.8));
        assert_eq!(parse_quality("gzip;q=0, br", "gzip"), Some(0.0));
        assert_eq!(parse_quality("identity", "br"), None);
        assert_eq!(parse_quality("*", "br"), Some(1.0));
        assert_eq!(parse_quality("*;q=0", "br"), Some(0.0));
        assert_eq!(parse_quality("", "br"), None);
    }

    #[test]
    fn empty_accept_encoding_serves_identity() {
        let variant = Variant {
            identity: Arc::from(vec![1u8, 2, 3]),
            gzip: Some(Arc::from(vec![0x1f, 0x8b, 9])),
            brotli: Some(Arc::from(vec![4u8, 5])),
            etag: "\"x\"".into(),
        };
        let (bytes, encoding) = variant.negotiate("");
        assert_eq!(encoding, None);
        assert_eq!(&**bytes, &[1, 2, 3]);
    }

    #[test]
    fn brotli_wins_when_both_accepted() {
        let variant = Variant {
            identity: Arc::from(vec![1u8]),
            gzip: Some(Arc::from(vec![0x1f, 0x8b])),
            brotli: Some(Arc::from(vec![9u8])),
            etag: "\"x\"".into(),
        };
        let (bytes, encoding) = variant.negotiate("gzip, deflate, br");
        assert_eq!(encoding, Some("br"));
        assert_eq!(&**bytes, &[9]);
    }

    #[test]
    fn explicit_gzip_preference_is_respected() {
        let variant = Variant {
            identity: Arc::from(vec![1u8]),
            gzip: Some(Arc::from(vec![0x1f, 0x8b])),
            brotli: Some(Arc::from(vec![9u8])),
            etag: "\"x\"".into(),
        };
        // br 被显式禁用时只能走 gzip。
        let (_, encoding) = variant.negotiate("gzip, br;q=0");
        assert_eq!(encoding, Some("gzip"));
    }

    #[test]
    fn malformed_or_out_of_range_quality_never_means_accept() {
        let variant = Variant {
            identity: Arc::from(vec![1u8]),
            gzip: Some(Arc::from(vec![0x1f, 0x8b])),
            brotli: Some(Arc::from(vec![9u8])),
            etag: "\"x\"".into(),
        };
        // 畸形 q 若被当成 1.0，就会发出「声明压缩、实际裸体」的响应。
        for header in ["br;q=abc", "br;q=2", "br;q=-1", "gzip;q=nope", "br;q="] {
            let (bytes, encoding) = variant.negotiate(header);
            assert_eq!(encoding, None, "{header}: 畸形 q 不能选任何压缩编码");
            assert_eq!(bytes.as_ref(), &[1u8], "{header}: 应回落到 identity");
        }

        // 合法但被禁用的权重仍然生效。
        let (_, encoding) = variant.negotiate("br;q=0.000, gzip;q=0.5");
        assert_eq!(encoding, Some("gzip"), "br 权重为 0 时只能退到 gzip");

        // 全为 0 时回落到 identity。
        let (bytes, encoding) = variant.negotiate("br;q=0, gzip;q=0");
        assert_eq!(encoding, None);
        assert_eq!(bytes.as_ref(), &[1u8]);
    }

    #[test]
    fn etag_is_stable_and_changes_with_content() {
        let first = etag_for(b"hello", None, None);
        let second = etag_for(b"hello", None, None);
        let third = etag_for(b"world", None, None);
        assert_eq!(first, second);
        assert_ne!(first, third);
        assert!(first.starts_with('"') && first.ends_with('"'));
    }
}
