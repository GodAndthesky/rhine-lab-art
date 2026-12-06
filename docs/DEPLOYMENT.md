# 部署说明

需要 Node.js 24+。先执行 `npm ci` 和 `npm run build`，再用 `npm start` 启动。服务读取 `HOST` 与 `PORT` 环境变量，不需要云 API 密钥。

## Ubuntu / Nginx

`deploy/rhine-lab.service` 与 `deploy/rhine-lab.nginx.conf` 是部署示例，不包含任何生产凭据。

1. 将项目放到 `/opt/rhine-lab`，或同步调整 service 文件中的运行目录。
2. 创建无登录权限的 `rhine-lab` 服务用户，使其能够读取项目。核对 Node 可执行文件路径；示例使用 `/usr/local/bin/node`。
3. 安装 systemd 单元，执行 `systemctl daemon-reload` 并启用服务。示例仅监听 `127.0.0.1:4199`。
4. 将 Nginx 示例中的 `example.com` 换成自己的域名，安装为站点配置；执行 `nginx -t` 后再重载。
5. 为自己的域名配置 DNS、HTTPS 和续期。不要用本仓库的 HTTP 示例覆盖已经配置好的证书与跳转。只按需要开放公网 80/443，Node 的 4199 端口保持内部访问。

检查首页、`/work/daybreak` 等深链接、十四幅展品、音乐与 `/ws`。证书续期需要单独验证。域名合规要求与云平台账户流程由部署者按实际环境办理；本仓库不记录任何个人备案或账户信息。

## 更新到 RGEOM 版本

线上如果还停留在旧构建（`.rgeom` 返回 404、几何仍是原始 JSON），按下面两种方式之一更新。
两者都不在服务器上编译 Rust。

### 从 CI 产物更新（推荐）

编译只发生在 GitHub Actions。`Rust service` 每次跑绿都会把 `rhine-encode` 上传成产物，保留 14 天。

```bash
# 服务器上，需要先装 gh 并 gh auth login
./deploy/fetch-and-deploy.sh aarch64 /opt/rhine-lab   # ARM 机器
./deploy/fetch-and-deploy.sh x86_64  /opt/rhine-lab   # x86_64 机器
```

它会拉最新一次成功的运行、取出对应架构的产物，然后交给 `deploy-rgeom.sh`。

### 手动指定二进制

```bash
# 从 Actions 页面下载 rhine-server-x86_64 或 rhine-server-aarch64-musl，解压后：
sudo ./deploy/deploy-rgeom.sh ./rhine-server-aarch64-musl /opt/rhine-lab
```

### 脚本做了什么

`deploy/deploy-rgeom.sh` 按顺序做这几件事，任何一步失败都会停下并说明原因：

1. 校验运行目录确实是项目（有 `package.json` 和 `scripts/build.mjs`）
2. 把 `rhine-encode` 装到 `<目录>/bin/`，核对架构与主机一致，并实际执行一次
3. 用 `RHINE_ENCODE_BIN` 指向新二进制后跑 `npm run build`
4. 确认 `public/` 下真的产出了 `.rgeom`，打印 `monogram-home.rgeom` 的大小
5. 重启 systemd 服务，轮询端口直到真正响应（不是固定 sleep）
6. 打印三项验收：首页、`.rgeom` 无压缩、`.rgeom` brotli

第 3 步是关键：`build-geom.mjs` 优先读 `RHINE_ENCODE_BIN`，找不到才回落到
`rust/target/release/rhine-encode`。所以服务器上不需要 Rust 工具链。

如果更新前 `.rgeom` 是 404，更新后应该变成 200，且 brotli 那一行的字节数明显小于无压缩那行。

## Render 模板

连接仓库并使用根目录的 `render.yaml`。构建命令为 `npm ci --include=dev && npm run build`，启动命令为 `npm start`。模板声明 `plan: free`，实际可用性、费用和限额以创建时的平台页面为准；该模板不构成已部署或国内可达的保证。
