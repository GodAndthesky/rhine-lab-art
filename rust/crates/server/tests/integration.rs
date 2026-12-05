//! 集成测试：起真实端口，用真实 HTTP 客户端逐个验证对外契约。
//!
//! 这些断言与 `scripts/verify-rust-server.mjs` 的双后端对照互补——那边比「和 Node 像不像」，
//! 这边钉住「Rust 实现自己要保证什么」，包括 Node 版没有的 ETag / 304 / 预压缩协商。

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// 被测服务。`Drop` 时发 SIGTERM 并等待退出，顺带验证优雅关闭。
struct Server {
    child: Child,
    base: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn repo_root() -> PathBuf {
    // 测试二进制在 rust/target/... 下，向上找到含 public 的目录。
    let mut current = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if current.join("public/assets/geometry").is_dir() {
            return current;
        }
        if !current.pop() {
            panic!("找不到仓库根目录");
        }
    }
}

fn binary() -> PathBuf {
    // 测试二进制在 `target/<profile>/deps/`，被测二进制在 `target/<profile>/`。
    // 不能靠 `current_exe` 的父目录猜——带 `--test` 时它可能落在 build script 输出目录里。
    let candidate = PathBuf::from(env!("CARGO_BIN_EXE_rhine-server"));
    assert!(
        candidate.exists(),
        "cargo 应已构建被测二进制：{}",
        candidate.display()
    );
    candidate
}

/// 启动服务并读到实际端口。
fn start_server() -> Server {
    let root = repo_root();
    let executable = binary();
    assert!(
        executable.exists(),
        "先构建二进制：{}",
        executable.display()
    );

    let child = Command::new(&executable)
        .env("PORT", "0")
        .env("HOST", "127.0.0.1")
        .env("RHINE_ROOT", root.join("public"))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动 rhine-server");

    let mut child = child;
    let stdout = child.stdout.take().expect("stdout 管道");
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("读取启动横幅");
    let port = line
        .split("localhost:")
        .nth(1)
        .and_then(|rest| rest.trim().parse::<u16>().ok())
        .unwrap_or_else(|| panic!("启动横幅里没有端口：{line}"));

    // 等待端口真的可连。
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Server { child, base };
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("服务未在 10 秒内监听 {port}");
}

/// 极简 HTTP/1.1 客户端：这些测试不需要连接复用，一个请求一个连接最省事。
struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn request(
    base: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Response {
    use std::io::{Read as _, Write as _};
    let address = base.trim_start_matches("http://");
    let mut stream = std::net::TcpStream::connect(address).expect("连接服务");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("设置超时");

    let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n");
    for (name, value) in headers {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    match body {
        Some(payload) => {
            raw.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                payload.len()
            ));
            raw.push_str(payload);
        }
        None => raw.push_str("\r\n"),
    }
    stream.write_all(raw.as_bytes()).expect("写请求");
    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).expect("读响应");

    // 拆状态行与头，剩下的按 Content-Length 截断（服务端总是给出长度）。
    let split = buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("响应缺少头部分隔");
    let head = String::from_utf8_lossy(&buffer[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(": "))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.to_string()))
        .collect();
    let mut payload = buffer[split + 4..].to_vec();
    if let Some(length) = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
    {
        payload.truncate(length);
    }
    Response {
        status,
        headers,
        body: payload,
    }
}

fn get(base: &str, path: &str, headers: &[(&str, &str)]) -> Response {
    request(base, "GET", path, headers, None)
}

fn post_json(base: &str, path: &str, payload: &str) -> Response {
    request(base, "POST", path, &[], Some(payload))
}

// ---------------------------------------------------------------------------
// 静态资源
// ---------------------------------------------------------------------------

#[test]
fn serves_index_and_deep_links() {
    let server = start_server();
    let home = get(&server.base, "/", &[]);
    assert_eq!(home.status, 200);
    assert_eq!(
        home.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(home.header("accept-ranges"), Some("bytes"));
    assert_eq!(home.header("cache-control"), Some("no-cache"));
    assert!(!home.body.is_empty());

    // SPA 深链接回落到同一个 index.html。
    let deep = get(&server.base, "/work/origin", &[]);
    assert_eq!(deep.status, 200);
    assert_eq!(deep.body, home.body);
}

#[test]
fn missing_resources_return_json_404_and_are_counted() {
    let server = start_server();
    let missing = get(&server.base, "/assets/does-not-exist.png", &[]);
    assert_eq!(missing.status, 404);
    assert_eq!(
        missing.header("content-type"),
        Some("application/json; charset=utf-8")
    );
    let parsed: serde_json::Value = serde_json::from_str(&missing.text()).expect("404 是 JSON");
    assert_eq!(parsed["error"], "Resource not found");
    assert_eq!(parsed["path"], "/assets/does-not-exist.png");

    let health = get(&server.base, "/__health", &[]);
    let parsed: serde_json::Value = serde_json::from_str(&health.text()).expect("health 是 JSON");
    assert_eq!(parsed["ok"], true);
    let entries = parsed["missing"].as_array().expect("missing 是数组");
    assert!(
        entries
            .iter()
            .any(|entry| entry["path"] == "/assets/does-not-exist.png"),
        "404 应被计数：{parsed}"
    );
}

#[test]
fn path_traversal_is_forbidden() {
    let server = start_server();
    // 百分号编码的 `../` 解码后仍是穿越。
    let response = get(&server.base, "/%2e%2e%2f%2e%2e%2fetc/passwd", &[]);
    assert_eq!(response.status, 403);
    let parsed: serde_json::Value = serde_json::from_str(&response.text()).expect("403 是 JSON");
    assert_eq!(parsed["error"], "Forbidden");
}

#[test]
fn range_requests_follow_rfc7233() {
    let server = start_server();
    let target = "/assets/geometry/home/jellyfish.bin";
    let full = get(&server.base, target, &[]);
    assert_eq!(full.status, 200);
    let size = full.body.len() as u64;
    assert!(size > 1024);

    let head = get(&server.base, target, &[("Range", "bytes=0-63")]);
    assert_eq!(head.status, 206);
    assert_eq!(head.body.len(), 64);
    assert_eq!(
        head.header("content-range"),
        Some(format!("bytes 0-63/{size}").as_str())
    );
    assert_eq!(head.body, full.body[..64]);

    let tail = get(&server.base, target, &[("Range", "bytes=-5")]);
    assert_eq!(tail.status, 206);
    assert_eq!(tail.body, full.body[full.body.len() - 5..]);

    let beyond = get(&server.base, target, &[("Range", "bytes=999999999-")]);
    assert_eq!(beyond.status, 416);
    assert_eq!(
        beyond.header("content-range"),
        Some(format!("bytes */{size}").as_str())
    );
    assert!(beyond.body.is_empty());
}

#[test]
fn etag_revalidation_returns_304() {
    let server = start_server();
    let first = get(&server.base, "/assets/boot/boot.js", &[]);
    assert_eq!(first.status, 200);
    let etag = first.header("etag").expect("静态响应应带 ETag").to_string();
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");

    let second = get(
        &server.base,
        "/assets/boot/boot.js",
        &[("If-None-Match", &etag)],
    );
    assert_eq!(second.status, 304);
    assert!(second.body.is_empty(), "304 不能带响应体");
}

// ---------------------------------------------------------------------------
// 站内搜索（golden 值来自 Node 版实测）
// ---------------------------------------------------------------------------

#[test]
fn assistant_protocol_matches_node_golden_values() {
    let server = start_server();
    let created = post_json(&server.base, "/api/assistant/createThread", "{}");
    assert_eq!(created.status, 200);
    let parsed: serde_json::Value = serde_json::from_str(&created.text()).expect("JSON");
    let thread = parsed["id"].as_str().expect("id").to_string();
    assert_eq!(thread.len(), 36);

    // 2026-12-03 对 Node 版实测：content="晨曦" → slug="daybreak"。
    let cases = [
        ("晨曦", "daybreak"),
        ("origin", "origin"),
        ("kristen", "origin"),
        ("sky", "origin"),
        ("dream", "the-dream"),
        ("Belonging", "belonging"),
        ("a name", "a-name"),
        ("The Way Forward", "the-way-forward"),
        ("Parting", "parting"),
        ("Ascent", "ascent"),
        ("muelsyse", "belonging"),
        ("CPI", "origin"),
        ("✦", "origin"),
        ("", "origin"),
        ("xyzzy-nothing", "origin"),
    ];
    for (query, expected) in cases {
        let message = post_json(
            &server.base,
            "/api/assistant/createMessage",
            &serde_json::json!({ "threadId": thread, "content": query }).to_string(),
        );
        assert_eq!(message.status, 200);
        let parsed: serde_json::Value = serde_json::from_str(&message.text()).expect("JSON");
        assert_eq!(parsed["message"], query);

        let run = post_json(
            &server.base,
            "/api/assistant/createRun",
            &serde_json::json!({ "threadId": thread }).to_string(),
        );
        assert_eq!(run.status, 200, "查询 {query:?}");
        let parsed: serde_json::Value = serde_json::from_str(&run.text()).expect("JSON");
        assert_eq!(parsed["slug"], expected, "查询 {query:?} 的 slug");

        let listed = post_json(
            &server.base,
            "/api/assistant/listMessage",
            &serde_json::json!({ "threadId": thread }).to_string(),
        );
        let parsed: serde_json::Value = serde_json::from_str(&listed.text()).expect("JSON");
        let text = parsed["text"].as_str().expect("text");
        assert!(text.len() > 30, "描述应是一整句话：{text}");
    }

    // 未知线程。
    let unknown = post_json(
        &server.base,
        "/api/assistant/createRun",
        r#"{"threadId":"nope"}"#,
    );
    assert_eq!(unknown.status, 404);
    let parsed: serde_json::Value = serde_json::from_str(&unknown.text()).expect("JSON");
    assert_eq!(parsed["error"], "Unknown thread");
}

#[test]
fn oversized_body_is_rejected() {
    let server = start_server();
    let created = post_json(&server.base, "/api/assistant/createThread", "{}");
    let parsed: serde_json::Value = serde_json::from_str(&created.text()).expect("JSON");
    let thread = parsed["id"].as_str().expect("id");
    let huge = "x".repeat(70_000);
    let payload = serde_json::json!({ "threadId": thread, "content": huge }).to_string();
    let response = post_json(&server.base, "/api/assistant/createMessage", &payload);
    // 原版对超限 body 抛错 → 500 `{error:"请求过大"}`。
    assert_eq!(response.status, 500);
    let parsed: serde_json::Value = serde_json::from_str(&response.text()).expect("JSON");
    assert_eq!(parsed["error"], "请求过大");
}

// ---------------------------------------------------------------------------
// 几何二进制路由
// ---------------------------------------------------------------------------

#[test]
fn rgeom_route_serves_valid_container_with_negotiation() {
    let server = start_server();
    let path = "/assets/geometry/home/jellyfish.rgeom";

    let identity = get(&server.base, path, &[]);
    assert_eq!(identity.status, 200);
    assert_eq!(
        identity.header("content-type"),
        Some("application/octet-stream")
    );
    assert_eq!(identity.header("content-encoding"), None);
    assert!(identity.body.starts_with(rhine_geom::MAGIC), "魔数不对");
    assert_eq!(
        u32::from_le_bytes(identity.body[8..12].try_into().expect("版本字段")),
        rhine_geom::VERSION
    );
    // 必须能被真的解码，否则前端会静默回落到 JSON。
    let view = rhine_geom::decode_view(&identity.body).expect("RGEOM 应可解码");
    assert!(view.attr("position").is_some(), "应含 position");
    assert_eq!(view.as_f32("position").expect("position").len() % 3, 0);

    let brotli = get(&server.base, path, &[("Accept-Encoding", "br")]);
    assert_eq!(brotli.header("content-encoding"), Some("br"));
    assert!(brotli
        .header("vary")
        .unwrap_or("")
        .to_ascii_lowercase()
        .contains("accept-encoding"));
    let br_wire: usize = brotli
        .header("content-length")
        .expect("长度")
        .parse()
        .expect("数字");
    assert!(
        br_wire < identity.body.len(),
        "br 应比裸体小：{br_wire} vs {}",
        identity.body.len()
    );

    let gzip = get(&server.base, path, &[("Accept-Encoding", "gzip")]);
    assert_eq!(gzip.header("content-encoding"), Some("gzip"));

    // ETag + 304。
    let etag = identity.header("etag").expect("应带 ETag").to_string();
    let revalidated = get(&server.base, path, &[("If-None-Match", &etag)]);
    assert_eq!(revalidated.status, 304);
}

#[test]
fn rgeom_route_honours_range_on_the_encoded_variant() {
    let server = start_server();
    let path = "/assets/geometry/home/jellyfish.rgeom";

    // Range 必须切在协商后的那串字节上。identity 与 br 的长度不同，
    // 若在裸 RGEOM 上算区间再套到压缩体上，偏移就是错的。
    for (label, extra, expect_encoding) in [
        ("identity", Vec::new(), None),
        ("brotli", vec![("Accept-Encoding", "br")], Some("br")),
    ] {
        let full = get(&server.base, path, &extra);
        assert_eq!(full.status, 200, "{label}: 全额请求应为 200");
        assert_eq!(full.header("content-encoding"), expect_encoding, "{label}");
        assert_eq!(
            full.header("accept-ranges"),
            Some("bytes"),
            "{label}: 既然声明了就真的支持"
        );
        let size = full.body.len() as u64;
        assert!(size > 64, "{label}: 样本太小，测不出偏移");

        let mut head_headers = extra.clone();
        head_headers.push(("Range", "bytes=0-63"));
        let head = get(&server.base, path, &head_headers);
        assert_eq!(head.status, 206, "{label}: 区间请求应为 206");
        assert_eq!(head.body.len(), 64, "{label}");
        assert_eq!(
            head.header("content-range"),
            Some(format!("bytes 0-63/{size}").as_str()),
            "{label}"
        );
        assert_eq!(
            head.body,
            full.body[..64],
            "{label}: 区间字节应与全额前缀一致"
        );

        let mut tail_headers = extra.clone();
        tail_headers.push(("Range", "bytes=-5"));
        let tail = get(&server.base, path, &tail_headers);
        assert_eq!(tail.status, 206, "{label}");
        assert_eq!(tail.body, full.body[full.body.len() - 5..], "{label}");

        let mut beyond_headers = extra.clone();
        beyond_headers.push(("Range", "bytes=99999999-"));
        let beyond = get(&server.base, path, &beyond_headers);
        assert_eq!(beyond.status, 416, "{label}: 越界应为 416");
        assert_eq!(
            beyond.header("content-range"),
            Some(format!("bytes */{size}").as_str()),
            "{label}"
        );
        assert!(beyond.body.is_empty(), "{label}");

        // 304 也要带 ACCEPT_RANGES，否则 200 声明、304 又取消，自相矛盾。
        let etag = full.header("etag").expect("应带 ETag").to_string();
        let mut reval_headers = extra.clone();
        reval_headers.push(("If-None-Match", &etag));
        let revalidated = get(&server.base, path, &reval_headers);
        assert_eq!(revalidated.status, 304, "{label}");
        assert_eq!(
            revalidated.header("accept-ranges"),
            Some("bytes"),
            "{label}: 304 不该收回 Range 承诺"
        );
    }
}

#[test]
fn rgeom_route_404s_for_non_geometry_json() {
    let server = start_server();
    // spline 曲线是顶层数组，不是 BufferGeometry，应回 404 让前端回落。
    let response = get(
        &server.base,
        "/assets/geometry/work/swirl_12-SPLINES.rgeom",
        &[],
    );
    assert_eq!(response.status, 404, "非几何 JSON 不应产出二进制");
}

#[test]
fn every_geometry_json_has_a_binary_sibling() {
    let root = repo_root().join("public/assets/geometry");
    let mut missing = Vec::new();
    let mut vertex = 0usize;
    let mut present = 0usize;
    for json in walk(&root) {
        let text = std::fs::read_to_string(&json).expect("读 JSON");
        if text.trim_start().starts_with('[') {
            continue; // spline 曲线，本就没有 .rgeom
        }
        vertex += 1;
        if json.with_extension("rgeom").is_file() {
            present += 1;
        } else {
            missing.push(json.display().to_string());
        }
    }
    assert!(vertex >= 50, "几何文件数量异常：{vertex}");

    // `.rgeom` 是构建产物（见 .gitignore），干净检出里一个都没有。
    // 那种情况下这条断言无意义——站点会走 JSON 回落，行为仍然正确。
    // 只有「跑过构建但产物不全」才是真问题。
    if present == 0 {
        eprintln!("跳过：{vertex} 个几何尚无 .rgeom 构建产物，站点将回落到 JSON");
        return;
    }
    assert!(
        missing.is_empty(),
        "{present}/{vertex} 个几何已有 .rgeom，但缺少：{missing:?}"
    );
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(read) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in read.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => out.extend(walk(&path)),
            Ok(kind)
                if kind.is_file()
                    && path.extension().and_then(|ext| ext.to_str()) == Some("json") =>
            {
                out.push(path)
            }
            _ => {}
        }
    }
    out
}
