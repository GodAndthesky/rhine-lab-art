//! 静态资源解析：路径规范化、MIME、Range 解析、目录/深链接回落。
//!
//! 这一层完全对齐 `scripts/server.mjs` 的语义，唯一新增的是 ETag 条件请求。
//! 所有函数都是纯函数（除了 `resolve` 需要 `stat` 探测），便于单元测试。

use std::path::{Path, PathBuf};

/// 扩展名 → Content-Type。与 `scripts/server.mjs` 的 `mime` 表逐项一致。
///
/// 返回 `&'static str`，避免每个请求都分配字符串。
pub fn mime_for(extension: &str) -> &'static str {
    match extension {
        ".html" => "text/html; charset=utf-8",
        ".js" => "text/javascript; charset=utf-8",
        ".json" => "application/json; charset=utf-8",
        ".css" => "text/css; charset=utf-8",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".webp" => "image/webp",
        ".gif" => "image/gif",
        ".svg" => "image/svg+xml",
        ".mp4" => "video/mp4",
        ".webm" => "video/webm",
        ".mp3" => "audio/mpeg",
        ".woff" => "font/woff",
        ".woff2" => "font/woff2",
        ".otf" => "font/otf",
        ".wasm" => "application/wasm",
        ".ktx2" => "image/ktx2",
        ".vs" => "text/plain",
        ".bin" => "application/octet-stream",
        _ => "application/octet-stream",
    }
}

/// 按路径取 MIME。没有扩展名时按 Node 版的行为给 `application/octet-stream`
/// （Node 版对 index.html 回落也是先拼出文件名再取 MIME，所以这里要在拼完之后调用）。
pub fn mime_for_path(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{}", value.to_ascii_lowercase()))
        .unwrap_or_default();
    mime_for(&extension)
}

/// 一次 Range 请求的解析结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeOutcome {
    /// 没有 Range 头，发整个文件。
    Whole,
    /// 有效区间（闭区间），发 206。
    Partial { start: u64, end: u64 },
    /// 语法合法但区间落在文件外，发 416。
    Unsatisfiable,
}

/// 解析 RFC 7233 的 `bytes=` 单区间形式。多区间或畸形头按「忽略 Range」处理，
/// 与 Node 版正则 `^bytes=(\d*)-(\d*)$` 的行为一致。
pub fn parse_range(header: Option<&str>, size: u64) -> RangeOutcome {
    let Some(raw) = header else {
        return RangeOutcome::Whole;
    };
    let Some(spec) = raw.strip_prefix("bytes=") else {
        return RangeOutcome::Whole;
    };
    // 只支持单区间：出现逗号说明是多区间，回落到整个文件。
    if spec.contains(',') {
        return RangeOutcome::Whole;
    }
    let Some((head, tail)) = spec.split_once('-') else {
        return RangeOutcome::Whole;
    };
    let head = head.trim();
    let tail = tail.trim();
    if head.is_empty() && tail.is_empty() {
        return RangeOutcome::Whole;
    }

    // Node 版语义：两者都空 → 不处理；只有尾缀 → 取最后 N 字节。
    if head.is_empty() {
        let suffix: u64 = match tail.parse() {
            Ok(value) => value,
            Err(_) => return RangeOutcome::Whole,
        };
        if suffix == 0 {
            return RangeOutcome::Unsatisfiable;
        }
        let start = size.saturating_sub(suffix);
        return RangeOutcome::Partial {
            start,
            end: size.saturating_sub(1),
        };
    }

    let start: u64 = match head.parse() {
        Ok(value) => value,
        Err(_) => return RangeOutcome::Whole,
    };
    let mut end = if tail.is_empty() {
        size.saturating_sub(1)
    } else {
        match tail.parse::<u64>() {
            Ok(value) => value.min(size.saturating_sub(1)),
            Err(_) => return RangeOutcome::Whole,
        }
    };
    if end < start {
        end = start;
    }
    if start >= size {
        return RangeOutcome::Unsatisfiable;
    }
    RangeOutcome::Partial { start, end }
}

/// 路径穿越检查：规范化后必须以 `public` 为前缀。
///
/// 不接受符号链接逃逸之外的任何越界；`..` 段在拼接阶段就拒绝，
/// 因为站点资源名里不会出现 `..`，拒绝比规范化更安全。
pub fn is_traversing(pathname: &str) -> bool {
    pathname.split('/').any(|segment| segment == "..")
        || pathname.contains('\0')
        // 编码后的穿越在 decode 之后仍会带 `..`；双重编码不构成穿越，但要拒绝非法字节。
        || pathname.contains('\u{FFFD}')
}

/// 判断是否需要回落到 `index.html`（SPA 深链接）。
///
/// Node 版条件：没有扩展名，且不以 `/assets/` 或 `/remote/` 开头。
pub fn is_deep_link(pathname: &str) -> bool {
    if pathname.starts_with("/assets/") || pathname.starts_with("/remote/") {
        return false;
    }
    Path::new(pathname).extension().is_none()
}

/// 把请求路径拼成 publicDir 下的绝对路径。调用方已确认不是穿越。
pub fn join_public(public_dir: &Path, pathname: &str) -> PathBuf {
    let trimmed = pathname.trim_start_matches('/');
    if trimmed.is_empty() {
        return public_dir.join("index.html");
    }
    let mut result = public_dir.to_path_buf();
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        result.push(segment);
    }
    result
}

/// 从 `If-None-Match` 判断能否用 304 回复。
///
/// 只做精确匹配与 `*`，不解析弱校验符——几何资产用强 ETag，够用。
pub fn matches_etag(header: Option<&str>, etag: &str) -> bool {
    let Some(raw) = header else {
        return false;
    };
    let raw = raw.trim();
    if raw == "*" {
        return true;
    }
    raw.split(',').any(|candidate| {
        let candidate = candidate.trim();
        // 客户端可能带 W/ 前缀，弱比较时按相等处理。
        candidate == etag || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_matches_node_table() {
        assert_eq!(mime_for(".html"), "text/html; charset=utf-8");
        assert_eq!(mime_for(".js"), "text/javascript; charset=utf-8");
        assert_eq!(mime_for(".ktx2"), "image/ktx2");
        assert_eq!(mime_for(".wasm"), "application/wasm");
        assert_eq!(mime_for(".vs"), "text/plain");
        assert_eq!(mime_for(".unknown"), "application/octet-stream");
    }

    #[test]
    fn range_full_file_when_header_missing() {
        assert_eq!(parse_range(None, 100), RangeOutcome::Whole);
        assert_eq!(parse_range(Some("bytes="), 100), RangeOutcome::Whole);
        assert_eq!(parse_range(Some("items=0-5"), 100), RangeOutcome::Whole);
    }

    #[test]
    fn range_head_and_tail() {
        assert_eq!(
            parse_range(Some("bytes=0-63"), 1000),
            RangeOutcome::Partial { start: 0, end: 63 }
        );
        assert_eq!(
            parse_range(Some("bytes=100-"), 1000),
            RangeOutcome::Partial {
                start: 100,
                end: 999
            }
        );
        assert_eq!(
            parse_range(Some("bytes=-5"), 1000),
            RangeOutcome::Partial {
                start: 995,
                end: 999
            }
        );
        // 尾缀比文件大时取整个文件。
        assert_eq!(
            parse_range(Some("bytes=-5000"), 100),
            RangeOutcome::Partial { start: 0, end: 99 }
        );
    }

    #[test]
    fn range_clamps_oversized_end() {
        assert_eq!(
            parse_range(Some("bytes=10-999999"), 100),
            RangeOutcome::Partial { start: 10, end: 99 }
        );
    }

    #[test]
    fn range_unsatisfiable_beyond_size() {
        assert_eq!(
            parse_range(Some("bytes=999999999-"), 24517),
            RangeOutcome::Unsatisfiable
        );
        assert_eq!(
            parse_range(Some("bytes=-0"), 100),
            RangeOutcome::Unsatisfiable
        );
    }

    #[test]
    fn multi_range_falls_back_to_whole() {
        assert_eq!(
            parse_range(Some("bytes=0-10,20-30"), 100),
            RangeOutcome::Whole
        );
    }

    #[test]
    fn traversal_is_rejected() {
        assert!(is_traversing("/../etc/passwd"));
        assert!(is_traversing("/assets/../../etc/passwd"));
        assert!(!is_traversing("/assets/boot/boot.js"));
        assert!(!is_traversing("/work/origin"));
        assert!(is_traversing("/a\0b"));
    }

    #[test]
    fn deep_link_detection_matches_node() {
        assert!(is_deep_link("/work/origin"));
        assert!(is_deep_link("/"));
        assert!(!is_deep_link("/assets/nope"));
        assert!(!is_deep_link("/remote/cms/projects-dev.json"));
        assert!(!is_deep_link("/assets/data/uil.json"));
    }

    #[test]
    fn join_public_never_escapes() {
        let root = Path::new("/srv/public");
        assert_eq!(join_public(root, "/"), root.join("index.html"));
        assert_eq!(join_public(root, "/assets/a.js"), root.join("assets/a.js"));
        assert_eq!(
            join_public(root, "//assets//a.js"),
            root.join("assets/a.js")
        );
    }

    #[test]
    fn etag_matching() {
        assert!(matches_etag(Some("\"abc\""), "\"abc\""));
        assert!(matches_etag(Some("*"), "\"abc\""));
        assert!(matches_etag(Some("\"x\", \"abc\""), "\"abc\""));
        assert!(matches_etag(Some("W/\"abc\""), "\"abc\""));
        assert!(!matches_etag(Some("\"other\""), "\"abc\""));
        assert!(!matches_etag(None, "\"abc\""));
    }
}
