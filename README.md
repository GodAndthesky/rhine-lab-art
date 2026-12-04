# RHINE LAB — The shape of a dream

以莱茵生命为主题的个人《明日方舟》交互艺术网站：十四幅 CG、实时三维场景、鼠标粒子交互，以及深色实验室登录开场。

**[访问网站](https://rhine.reverieach.com) · [项目仓库](https://github.com/reverieach/rhine-lab-art)**

基于 [open-active-theory](https://github.com/Snychng/open-active-theory) 的场景与动效进行内容适配，登录开场改编自 [RhineLabUI](https://github.com/LBEILC/RhineLabUI)。本项目为非官方同人艺术研究，与鹰角网络及 Active Theory 无隶属关系。源码公开不代表第三方 CG、音乐、字体与运行时获得统一开源授权，详见[来源与许可](#来源与许可)。

## 运行画面

以下画面来自当前网站的实际录制，保留原来的实时 WebGL 渲染。采集与素材说明见 [截图来源](docs/images/README.md)。

![深色莱茵生命登录欢迎页](docs/images/rhine-boot.png)
![围绕脊柱排列的 CG 展品卡片](docs/images/rhine-archive.png)
![第十三张展品 Belonging 的鼠标粒子扰动](docs/images/rhine-belonging.png)

## 运行

需要 Node.js 24 或更新版本。

```sh
npm ci
npm run build
npm run dev
```

打开 http://localhost:4199/ 。修改源文件后重新 `npm run build`，刷新浏览器。`PORT=4200 npm run dev` 可指定端口。

## 展示与部署

项目需要 Node 服务来处理深链接、站内搜索和 WebSocket；不要只把 `public/` 当作完整服务部署。

- Ubuntu / Nginx / systemd 示例见 [部署说明](docs/DEPLOYMENT.md) 和 `deploy/`。
- [render.yaml](render.yaml) 是可选的 Render 部署模板；创建服务前自行核对平台当前套餐、配额与区域可达性。
- 本地服务默认监听所有网卡，便于局域网预览。仅本机访问可用 `HOST=127.0.0.1 npm run dev`。

仓库不包含服务器凭据、账户信息、备案资料、证书私钥或录屏成片。

## 已接入内容

- 登录：沿用 RhineLabUI 的标志笔画、身份提示、授权扫描、欢迎页逐帧动画；整体深色，止于欢迎页。主站真实资源就绪且欢迎帧停稳后，约 1.5 秒淡入原三维场景。就绪后可以跳到欢迎页；减少动态效果偏好会直接显示欢迎页。
- 标志：按 RhineLabUI 共享标志的贝塞尔轮廓生成三维挤出模型，替换首页、About、TreeScene、CleanRoom 所需几何和相关贴图。保留原始材质；CleanRoom 中缩小横向标志贴图，避免遮挡两侧文字。展品卡片贴图预留透明边距，避开原 LogoShader 左右各 10% 的裁切区，完整显示标志。
- 十四张 CG：全部为 PRTS 下载的 1600×900 原始 PNG，构建原样复制，不放大、不压缩。采用 01B / 02A / 03B；第 11 张为 CG-D《晨曦》。**无展示视频**。
- 原始特效：相机路径、场景顺序、滚动参数、GLSL、详情粒子与鼠标流体扰动继续使用原发布版。全屏模式显示完整 CG；正常展品详情仍走原来的实时图形渲染。
- 全英文页面与标题。十四段是主题性展陈，不是严格剧情时间顺序；文案为同人创作。《晨曦》明确来自 DV-8 BEG。
- 叙事顺序固定为 Origin → A Name → Fracture → The Dream → The Subjects → Awakening → Horizon → Intersection → Ascent → Parting → Daybreak → Farewell → Belonging → The Way Forward。

## 编辑入口

- `src/content.mjs`：顺序、英文文字、配色、标签、来源链接。
- `src/assets/rhine/01.png` 至 `14.png`：选定原图；`sources.json` 记录原始来源、尺寸与哈希。
- `src/rhine-shape.mjs`：莱茵生命三维轮廓生成。
- `src/boot/upstream/`：RhineLabUI 登录代码及 MIT 许可；`src/boot/entry.js` / `boot.css` / `bridge.html` 为接入与深色适配。
- `scripts/build.mjs`：内容适配、几何生成和原视觉基线校验。`public/` 为生成物与原站依赖资源。
- `rust/`：Rust 重写的边缘服务与几何编解码，见[下文](#rust-加速)。

## Rust 加速

站点的性能热点不在业务逻辑，而在**几何资产的解析与传输**：65 个几何 JSON 合计 140 MB，最大的单个文件 31.8 MB，浏览器里 `JSON.parse` 要 92.5 ms。这一层已用 Rust 重写，并用 `.rgeom` 二进制容器替换原始 JSON 顶点数组。

| | JSON | RGEOM | brotli |
|---|---|---|---|
| 站点实际加载的 5 个纯 JSON 几何 | 11.2 MB | 2.5 MB (22.3%) | 0.44 MB (4.0%) |
| 全部 56 个几何（含未被场景引用的） | 126.4 MB | 34.0 MB (26.9%) | 9.4 MB (7.5%) |

最大的一份是 About 场景的 `monogram-home.json`：10.25 MB → 2.15 MB，brotli 后 0.34 MB。浏览器端从「解析 10 MB JSON」变成「对 `ArrayBuffer` 建三个视图」，解析开销降到微秒级。前端只加一条探测分支：`.rgeom` 拿不到就自动回落原 JSON，所以**没有 Rust 工具链的机器构建出来的站点行为完全不变**。

> 只有 5 个几何是纯 JSON 加载的。其余场景用 `.bin`（draco 压缩）或 `visible:false` 的备用节点，不走这条链路——实测浏览器里 `hits 7 / misses 0`。

服务端（`rust/crates/server`，tokio + hyper）逐项对齐 `scripts/server.mjs`：静态文件、RFC 7233 Range、SPA 深链接、`/api/assistant/*` 站内搜索、`/ws` GameCenter 房间协议，另加 `.rgeom` 路由（预压缩兄弟文件优先、`ETag` + `If-None-Match` 304）。可用 `RHINE_SERVER=rust npm test` 让整套检查跑在 Rust 服务上。

```sh
cd rust && cargo build --release          # 编译服务与编码器
./target/release/rhine-encode --dir ../public/assets/geometry \
  --manifest ../.artifacts/rgeom-manifest.json   # 生成 .rgeom（幂等）
./target/release/rhine-bench ../public/assets/geometry  # 体积与解析基准
PORT=4199 ./target/release/rhine-server   # 用 Rust 服务跑站点
cargo test --workspace --release          # 56 项测试
```

设计取舍与实测数据见 [`rust/README.md`](rust/README.md)，二进制格式规范见 [`rust/docs/rgeom-format.md`](rust/docs/rgeom-format.md)。云编译与产物在 [`.github/workflows/rust.yml`](.github/workflows/rust.yml)。

## 验证

先启动服务，再运行 `npm run check`。它核验受保护模块、2577 项原始参数、shader、14 张原图尺寸与哈希、深链接、Range 与本地搜索。原仓库完整浏览器检查仍可用 `npm test`，记录输出到忽略目录 `.artifacts/`。本次另外使用桌面应用浏览器检查真实 WebGL 页面；桌面窄屏模拟不等于真实手机 GPU 验收。

在没有独立 GPU 的机器上（容器、软渲染、内存受限的手机），`npm test` 需要的两处环境适配集中在 `scripts/browser.mjs`，不改动站点代码：

- 原站会把软件渲染器判为不支持并跳转到 `unsupported.html`；检查环境只在浏览器上下文里改写 WebGL 的 renderer 报告值。
- 站点按 `navigator.hardwareConcurrency` 创建 `max(min(核数,8),4)` 个 hydra worker，每个 draco/basis wasm 实例预留约 1GB 虚拟地址空间。检查环境把硬件并发数报低，站点就会创建更少但各自独立的 worker，既避开内存耗尽，也避免复用同一 worker 导致的状态错乱。

```sh
apt-get install -y xvfb mesa-utils libgl1-mesa-dri
Xvfb :99 -screen 0 1280x800x24 -nolisten tcp &
DISPLAY=:99 PLAYWRIGHT_MESA=1 npm test
```

`RHINE_LOW_MEMORY=0` 关闭上述适配，`RHINE_HARDWARE_CONCURRENCY` 调整并发数，`RHINE_BOOT_TIMEOUT` 调整启动等待上限。

主站音乐默认关闭。已移除 About 中无关的手机配对二维码、重复社交图标及原机构的聊天隐私提示。About 保留项目 GitHub、PRTS、鹰角官网与明日方舟官网；展品保留各自的 PRTS 原图来源链接。

## 隐私与贡献

提交前检查 `git diff --cached`，不要提交 `.env`、浏览器会话、云账户资料、私钥或部署备份；本地测试输出放在 `.artifacts/`。建议使用 GitHub 提供的 `noreply` 提交邮箱。安装 [Gitleaks](https://github.com/gitleaks/gitleaks) 后可运行 `gitleaks git . --log-opts="--all" --redact` 扫描历史；配置仅排除已核实的动画表达式误报。

发现疑似凭据时，请勿在公开 Issue 中粘贴原值；先通过 GitHub 私密漏洞报告联系维护者。

## 来源与许可

这是非官方个人研究。RhineLabUI 代码采用 MIT，复制部分保留原许可。其未随仓库分发的商业 Novecento Webfont 未下载；开场使用该项目自带固定字形图形和 MiSans。Active Theory 发布包及原站字体、音乐未被授予统一开源许可；《明日方舟》CG 与品牌标志也不因个人研究或 MIT 代码而成为自由授权素材。细目见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
