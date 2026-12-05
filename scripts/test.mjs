// 自行启动随机端口，执行真实入口检查，结束后关闭本次服务器。
import { spawn } from 'node:child_process';
import fs from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
await fs.mkdir(path.join(root, '.artifacts'), { recursive: true });
async function run(file, env = {}) {
  await new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [file], { cwd: root, env: { ...process.env, ...env }, stdio: 'inherit' });
    child.on('error', reject);
    child.on('exit', (code, signal) => code === 0 ? resolve() : reject(new Error(`${file} 失败：${code ?? signal}`)));
  });
}
await run('scripts/build.mjs');

// 服务器实现可切换：RHINE_SERVER=rust 用 Rust 二进制，否则用 Node 版。
// Rust 服务是性能改写目标，两条实现共享同一套协议检查，切过去必须仍然全绿。
const serverCommand = process.env.RHINE_SERVER === 'rust'
  ? [path.join(root, 'rust/target/release/rhine-server'), []]
  : [process.execPath, ['scripts/server.mjs']];
if (process.env.RHINE_SERVER === 'rust') {
  // 二进制不存在时给出可执行的提示，而不是让它以 ENOENT 失败得莫名其妙。
  try { await fs.access(serverCommand[0]); }
  catch { throw new Error(`未找到 Rust 服务 ${serverCommand[0]}；先运行 cd rust && cargo build --release -p rhine-server`); }
}
const server = spawn(serverCommand[0], serverCommand[1], { cwd: root, env: { ...process.env, PORT: '0', HOST: '127.0.0.1' }, stdio: ['ignore', 'pipe', 'inherit'] });
try {
  const url = await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error('服务器启动超时')), 15000);
    let output = '';
    server.stdout.on('data', chunk => {
      output += chunk.toString();
      const found = output.match(/http:\/\/localhost:(\d+)/);
      if (found) { clearTimeout(timeout); resolve(found[0]); }
    });
    server.once('error', error => { clearTimeout(timeout); reject(error); });
    server.once('exit', code => { clearTimeout(timeout); reject(new Error(`服务器提前退出：${code}`)); });
  });
  const env = { PREVIEW_URL: url };
  await run('scripts/check.mjs', env);
  await run('scripts/verify.mjs', env);
  await run('scripts/verify-media.mjs', env);
  if (process.env.RHINE_SERVER === 'rust') {
    // 同一批请求在 Rust 与 Node 两个后端上逐字段对照。
    await run('scripts/verify-rust-server.mjs', { ...env, RUST_URL: url });
    // 真实浏览器里走一遍二进制几何路径。这个脚本原先没有任何入口调用，
    // 且默认起的是 Node 服务端（没有 .rgeom 特判），等于一直没验到东西。
    await run('scripts/verify-rgeom.mjs', { ...env, RHINE_SERVER: 'rust' });
  }
  console.log('通过：独立构建、服务协议、桌面/手机交互及当前卡片媒体检查。');
} finally {
  if (server.exitCode === null && server.signalCode === null) {
    const exited = new Promise(resolve => server.once('exit', resolve));
    server.kill('SIGTERM');
    await exited;
  }
}
