# RGEOM 二进制几何容器 v2

站点的三维几何以 JSON 顶点数组发布（`public/assets/geometry/**/*.json`，合计约 140 MB）。JSON 在这里是三重浪费：

1. **体积**：十进制浮点文本，`-0.0205994695,` 这样的数字平均 13 字节，而 float32 只需 4 字节。
2. **解析**：`JSON.parse` 要为每个数字建一个 Number 对象，再逐个转成 `Float32Array`（`tree.json` 实测 31.8 MB / 92 ms）。
3. **传输**：原服务不做任何压缩，140 MB 原样下发。

RGEOM 用一个定长表头 + 对齐的裸二进制负载替代它：浏览器拿到 `ArrayBuffer` 后直接 `new Float32Array(buffer, offset, len)`，**零拷贝、零解析**。

## 字节布局

所有整数小端（little-endian）。

### 文件头（32 字节）

| 偏移 | 类型 | 含义 |
|---|---|---|
| 0  | `u8[8]` | 魔数 `RGEOM2\r\n` |
| 8  | `u32`   | 版本号，当前 `2` |
| 12 | `u32`   | 标志位，bit0 = 含索引缓冲 |
| 16 | `u32`   | 条目数（属性数 + 索引） |
| 20 | `u32`   | 保留，写 `0` |
| 24 | `u64`   | 负载起始偏移（8 字节对齐） |

### 条目表（每条 32 字节）

紧接文件头，`条目数` 条，按名字升序排列（便于二分查找）。

| 偏移 | 类型 | 含义 |
|---|---|---|
| 0  | `u8[16]` | 名字，UTF-8，右侧补 `0`；最长 16 字节 |
| 16 | `u16`    | 元素类型：`0`=f32，`1`=u16，`2`=u32 |
| 18 | `u16`    | itemSize：position 为 3，uv 为 2，index 为 1 |
| 20 | `u32`    | 元素个数（不是字节数） |
| 24 | `u64`    | 数据起始偏移（相对文件头） |

条目总长 = 32 + 32 × 条目数；数据区从 `align8(条目总长)` 开始，各属性按 4 字节对齐依次排列。

### 对齐保证

- 每个属性的 `数据起始偏移 % 4 == 0`，因此 f32/u32 视图合法；u16 只需 `% 2 == 0`。
- 负载起始 8 字节对齐，全文件按 4 字节对齐后可以直接喂给 `Float32Array` / `Uint32Array` / `Uint16Array` 的 `byteOffset`。

## 标的（payload）语义

与原 JSON 一一对应，属性名沿用运行时契约：

- `position` / `normal` / `uv` / `uv2` / `vdata`：`f32`
- `index`：`u16` 或 `u32`（任一元素 > 65535 则用 u32，与站点 `Geometry.arrayNeedsUint32` 判定一致）
- `skinIndex`：`u16`，`skinWeight`：`f32`

`itemSize` 依属性名固定：`position`=3、`normal`=3、`uv`=2、`uv2`=2、`vdata`=3、`index`=1、`skinIndex`=4、`skinWeight`=4。

## 传输

同一个 URL 同时承载三种编码，由 `Accept-Encoding` 协商：

| 请求头 | 响应 |
|---|---|
| `Accept-Encoding: br` | 预压缩 brotli 字节 + `Content-Encoding: br` + `Content-Type: application/octet-stream` |
| `Accept-Encoding: gzip` | 预压缩 gzip 字节 + `Content-Encoding: gzip` |
| 其他 | 裸 RGEOM 字节 |

浏览器的网络栈会透明解压，`fetch().arrayBuffer()` 拿到的就是未压缩的 RGEOM 字节——前端不需要 `DecompressionStream`（Chrome 也不支持 `'br'`）。

`tree.json` 的实测链路：31.8 MB JSON → 9.0 MB RGEOM → 2.55 MB brotli → 浏览器解压后 9.0 MB 直接建视图。

## 兼容与回退

- 原 HTMLWorker 只认 `.json` / `.bin`。前端改动只增加一条分支：请求 `X.rgeom`，失败自动退回 `X.json`。
- 没有任何 `.rgeom` 也能跑：Node 服务没有这条路由，404 即触发回退。因此本容器是**纯增量**优化。
- `scripts/check.mjs` 的原图哈希、受保护模块、UIL 参数校验全部不受影响。
