#!/usr/bin/env bash
# 把 RGEOM 版本部署到已经跑着 Node 服务的机器上。
#
# 设计前提：编译只发生在 GitHub Actions，服务器只负责「装二进制 + 重新构建 + 重启」。
# 所以这里不调用 cargo，只下载 CI 产出的 rhine-encode。
#
#   用法：sudo ./deploy/deploy-rgeom.sh <artifact-zip> [安装目录]
#
# 不带参数直接跑，会提示你先从 Actions 页面下载产物。
set -euo pipefail

APP_DIR="${2:-/opt/rhine-lab}"
SERVICE="${RHINE_SERVICE:-rhine-lab}"

die() { echo "错误：$*" >&2; exit 1; }
say() { printf '\n== %s\n' "$*"; }

# --- 用法要最先能打出来 ---------------------------------------------------
# 参数检查必须排在目录检查之前：否则在「还没上过线的机器」上，
# 用户想看用法却先被 "找不到 /opt/rhine-lab" 挡回去，等于没法自助。
if [ "${1:-}" = "" ]; then
  cat >&2 <<'USAGE'
缺少产物包。二选一：

  A. 用 CI 产物（推荐，符合「编译只在 Actions 做」）
     打开 https://github.com/GodAndthesky/rhine-lab-art/actions
     选最新一次成功的 "Rust service"，在 Artifacts 里下载
     rhine-server-x86_64（x86_64 机器）或 rhine-server-aarch64-musl（ARM 机器），
     解压后把 rhine-encode 连同路径一起传上来，然后：
         sudo ./deploy/deploy-rgeom.sh ./rhine-server-x86_64.zip

  B. 服务器上已有编译好的二进制
         sudo ./deploy/deploy-rgeom.sh ./rhine-encode
USAGE
  exit 2
fi

SRC="$1"
[ -e "$SRC" ] || die "找不到 $SRC"

# --- 前置检查 -------------------------------------------------------------
[ "$(id -u)" -eq 0 ] || die "需要 root（要重启 systemd 服务、写 $APP_DIR）。用 sudo 重跑。"
[ -d "$APP_DIR" ] || die "找不到 $APP_DIR；先确认服务实际运行目录（systemctl cat $SERVICE | grep WorkingDirectory）。"
[ -f "$APP_DIR/package.json" ] || die "$APP_DIR 里没有 package.json，目录可能不对。"
[ -f "$APP_DIR/scripts/build.mjs" ] || die "$APP_DIR 里没有 scripts/build.mjs，目录可能不对。"

# --- 安放编码器 -----------------------------------------------------------
say "准备 rhine-encode"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

if [ -d "$SRC" ]; then
  # fetch-and-deploy.sh 下载下来的是一个目录，就地查找即可。
  # 用 -d 判断而不是匹配结尾斜杠：传进来的路径通常没有尾部斜杠。
  rm -rf "$WORK"; WORK="$SRC"; trap - EXIT
else
  case "$SRC" in
    *.zip) unzip -q "$SRC" -d "$WORK" ;;
    *)     cp "$SRC" "$WORK/" ;;
  esac
fi

# CI 产物解压后是 rhine-encode / rhine-server 两个文件，直接找即可
BIN="$(find "$WORK" -type f -name rhine-encode -perm -u+x | head -1)"
[ -n "$BIN" ] || BIN="$(find "$WORK" -type f -name rhine-encode | head -1)"
[ -n "$BIN" ] || die "$SRC 里没有 rhine-encode。确认下载的是 rhine-server-* 这个 artifact。"
chmod +x "$BIN"

install -m 0755 "$BIN" "$APP_DIR/bin/rhine-encode" 2>/dev/null || {
  mkdir -p "$APP_DIR/bin"
  install -m 0755 "$BIN" "$APP_DIR/bin/rhine-encode"
}
echo "已安装：$APP_DIR/bin/rhine-encode"

# 架构核验：装错架构的二进制会在 npm run build 时才炸，报错很难懂
FILE_OUT="$(file -b "$APP_DIR/bin/rhine-encode" 2>/dev/null || echo '')"
echo "架构：$FILE_OUT"
case "$FILE_OUT" in
  *x86-64*)   WANT=x86_64 ;;
  *aarch64*|*ARM*) WANT=arm64 ;;
  *)          WANT=unknown ;;
esac
HAVE="$(uname -m)"
case "$HAVE" in
  x86_64|amd64) HAVE=x86_64 ;;
  aarch64|arm64) HAVE=arm64 ;;
esac
if [ "$WANT" != unknown ] && [ "$WANT" != "$HAVE" ]; then
  die "产物架构 $WANT 与主机 $HAVE 不符。换另一个 artifact 重试。"
fi
# file 认不出来时不能默认放行：那可能是壳脚本或损坏文件，
# 放过去只会在几分钟后的构建里炸成一条看不懂的错。
if [ "$WANT" = unknown ]; then
  echo "警告：认不出 $APP_DIR/bin/rhine-encode 的架构（file 输出：$FILE_OUT）" >&2
  echo "      确认它是 CI 产出的 ELF 二进制，而不是解压出来的脚本或占位文件。" >&2
fi

# 实际能不能跑，比 file 的判断更可信
"$APP_DIR/bin/rhine-encode" --help >/dev/null 2>&1 \
  || die "rhine-encode 无法执行（缺 glibc 或架构不符）。ARM 机器请用 aarch64-musl 那个产物。"

# --- 重新构建 -------------------------------------------------------------
say "重新构建站点（RHINE_ENCODE_BIN 指向新二进制）"
cd "$APP_DIR"
[ -d node_modules ] || die "$APP_DIR 没有 node_modules；先跑 npm ci。"
RHINE_ENCODE_BIN="$APP_DIR/bin/rhine-encode" npm run build

# --- 确认真的产出了 -------------------------------------------------------
say "核验构建产物"
COUNT="$(find "$APP_DIR/public" -name '*.rgeom' | wc -l | tr -d ' ')"
echo ".rgeom 文件数：$COUNT"
[ "$COUNT" -gt 0 ] || die "构建完成但没有产出任何 .rgeom。看上面 build 日志里 RGEOM 那几行。"
if [ -e "$APP_DIR/public/assets/geometry/daily/monogram-home.rgeom" ]; then
  echo "monogram-home.rgeom：$(stat -c %s "$APP_DIR/public/assets/geometry/daily/monogram-home.rgeom") 字节"
fi

# --- 重启并验收 -----------------------------------------------------------
say "重启 $SERVICE"
systemctl restart "$SERVICE"

# 等端口真正开始服务，而不是 sleep 死等
PORT="$(systemctl show -p Environment --value "$SERVICE" 2>/dev/null | tr ' ' '\n' | sed -n 's/^PORT=//p' | head -1)"
PORT="${PORT:-4199}"
for i in $(seq 1 40); do
  if curl -fsS "http://127.0.0.1:$PORT/" -o /dev/null 2>/dev/null; then break; fi
  sleep 0.5
  [ "$i" = 40 ] && die "服务重启后 40 次探测都没起来。用 journalctl -u $SERVICE -n 50 看日志。"
done

say "验收"
curl -sS -o /dev/null -w '首页                 HTTP %{http_code}\n' "http://127.0.0.1:$PORT/"
curl -sS -o /dev/null -w '.rgeom（无压缩）      HTTP %{http_code}  %{size_download}B\n' \
  -H 'Accept-Encoding: identity' "http://127.0.0.1:$PORT/assets/geometry/daily/monogram-home.rgeom"
curl -sS -o /dev/null -w '.rgeom（brotli）      HTTP %{http_code}  %{size_download}B\n' \
  -H 'Accept-Encoding: br' "http://127.0.0.1:$PORT/assets/geometry/daily/monogram-home.rgeom"

echo
echo "完成。再确认一下这几个数字："
echo "  - .rgeom 那两个请求都应该是 200；brotli 那一行明显更小"
echo "  - 打开站点，控制台执行 window.__RHINE_RGEOM__，应看到 enabled: true、misses: 0"
