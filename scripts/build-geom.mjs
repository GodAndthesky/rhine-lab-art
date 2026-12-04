// 几何二进制容器：调用 Rust 的 rhine-encode，把 public/assets/geometry 下的每个
// .json 生成为同目录同名的 .rgeom（浏览器拿到 ArrayBuffer 后零解析建视图）。
//
// 这个步骤是纯增量优化：没有 Rust 工具链、或 rhine-encode 还没编译出来时，
// 打印一行提示后正常退出，绝不让 npm run build 失败（CI 与其他机器仍然用 JSON 几何）。
// RHINE_NO_RGEOM=1 可显式关闭这一步。
import { execFile } from 'node:child_process';
import fs from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { promisify } from 'node:util';

const run = promisify(execFile);
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

export const geometryDir = path.join(root, 'public/assets/geometry');
export const manifestPath = path.join(root, '.artifacts/rgeom-manifest.json');

const MB = 1048576;
const toMB = bytes => (bytes / MB).toFixed(1);
const ratio = (part, whole) => (whole > 0 ? `${((part / whole) * 100).toFixed(1)}%` : '0.0%');

/** 递归收集目录下的 .json 与 .rgeom。 */
async function walk(dir, extension, out = []) {
  let entries;
  try { entries = await fs.readdir(dir, { withFileTypes: true }); } catch { return out; }
  for (const entry of entries) {
    const target = path.join(dir, entry.name);
    if (entry.isDirectory()) await walk(target, extension, out);
    else if (entry.name.endsWith(extension)) out.push(target);
  }
  return out;
}

/**
 * 生成全部 .rgeom 并打印体积账本。
 * @param {{ binary?: string }} [options]
 * @returns {Promise<{status: 'disabled'|'missing-binary'|'skipped'|'built', files?: number, jsonBytes?: number, rgeomBytes?: number, gzipBytes?: number, brotliBytes?: number}>}
 */
export async function buildGeom(options = {}) {
  if (process.env.RHINE_NO_RGEOM === '1') {
    console.log('RGEOM：RHINE_NO_RGEOM=1，跳过几何二进制生成（站点继续使用 JSON 几何）。');
    return { status: 'disabled' };
  }
  const binary = options.binary || process.env.RHINE_ENCODE_BIN || path.join(root, 'rust/target/release/rhine-encode');
  try {
    await fs.access(binary, (await import('node:fs')).constants.X_OK);
  } catch {
    console.log(`RGEOM：未找到 rhine-encode（${path.relative(root, binary)}），跳过 RGEOM 生成；`);
    console.log('RGEOM：站点继续使用原始 JSON 几何，构建不受影响。直接请求 .rgeom 会 404 并自动回落到 JSON。');
    return { status: 'missing-binary' };
  }

  const sourceCount = (await walk(geometryDir, '.json')).length;
  if (!sourceCount) {
    console.log('RGEOM：public/assets/geometry 下没有 .json，跳过。');
    return { status: 'skipped' };
  }

  await fs.mkdir(path.dirname(manifestPath), { recursive: true });
  let stdout = '';
  let stderr = '';
  let exitCode = 0;
  try {
    const result = await run(binary, ['--dir', geometryDir, '--manifest', manifestPath], {
      cwd: root,
      maxBuffer: 64 * 1024 * 1024,
      timeout: 10 * 60 * 1000
    });
    stdout = result.stdout;
    stderr = result.stderr;
  } catch (error) {
    stdout = error.stdout || '';
    stderr = error.stderr || '';
    exitCode = error.code ?? 1;
  }
  if (stdout.trim()) console.log(stdout.trim());
  if (exitCode === 1) console.log('RGEOM：rhine-encode 参数错误，跳过本次汇总（构建继续）。');
  else if (exitCode === 2) {
    // 顶层数组的 spline 曲线不是顶点几何，编码器会跳过它们；其余文件失败才需要留意。
    console.log('RGEOM：部分源文件不是顶点数组几何（如 spline 曲线），已跳过，不影响构建。');
  } else if (exitCode !== 0) console.log(`RGEOM：rhine-encode 退出码 ${exitCode}，构建继续。`);
  if (stderr.trim() && exitCode !== 0) console.log(stderr.trim().split('\n').slice(0, 5).join('\n'));

  let manifest;
  try {
    manifest = JSON.parse(await fs.readFile(manifestPath, 'utf8'));
  } catch {
    console.log('RGEOM：没有读到账本，跳过汇总。');
    return { status: 'skipped' };
  }
  const files = manifest.files || [];
  if (!files.length) {
    console.log('RGEOM：本次没有生成任何 .rgeom。');
    return { status: 'skipped' };
  }
  const jsonBytes = files.reduce((total, file) => total + file.json_bytes, 0);
  const rgeomBytes = files.reduce((total, file) => total + file.rgeom_bytes, 0);
  const gzipBytes = files.reduce((total, file) => total + file.gzip_bytes, 0);
  const brotliBytes = files.reduce((total, file) => total + file.brotli_bytes, 0);
  const missing = sourceCount - files.length;
  console.log(`RGEOM：${files.length}/${sourceCount} 个几何文件，JSON ${toMB(jsonBytes)} MB → RGEOM ${toMB(rgeomBytes)} MB`
    + `（${ratio(rgeomBytes, jsonBytes)}）→ gzip ${toMB(gzipBytes)} MB（${ratio(gzipBytes, jsonBytes)}）`
    + ` / brotli ${toMB(brotliBytes)} MB（${ratio(brotliBytes, jsonBytes)}）`
    + (missing > 0 ? `；跳过 ${missing} 个非几何源。` : '。'));
  return { status: 'built', files: files.length, jsonBytes, rgeomBytes, gzipBytes, brotliBytes };
}

if (import.meta.url === pathToFileURL(process.argv[1] || '').href) await buildGeom();
