//! Rhine Lab 站点的 Rust 边缘服务。
//!
//! 与 `scripts/server.mjs` 一一对应，外部可观察行为保持兼容（有
//! `scripts/verify-rust-server.mjs` 做双后端对照），在此之上新增：
//!
//! - 静态响应的 `ETag` / `If-None-Match` 304（纯增强，不影响无条件的请求）；
//! - `/assets/geometry/**.rgeom` 二进制路由：预压缩兄弟文件优先，缺失时现场编码，
//!   按 `Accept-Encoding` 协商 br/gzip，带 `Vary` 与强 `ETag`。
//!
//! 启动：`PORT=4199 HOST=0.0.0.0 rhine-server`。

mod rgeom;
mod rooms;
mod search;
mod static_files;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{
    ACCEPT_ENCODING, CACHE_CONTROL, CONNECTION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE,
    CONTENT_TYPE, ETAG, IF_NONE_MATCH, RANGE, UPGRADE, VARY,
};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_util::io::ReaderStream;

use rhine_geom::GeomError;
use rooms::{Member, Rooms};
use search::Archive;

/// 大文件流式发送的分块大小（64 KiB 是常见页大小倍数，读盘与内存都合适）。
const STREAM_CHUNK: usize = 64 * 1024;
/// 小于这个尺寸的文件直接读进内存回，省一次系统调用与流式管道。
const INLINE_LIMIT: u64 = 64 * 1024;
/// 请求体上限，与 Node 版 `readBody` 的 65536 一致。
const MAX_BODY: usize = 65536;
/// 启动横幅，测试脚本按 `http://localhost:(\d+)` 解析实际端口。
const BANNER: &str = "Rhine Lab · Art Archive";

/// 进程级共享状态。
struct App {
    public_dir: PathBuf,
    geometry: Arc<rgeom::GeometryCache>,
    archive: Arc<Archive>,
    /// 线程序列化：原版是 `Map<threadId, {query, project}>`。
    threads: Mutex<std::collections::HashMap<String, Thread>>,
    /// 404 计数，供 `/__health` 查看缺失资源。
    missing: Mutex<std::collections::HashMap<String, u64>>,
    /// 房间协议状态。
    rooms: Mutex<Rooms>,
    /// 进程内请求计数，`/__health` 用。
    requests: AtomicU64,
}

#[derive(Default, Clone)]
struct Thread {
    query: String,
    project: Option<String>,
}

impl App {
    fn new(public_dir: PathBuf) -> Arc<Self> {
        let archive = match Archive::load(&public_dir.join("remote/cms/projects-dev.json")) {
            Ok(archive) => archive,
            Err(error) => {
                eprintln!("警告：站内搜索索引加载失败（{error}），搜索将回落到默认文案");
                Archive::from_json("[]").expect("空数组必然可解析")
            }
        };
        Arc::new(Self {
            public_dir,
            geometry: Arc::new(rgeom::GeometryCache::from_env()),
            archive: Arc::new(archive),
            threads: Mutex::new(std::collections::HashMap::new()),
            missing: Mutex::new(std::collections::HashMap::new()),
            rooms: Mutex::new(Rooms::new()),
            requests: AtomicU64::new(0),
        })
    }

    fn record_missing(&self, pathname: &str) {
        let mut missing = self.missing.lock().expect("404 计数锁被污染");
        *missing.entry(pathname.to_string()).or_insert(0) += 1;
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let root = std::env::var("RHINE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_public_dir());
    if !root.is_dir() {
        eprintln!("错误：找不到静态资源目录 {}", root.display());
        std::process::exit(1);
    }
    let public_dir = root.canonicalize().unwrap_or(root);

    let host = std::env::var("HOST").unwrap_or_else(|_| "0.0.0.0".into());
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4199);
    let address: SocketAddr = format!("{host}:{port}").parse()?;

    let app = App::new(public_dir);
    let listener = tokio::net::TcpListener::bind(address).await?;
    let bound = listener.local_addr()?;
    // 与原版同一行格式；PORT=0 时打印真实端口，测试脚本据此发现服务。
    println!("{BANNER}：http://localhost:{}", bound.port());

    let shutdown = shutdown_signal();
    let accept_loop = async {
        loop {
            let (stream, _peer) = match listener.accept().await {
                Ok(pair) => pair,
                Err(error) => {
                    eprintln!("接受连接失败：{error}");
                    continue;
                }
            };
            let app = app.clone();
            tokio::spawn(async move {
                let service = service_fn(move |request| {
                    let app = app.clone();
                    async move { handle(app, request).await }
                });
                if let Err(error) = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .with_upgrades()
                    .await
                {
                    // 客户端提前断开是常态，不打印噪音；只记录协议级错误。
                    let message = error.to_string();
                    if !message.contains("connection closed") && !message.contains("reset") {
                        eprintln!("连接错误：{message}");
                    }
                }
            });
        }
    };

    tokio::select! {
        _ = accept_loop => {}
        _ = shutdown => {
            println!("收到退出信号，正在关闭");
        }
    }
    Ok(())
}

/// 默认资源目录：二进制放在 `rust/target/release/` 时向上找到 `public`。
fn default_public_dir() -> PathBuf {
    if let Ok(raw) = std::env::var("RHINE_PUBLIC") {
        return PathBuf::from(raw);
    }
    let mut current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    loop {
        let candidate = current.join("public");
        if candidate.is_dir() {
            return candidate;
        }
        if !current.pop() {
            return PathBuf::from("public");
        }
    }
}

/// SIGTERM / SIGINT / Ctrl-C 三选一，让 `scripts/test.mjs` 的 SIGTERM 能干净退出。
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

/// 请求分发。
async fn handle(app: Arc<App>, request: Request<Incoming>) -> Result<Response<Body>, Infallible> {
    app.requests.fetch_add(1, Ordering::Relaxed);
    let response = match route(app, request).await {
        Ok(response) => response,
        Err(error) => {
            eprintln!("请求处理失败：{error}");
            json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &serde_json::json!({ "error": error }),
            )
        }
    };
    Ok(response)
}

type Body = http_body_util::combinators::BoxBody<Bytes, std::io::Error>;

fn full_body(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into())
        .map_err(|never| match never {})
        .boxed()
}

fn empty_body() -> Body {
    full_body(Bytes::new())
}

async fn route(app: Arc<App>, request: Request<Incoming>) -> Result<Response<Body>, String> {
    let pathname = decode_path(request.uri().path());

    // `/__health`：原版返回 ok 与 404 计数表。
    if pathname == "/__health" {
        let missing = app.missing.lock().expect("404 计数锁被污染");
        // `serde_json` 默认按字母序输出对象键，而 Node 的 `JSON.stringify` 保持插入顺序，
        // 原版是 `{ ok: true, missing: [...] }`。这里手写字符串精确复刻那个键序。
        let entries: Vec<String> = missing
            .iter()
            .map(|(path, count)| {
                format!(
                    "{{\"path\":{},\"count\":{count}}}",
                    serde_json::Value::String(path.clone())
                )
            })
            .collect();
        let body = format!("{{\"ok\":true,\"missing\":[{}]}}", entries.join(","));
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json; charset=utf-8")
            .header(CACHE_CONTROL, "no-store")
            .header(CONTENT_LENGTH, body.len())
            .body(full_body(body))
            .expect("health 响应头合法"));
    }

    // `/api/assistant/<action>`：只接受 POST。
    if let Some(action) = pathname.strip_prefix("/api/assistant/") {
        if request.method() != Method::POST {
            return Ok(json_response(
                StatusCode::NOT_FOUND,
                &serde_json::json!({ "error": "Unsupported operation" }),
            ));
        }
        return assistant(app, request, action).await;
    }

    // `/ws`：WebSocket 升级。
    if pathname == "/ws" {
        return upgrade_websocket(app, request).await;
    }

    if static_files::is_traversing(&pathname) {
        return Ok(json_response(
            StatusCode::FORBIDDEN,
            &serde_json::json!({ "error": "Forbidden" }),
        ));
    }

    // 几何二进制路由：`.rgeom` 在 `.json` 同级，鉴权已在上面完成。
    if let Some(stripped) = pathname.strip_suffix(".rgeom") {
        if !stripped.is_empty() && pathname.starts_with("/assets/geometry/") {
            return serve_rgeom(app, request, &pathname).await;
        }
    }

    serve_static(app, request, &pathname).await
}

/// 把百分号编码的路径解码；非法序列原样保留，交给后续「找不到」处理。
fn decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn json_response(status: StatusCode, value: &serde_json::Value) -> Response<Body> {
    let text = value.to_string();
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json; charset=utf-8")
        .header(CACHE_CONTROL, "no-store")
        .header(CONTENT_LENGTH, text.len())
        .body(full_body(text))
        .expect("JSON 响应头合法")
}

// ---------------------------------------------------------------------------
// 静态文件
// ---------------------------------------------------------------------------

async fn serve_static(
    app: Arc<App>,
    request: Request<Incoming>,
    pathname: &str,
) -> Result<Response<Body>, String> {
    let mut candidate = static_files::join_public(&app.public_dir, pathname);
    let mut metadata = tokio::fs::metadata(&candidate).await.ok();

    // 目录 → index.html。
    if metadata.as_ref().is_some_and(std::fs::Metadata::is_dir) {
        candidate = candidate.join("index.html");
        metadata = tokio::fs::metadata(&candidate).await.ok();
    }

    // SPA 深链接回落。
    // `Option::is_none_or` 到 1.82 才稳定，工作区 MSRV 是 1.75，这里用等价写法。
    let not_a_file = match metadata.as_ref() {
        Some(meta) => !meta.is_file(),
        None => true,
    };
    if not_a_file {
        if static_files::is_deep_link(pathname) {
            candidate = app.public_dir.join("index.html");
            metadata = tokio::fs::metadata(&candidate).await.ok();
        } else {
            app.record_missing(pathname);
            return Ok(json_response(
                StatusCode::NOT_FOUND,
                &serde_json::json!({ "error": "Resource not found", "path": pathname }),
            ));
        }
    }

    let Some(metadata) = metadata.filter(|meta| meta.is_file()) else {
        app.record_missing(pathname);
        return Ok(json_response(
            StatusCode::NOT_FOUND,
            &serde_json::json!({ "error": "Resource not found", "path": pathname }),
        ));
    };

    let size = metadata.len();
    let mime = static_files::mime_for_path(&candidate);
    let etag = weak_etag(&metadata, size);

    // 条件请求：命中就 304，省掉整个响应体。
    let if_none_match = request
        .headers()
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok());
    if static_files::matches_etag(if_none_match, &etag) {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(ETAG, &etag)
            .header(CACHE_CONTROL, "no-cache")
            .body(empty_body())
            .map_err(|error| error.to_string());
    }

    let range = static_files::parse_range(
        request
            .headers()
            .get(RANGE)
            .and_then(|value| value.to_str().ok()),
        size,
    );
    let (status, start, end) = match range {
        static_files::RangeOutcome::Whole => (StatusCode::OK, 0, size.saturating_sub(1)),
        static_files::RangeOutcome::Partial { start, end } => {
            (StatusCode::PARTIAL_CONTENT, start, end)
        }
        static_files::RangeOutcome::Unsatisfiable => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(CONTENT_RANGE, format!("bytes */{size}"))
                .header(CACHE_CONTROL, "no-cache")
                .body(empty_body())
                .map_err(|error| error.to_string());
        }
    };

    let length = if size == 0 { 0 } else { end - start + 1 };
    let mut builder = Response::builder()
        .status(status)
        .header(CONTENT_TYPE, mime)
        .header(hyper::header::ACCEPT_RANGES, "bytes")
        .header(CACHE_CONTROL, "no-cache")
        .header(ETAG, &etag)
        .header(CONTENT_LENGTH, length);
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
    }

    let is_head = request.method() == Method::HEAD;
    let body = if is_head || length == 0 {
        empty_body()
    } else if length <= INLINE_LIMIT {
        // 小文件整块读，少一层流式管道。
        match read_slice(&candidate, start, length).await {
            Ok(bytes) => full_body(Bytes::from(bytes)),
            Err(error) => return Err(error),
        }
    } else {
        // 大文件流式：只读需要的区间，内存占用与文件大小无关。
        let file = tokio::fs::File::open(&candidate)
            .await
            .map_err(|error| error.to_string())?;
        let mut file = file;
        if start > 0 {
            file.seek(std::io::SeekFrom::Start(start))
                .await
                .map_err(|error| error.to_string())?;
        }
        let limited = file.take(length);
        let stream = ReaderStream::with_capacity(limited, STREAM_CHUNK);
        let body_stream = stream.map(|chunk| chunk.map(Frame::data).map_err(std::io::Error::other));
        BodyExt::boxed(StreamBody::new(body_stream))
    };

    builder.body(body).map_err(|error| error.to_string())
}

/// 从文件读取指定区间。
async fn read_slice(path: &Path, start: u64, length: u64) -> Result<Vec<u8>, String> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|error| error.to_string())?;
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(|error| error.to_string())?;
    }
    let mut buffer = vec![0u8; length as usize];
    file.read_exact(&mut buffer)
        .await
        .map_err(|error| error.to_string())?;
    Ok(buffer)
}

/// 静态文件的 ETag：大小 + 修改时间纳秒。改动一次文件就必然变化。
fn weak_etag(metadata: &std::fs::Metadata, size: u64) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("\"{size:x}-{modified:x}\"")
}

// ---------------------------------------------------------------------------
// 几何二进制路由
// ---------------------------------------------------------------------------

async fn serve_rgeom(
    app: Arc<App>,
    request: Request<Incoming>,
    pathname: &str,
) -> Result<Response<Body>, String> {
    let public_dir = app.public_dir.clone();
    let binary = static_files::join_public(&public_dir, pathname);
    // `x.rgeom` 的源头是 `x.json`。
    let source = PathBuf::from(pathname.trim_end_matches(".rgeom").to_string() + ".json");
    let source_path = static_files::join_public(&public_dir, &source.to_string_lossy());

    if !source_path.is_file() && !binary.is_file() {
        app.record_missing(pathname);
        return Ok(json_response(
            StatusCode::NOT_FOUND,
            &serde_json::json!({ "error": "Resource not found", "path": pathname }),
        ));
    }

    // 编码/读盘是阻塞操作，放到阻塞线程池，别堵住 reactor。
    let cache = app.geometry.clone();
    let variant = tokio::task::spawn_blocking(move || cache.get_or_build(&source_path, &binary))
        .await
        .map_err(|error| error.to_string())?;
    let variant = match variant {
        Ok(variant) => variant,
        Err(error) => {
            // 非几何 JSON（spline 曲线）按「资源不存在」处理，与原版对缺文件的态度一致。
            // 按变体匹配而不是匹配 `Debug` 文本：后者一改派生格式就会静默错位。
            if matches!(error, GeomError::NotGeometry(_)) {
                app.record_missing(pathname);
                return Ok(json_response(
                    StatusCode::NOT_FOUND,
                    &serde_json::json!({ "error": "Resource not found", "path": pathname }),
                ));
            }
            return Err(format!("几何编码失败：{error}"));
        }
    };

    // 条件请求。
    let if_none_match = request
        .headers()
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok());
    if static_files::matches_etag(if_none_match, &variant.etag) {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(ETAG, &variant.etag)
            .header(VARY, "Accept-Encoding")
            .header(hyper::header::ACCEPT_RANGES, "bytes")
            .header(CACHE_CONTROL, "no-cache")
            .body(empty_body())
            .map_err(|error| error.to_string());
    }

    let accept = request
        .headers()
        .get(ACCEPT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let (bytes, encoding) = variant.negotiate(accept);
    // Range 必须切在「实际发出去的那串字节」上。协商可能返回 gzip/brotli 变体，
    // 在裸 RGEOM 上算区间会给出错误的偏移，所以顺序是先协商、后切分。
    let size = bytes.len() as u64;
    let range = static_files::parse_range(
        request
            .headers()
            .get(RANGE)
            .and_then(|value| value.to_str().ok()),
        size,
    );
    let (status, start, end) = match range {
        static_files::RangeOutcome::Whole => (StatusCode::OK, 0, size.saturating_sub(1)),
        static_files::RangeOutcome::Partial { start, end } => {
            (StatusCode::PARTIAL_CONTENT, start, end)
        }
        static_files::RangeOutcome::Unsatisfiable => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(CONTENT_RANGE, format!("bytes */{size}"))
                .header(CACHE_CONTROL, "no-cache")
                .body(empty_body())
                .map_err(|error| error.to_string());
        }
    };

    let length = if size == 0 { 0 } else { end - start + 1 };
    let is_head = request.method() == Method::HEAD;
    let mut builder = Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/octet-stream")
        .header(hyper::header::ACCEPT_RANGES, "bytes")
        .header(CACHE_CONTROL, "no-cache")
        .header(ETAG, &variant.etag)
        .header(VARY, "Accept-Encoding")
        .header(CONTENT_LENGTH, length);
    if let Some(encoding) = encoding {
        builder = builder.header(CONTENT_ENCODING, encoding);
    }
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
    }
    // `Bytes::from_owner` 让 `Arc<[u8]>` 零拷贝变成响应体——9 MB 的 tree.rgeom
    // 若走 `copy_from_slice` 每个请求都要多复制一次整个缓冲区。
    // 部分区间同理：`slice` 只做引用计数，不复制底层缓冲区。
    let body = if is_head || length == 0 {
        empty_body()
    } else {
        full_body(Bytes::from_owner(bytes.clone()).slice(start as usize..=end as usize))
    };
    builder.body(body).map_err(|error| error.to_string())
}

// ---------------------------------------------------------------------------
// 站内搜索
// ---------------------------------------------------------------------------

async fn assistant(
    app: Arc<App>,
    request: Request<Incoming>,
    action: &str,
) -> Result<Response<Body>, String> {
    let body = match collect_body(request).await {
        Ok(body) => body,
        Err(message) => {
            // 原版对超大 body 抛「请求过大」，被外层 catch 成 500。
            return Ok(json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &serde_json::json!({ "error": message }),
            ));
        }
    };

    match action {
        "createThread" => {
            let id = rooms::random_uuid();
            app.threads
                .lock()
                .expect("线程表锁被污染")
                .insert(id.clone(), Thread::default());
            Ok(json_response(
                StatusCode::OK,
                &serde_json::json!({ "id": id }),
            ))
        }
        "createMessage" => {
            let thread_id = body
                .get("threadId")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            let content = body
                .get("content")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            let mut threads = app.threads.lock().expect("线程表锁被污染");
            let Some(thread) = threads.get_mut(thread_id) else {
                return Ok(json_response(
                    StatusCode::NOT_FOUND,
                    &serde_json::json!({ "error": "Unknown thread" }),
                ));
            };
            thread.query = content.to_string();
            Ok(json_response(
                StatusCode::OK,
                &serde_json::json!({ "message": content }),
            ))
        }
        "createRun" => {
            let thread_id = body
                .get("threadId")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            let mut threads = app.threads.lock().expect("线程表锁被污染");
            let Some(thread) = threads.get_mut(thread_id) else {
                return Ok(json_response(
                    StatusCode::NOT_FOUND,
                    &serde_json::json!({ "error": "Unknown thread" }),
                ));
            };
            let query = thread.query.clone();
            let Some(project) = app.archive.rank(&query) else {
                return Ok(json_response(
                    StatusCode::NOT_FOUND,
                    &serde_json::json!({ "error": "Unknown thread" }),
                ));
            };
            thread.project = Some(project.slug.clone());
            Ok(json_response(
                StatusCode::OK,
                &serde_json::json!({ "slug": project.slug }),
            ))
        }
        "listMessage" => {
            let thread_id = body
                .get("threadId")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            let threads = app.threads.lock().expect("线程表锁被污染");
            let Some(thread) = threads.get(thread_id) else {
                return Ok(json_response(
                    StatusCode::NOT_FOUND,
                    &serde_json::json!({ "error": "Unknown thread" }),
                ));
            };
            let text = thread
                .project
                .as_deref()
                .and_then(|slug| app.archive.by_slug(slug))
                .map(|project| project.description.clone())
                .unwrap_or_else(|| "Explore our selected work.".to_string());
            Ok(json_response(
                StatusCode::OK,
                &serde_json::json!({ "text": text }),
            ))
        }
        _ => Ok(json_response(
            StatusCode::NOT_FOUND,
            &serde_json::json!({ "error": "Unsupported operation" }),
        )),
    }
}

/// 读取 JSON 请求体，超过 `MAX_BODY` 立即报错（与 Node 版一致）。
async fn collect_body(request: Request<Incoming>) -> Result<serde_json::Value, String> {
    let collected = request
        .into_body()
        .collect()
        .await
        .map_err(|error| error.to_string())?
        .to_bytes();
    if collected.len() > MAX_BODY {
        return Err("请求过大".into());
    }
    if collected.is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_slice(&collected).map_err(|error| error.to_string())
}

// ---------------------------------------------------------------------------
// WebSocket
// ---------------------------------------------------------------------------

async fn upgrade_websocket(
    app: Arc<App>,
    request: Request<Incoming>,
) -> Result<Response<Body>, String> {
    let key = request
        .headers()
        .get(hyper::header::SEC_WEBSOCKET_KEY)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    if key.is_empty() {
        return Ok(json_response(
            StatusCode::BAD_REQUEST,
            &serde_json::json!({ "error": "Missing Sec-WebSocket-Key" }),
        ));
    }

    // 站点用 `new WebSocket(url, ["permessage-deflate"])` 建立连接——那是**子协议**列表，
    // 不是扩展。Node 版靠 `handleProtocols: () => 'permessage-deflate'` 把这个值回显，
    // 浏览器才认为握手成功。少了这回显，真实站点会直接报错连不上。
    let negotiated = negotiate_subprotocol(request.headers());
    let accept = websocket_accept(&key);
    tokio::spawn(async move {
        let upgraded = hyper::upgrade::on(request).await;
        let Ok(upgraded) = upgraded else {
            return;
        };
        let io = TokioIo::new(upgraded);
        // 服务端侧不做扩展协商，压缩由浏览器自行决定。
        let config = WebSocketConfig::default();
        let mut stream = tokio_tungstenite::WebSocketStream::from_raw_socket(
            io,
            tokio_tungstenite::tungstenite::protocol::Role::Server,
            Some(config),
        )
        .await;
        run_socket(app, &mut stream).await;
    });

    let mut builder = Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(CONNECTION, "Upgrade")
        .header(UPGRADE, "websocket")
        .header(hyper::header::SEC_WEBSOCKET_ACCEPT, accept);
    if let Some(protocol) = negotiated {
        builder = builder.header(hyper::header::SEC_WEBSOCKET_PROTOCOL, protocol);
    }
    builder
        .body(empty_body())
        .map_err(|error| error.to_string())
}

/// 从 `Sec-WebSocket-Protocol` 里挑一个回显。
///
/// 站点只请求 `permessage-deflate`；我们按 Node 版 `handleProtocols` 的行为，
/// 只要客户端列了它就回它（我们不做压缩，但子协议名照样要回，否则浏览器会拒绝握手）。
fn negotiate_subprotocol(headers: &hyper::HeaderMap) -> Option<&'static str> {
    let raw = headers
        .get(hyper::header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())?;
    raw.split(',')
        .map(str::trim)
        .find(|token| token.eq_ignore_ascii_case("permessage-deflate"))
        .map(|_| "permessage-deflate")
}

/// RFC 6455 的 `Sec-WebSocket-Accept`：`base64(sha1(key + GUID))`。
fn websocket_accept(key: &str) -> String {
    use base64::Engine;
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

type Socket = tokio_tungstenite::WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

async fn run_socket(app: Arc<App>, stream: &mut Socket) {
    let (outgoing_tx, mut outgoing_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let member = Member {
        id: Rooms::new_session_id(),
        sink: outgoing_tx,
        user: serde_json::json!({}),
    };

    loop {
        tokio::select! {
            message = stream.next() => {
                let Some(Ok(message)) = message else { break };
                let replies = match message {
                    tokio_tungstenite::tungstenite::Message::Text(text) => {
                        let text = text.as_str();
                        if let Some(payload) = text.strip_prefix("binary:") {
                            app.rooms.lock().expect("房间锁被污染").broadcast_binary(&member, payload);
                            continue;
                        }
                        app.rooms.lock().expect("房间锁被污染").handle(&member, text)
                    }
                    tokio_tungstenite::tungstenite::Message::Binary(data) => {
                        // 原版把二进制当文本解析失败后广播；这里保持「不崩、只记录」。
                        match std::str::from_utf8(&data) {
                            Ok(text) => app.rooms.lock().expect("房间锁被污染").handle(&member, text),
                            Err(_) => Vec::new(),
                        }
                    }
                    tokio_tungstenite::tungstenite::Message::Ping(payload) => {
                        let _ = stream.send(tokio_tungstenite::tungstenite::Message::Pong(payload)).await;
                        continue;
                    }
                    tokio_tungstenite::tungstenite::Message::Close(_) => break,
                    _ => continue,
                };
                for reply in replies {
                    if stream
                        .send(tokio_tungstenite::tungstenite::Message::Text(reply))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
            queued = outgoing_rx.recv() => {
                match queued {
                    Some(text) => {
                        if stream
                            .send(tokio_tungstenite::tungstenite::Message::Text(text))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    None => break,
                }
            }
        }
    }

    app.rooms.lock().expect("房间锁被污染").leave(&member);
}
