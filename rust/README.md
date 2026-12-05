# Rust 加速：把站点的性能热点搬到 Rust

这个站点原本是一个纯静态导出 + 156 行 Node 服务的项目。它没有数据库、没有模板渲染、没有业务逻辑，所以「用 Rust 重写」如果只是把那个 Node 服务换掉，性能收益几乎为零——服务端的真实工作是**读文件、写 socket**，Node 在这两件事上并不慢。

真正贵的地方在别处。本文记录我们实际测出来的、值得用 Rust 重写的两个热点，以及量化后的收益。

## 热点一：几何资产的 JSON 解析与传输

站点的三维场景有 65 个几何 JSON，合计 **140 MB**。其中最大的 `tree_room/tree.json` 是 31.8 MB 的十进制浮点数组：

```json
{"position":[0.123456789,-1.23456789,...],"normal":[...],"uv":[...]}
```

这份数据的三个问题都能量化：

| 环节 | 实测 | 原因 |
|---|---|---|
| `JSON.parse` + 建 TypedArray | 92.5 ms | 每个数字先变 Number 对象，再逐个塞进 Float32Array |
| 传输 | 31.8 MB 未压缩 | 十进制文本，平均每个 float 13 字节，二进制只要 4 字节 |
| 内存峰值 | JSON 文本 + Value 树 + 最终数组三份 | 解析过程无法就地复用 |

### 做法：RGEOM 二进制容器

用 Rust 写了一个几何编解码器（`rust/crates/geom`），把上述 JSON 换成定长表头 + 4 字节对齐的裸二进制。完整字节规范见 [`rgeom-format.md`](./rgeom-format.md)。

关键设计：

1. **零拷贝解码**。浏览器拿到 `ArrayBuffer` 后按表头偏移直接 `new Float32Array(buffer, offset, count)`，不复制、不转换、不分配。Rust 侧的 `decode_view()` 同样只做表头校验和切片，实测 **200 ns**。
2. **手写标量扫描器**。编码不建 Value 树，直接逐字节认 `"key":[数字,数字,...]`。31.8 MB 的 tree.json 编码 **85.6 ms**，比 `JSON.parse` 还快一点，同时产出小得多的输出。
3. **预压缩落盘**。同一份 `.rgeom` 同时存 gzip-9 与 brotli-9 两份预压缩字节，服务按 `Accept-Encoding` 直接切片返回，不在请求路径上压缩。

### 实测账本

单位一律 **MiB**（1 MiB = 1024² B）。数字由 `.artifacts/rgeom-manifest.json` 的原始字节换算，可复算。

| | JSON | RGEOM | gzip | brotli |
|---|---|---|---|---|
| tree.json | 31.79 | 8.99 (28%) | 4.54 | **2.55 (8.0%)** |
| tree_trunk.json | 19.70 | 5.58 (28%) | 2.55 | **1.33 (6.8%)** |
| structure.json | 12.51 | 3.61 (29%) | 1.58 | **0.85 (6.8%)** |
| 全部 56 个几何 | 126.38 | 34.01 (26.9%) | 14.82 | **9.43 (7.5%)** |

浏览器端的解析成本从 92.5 ms 降到建视图的开销（微秒级），传输量降到 8%。

> **关于时间数字的性质**：体积那一列是确定性的，可随时用 `rhine-bench` 复算。上面提到的
> `92.5 ms` / `85.6 ms` / 微秒级解码属于**单次采样**，不是断言——同一台机器连跑 8 次，
> 编码耗时在 36–95 ms 之间波动，`tree.json` 的 Node `JSON.parse` 基线在 56–87 ms 之间，
> 解码在 73–205 ns 之间。量级是真实的，但具体数值取决于机器与当时负载，别当成基准。
> `crates/bench` 里的 `NODE_BASELINES_MS` 只是量级参照，不参与任何断言。

需要说清楚的是**这条链路在站点上真实覆盖多少**：浏览器实测 `hits 7 / misses 0`，站点实际用纯 JSON 加载的几何只有 5 个（`monogram-home`、`home/logo`、`jellyfish/bulb3`、两个 `logo_animation/*`），合计 11.2 MB → 2.5 MB。其余场景走 `.bin`（draco）或 `visible:false` 的备用节点，本来就不经过几何 JSON 加载器。三个 monogram 里只有 `monogram-home` 会被渲染（TreeScene / CleanRoom 运行时实际复用同一个基几何），所以「10 MB 的解析开销」在页面上真实发生一次，不是三次。

> 有 9 个 `-SPLINES.json` 是顶层数组的 spline 曲线，不是 BufferGeometry，容器会显式拒绝（`GeomError::NotGeometry`）并回落到原 JSON 路径。这类资产本来就不走几何加载器。

## 热点二：边缘服务的静态分发

Node 服务把整个文件 `createReadStream` 后 pipe 出去，Range 请求也只读需要的区间，这部分本身没有大问题。但它在三处会拖慢真实访问：

- 每个请求都要过一遍 `fs.stat` + `path.resolve` + 正则匹配 MIME；
- 没有预压缩协商，brotli/gzip 只能靠前置 Nginx；
- 单线程事件循环，慢客户端会占住唯一的读取管线。

Rust 版（`rust/crates/server`）用 tokio + hyper 重写，行为与 Node 版逐项对齐（有一份 `scripts/verify-rust-server.mjs` 做双后端对照）：

- 静态文件流式发送，Range 只读对应区间；
- `.rgeom` 路由内建 br/gzip 协商 + `ETag` + `If-None-Match` 304；
- 几何编码结果放进有容量上限的共享缓存（默认 256 MB），后续请求只做 `Arc` 切片；
- 站内搜索、`/ws` GameCenter 房间协议、深链接全部保留。

## 为什么不用 WASM 重写渲染

考虑过把粒子与流体模拟搬到 wasm。结论是不做，理由是可验证的：

- 那两个模块（`Fluid`、`MouseFluid`）已经在 GPU 上跑，CPU 侧每帧只有几次 uniform 写入；
- 把它们搬进 wasm 需要每帧跨边界拷贝纹理句柄和相机矩阵，边界开销大于收益；
- 仓库的 `scripts/check.mjs` 要求这些模块逐字节保持原发布版内容，改动会直接破坏「原动效 1:1 保留」这条约束。

所以 Rust 的边界划在**数据进入 GPU 之前**：解析、压缩、传输。这是热点，也是能明确量化收益的地方。

## 复现

```sh
# 编译
cd rust && cargo build --release

# 生成 .rgeom（幂等，源文件未变会跳过）
./target/release/rhine-encode --dir ../public/assets/geometry \
  --manifest ../.artifacts/rgeom-manifest.json

# 编码 + 解码基准（对照 Node 基线）
./target/release/rhine-bench ../public/assets/geometry

# 用 Rust 服务跑站点
PORT=4199 ./target/release/rhine-server

# 与 Node 服务逐项对照
RUST_URL=http://127.0.0.1:4199 node ../scripts/verify-rust-server.mjs
```

测试：`cargo test --workspace --release`（几何库的往返测试会遍历全部真实资产，逐位比对每个 float 的 `to_bits()`）。
