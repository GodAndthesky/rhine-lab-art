#!/usr/bin/env bash
# 从 GitHub Actions 拉最新一次成功的 rhine-encode，交给 deploy-rgeom.sh 安装。
#
# 这样服务器上不需要登录、不需要 git、也不需要 cargo——编译只发生在 CI。
#
#   用法：./deploy/fetch-and-deploy.sh [x86_64|aarch64] [安装目录]
#
# 需要 gh（GitHub CLI）并且已登录，或者设置 GH_TOKEN 环境变量。
set -euo pipefail

ARCH="${1:-$(uname -m)}"
APP_DIR="${2:-/opt/rhine-lab}"
REPO="${RHINE_REPO:-GodAndthesky/rhine-lab-art}"
WORKFLOW="${RHINE_WORKFLOW:-rust.yml}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

die() { echo "错误：$*" >&2; exit 1; }

case "$ARCH" in
  x86_64|amd64)   ARTIFACT=rhine-server-x86_64 ;;
  aarch64|arm64)  ARTIFACT=rhine-server-aarch64-musl ;;
  *) die "不认识架构 $ARCH，手动指定 x86_64 或 aarch64。" ;;
esac

command -v gh >/dev/null 2>&1 || die "需要 gh。装好后 gh auth login，或设置 GH_TOKEN。"
gh auth status >/dev/null 2>&1 || [ -n "${GH_TOKEN:-}" ] || die "gh 未登录。跑 gh auth login，或 export GH_TOKEN=..."

echo "仓库：$REPO"
echo "工作流：$WORKFLOW"
echo "产物：$ARTIFACT"

# 只取「成功的 push 运行」，避免拿到 PR 或失败运行里的半成品
RUN_ID="$(gh run list --repo "$REPO" --workflow "$WORKFLOW" --branch main \
  --status success --limit 1 --json databaseId -q '.[0].databaseId' 2>/dev/null || true)"
[ -n "$RUN_ID" ] || die "找不到成功的运行。先确认 $WORKFLOW 在 main 上跑绿了。"

echo "运行：https://github.com/$REPO/actions/runs/$RUN_ID"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

echo "下载中…"
gh run download "$RUN_ID" --repo "$REPO" --name "$ARTIFACT" --dir "$WORK" \
  || die "下载失败。该运行可能已过期（产物保留 14 天），或这次运行没产出 $ARTIFACT。"

ls -l "$WORK"

echo
echo "交给安装脚本："
exec "$HERE/deploy-rgeom.sh" "$WORK" "$APP_DIR"
