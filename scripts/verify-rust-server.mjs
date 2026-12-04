// Rust 服务与 Node 服务的行为对照：同一批请求打到两个后端，逐字段比较。
//
// 用法：`node scripts/verify-rust-server.mjs`
// 环境变量：RUST_URL（必填）、NODE_URL（可选，缺省时自动起一个 Node 服务）。
//
// 比较的是「外部可观察行为」：状态码、关键响应头、响应体语义。
// 连接级细节（Date、Keep-Alive、chunked 分块边界）不参与比较。

import { spawn } from 'node:child_process';
import path from 'node:path';
import fs from 'node:fs/promises';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const rustUrl = process.env.RUST_URL;
if (!rustUrl) {
  console.error('缺少 RUST_URL');
  process.exit(2);
}

const failures = [];
const checks = [];
function check(name, ok, detail) {
  checks.push({ name, ok, detail });
  if (!ok) failures.push({ name, detail });
  console.log(`${ok ? '✓' : '✗'} ${name}${ok ? '' : ` — ${detail}`}`);
}

async function startNode() {
  const child = spawn(process.execPath, ['scripts/server.mjs'], {
    cwd: root,
    env: { ...process.env, PORT: '0', HOST: '127.0.0.1' },
    stdio: ['ignore', 'pipe', 'inherit']
  });
  const url = await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error('Node 服务启动超时')), 15000);
    let output = '';
    child.stdout.on('data', chunk => {
      output += chunk.toString();
      const match = output.match(/http:\/\/localhost:(\d+)/);
      if (match) {
        clearTimeout(timeout);
        resolve(match[0].replace('localhost', '127.0.0.1'));
      }
    });
    child.once('error', reject);
    child.once('exit', code => reject(new Error(`Node 服务提前退出：${code}`)));
  });
  return { child, url };
}

/** 发一个请求并归一化成可比较的形状。 */
async function probe(base, pathname, init = {}) {
  const response = await fetch(base + pathname, { redirect: 'manual', ...init });
  const buffer = Buffer.from(await response.arrayBuffer());
  const headers = {};
  for (const key of ['content-type', 'content-range', 'accept-ranges', 'cache-control', 'vary', 'etag', 'content-encoding', 'content-length']) {
    const value = response.headers.get(key);
    if (value) headers[key] = value;
  }
  return { status: response.status, headers, length: buffer.length, body: buffer };
}

/** 比较两组探测结果；只比较双方都关心的字段。 */
function compare(name, rust, node, options = {}) {
  const problems = [];
  if (rust.status !== node.status) problems.push(`status ${rust.status} != ${node.status}`);
  if (rust.length !== node.length) problems.push(`length ${rust.length} != ${node.length}`);
  for (const [key, expected] of Object.entries(node.headers)) {
    if (options.ignoreHeaders?.includes(key)) continue;
    if (rust.headers[key] !== expected) problems.push(`${key}: ${rust.headers[key]} != ${expected}`);
  }
  if (options.sameBody && !rust.body.equals(node.body)) {
    problems.push(`响应体不一致：\n  rust=${rust.body.toString().slice(0, 200)}\n  node=${node.body.toString().slice(0, 200)}`);
  }
  check(name, problems.length === 0, problems.join('; '));
}

const nodeServer = process.env.NODE_URL ? null : await startNode();
const nodeUrl = process.env.NODE_URL || nodeServer.url;

try {
  console.log(`Rust: ${rustUrl}\nNode: ${nodeUrl}\n`);

  const staticPaths = [
    '/',
    '/work/origin',
    '/assets/boot/boot.js',
    '/assets/data/uil.1780406240914.json',
    '/__health'
  ];
  for (const pathname of staticPaths) {
    const [rust, node] = await Promise.all([probe(rustUrl, pathname), probe(nodeUrl, pathname)]);
    compare(`GET ${pathname}`, rust, node, { sameBody: true });
  }

  // 404 与 403 的 JSON 结构要与 Node 一致。
  const notFound = await Promise.all([probe(rustUrl, '/assets/missing.png'), probe(nodeUrl, '/assets/missing.png')]);
  compare('GET /assets/missing.png', notFound[0], notFound[1], { sameBody: true });
  check('404 响应体是 JSON', notFound[0].headers['content-type']?.includes('application/json'), notFound[0].headers['content-type']);

  const forbidden = await Promise.all([
    probe(rustUrl, '/%2e%2e%2f%2e%2e%2fetc/passwd'),
    probe(nodeUrl, '/%2e%2e%2f%2e%2e%2fetc/passwd')
  ]);
  compare('GET 路径穿越', forbidden[0], forbidden[1], { sameBody: true });

  // Range 三种形态。
  const rangeTarget = '/assets/geometry/home/jellyfish.bin';
  const reference = await probe(nodeUrl, rangeTarget, { method: 'HEAD' });
  for (const [label, header] of [
    ['bytes=0-63', 'bytes=0-63'],
    ['bytes=-5', 'bytes=-5'],
    ['bytes=999999999-', 'bytes=999999999-'],
    ['bytes=10-20', 'bytes=10-20']
  ]) {
    const [rust, node] = await Promise.all([
      probe(rustUrl, rangeTarget, { headers: { Range: header } }),
      probe(nodeUrl, rangeTarget, { headers: { Range: header } })
    ]);
    compare(`Range ${label}`, rust, node, { sameBody: true });
  }
  check('Range 目标可 HEAD', reference.status === 200, reference.status);

  // 站内搜索协议：同一条查询，两个后端必须给出同一个 slug。
  const queries = ['晨曦', 'origin', 'kristen', 'sky', 'dream', 'Belonging', 'a name', 'The Way Forward', 'muelsyse', 'xyzzy-nothing', ''];
  const post = async (base, action, data) => {
    const response = await fetch(`${base}/api/assistant/${action}`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(data)
    });
    return { status: response.status, body: await response.json() };
  };
  for (const base of [rustUrl, nodeUrl]) {
    const thread = await post(base, 'createThread', {});
    if (thread.status !== 200 || typeof thread.body.id !== 'string') {
      check(`createThread (${base === rustUrl ? 'rust' : 'node'})`, false, JSON.stringify(thread));
    }
  }
  for (const query of queries) {
    const results = [];
    for (const base of [rustUrl, nodeUrl]) {
      const thread = await post(base, 'createThread', {});
      await post(base, 'createMessage', { threadId: thread.body.id, content: query });
      const run = await post(base, 'createRun', { threadId: thread.body.id });
      const list = await post(base, 'listMessage', { threadId: thread.body.id });
      results.push({ slug: run.body.slug, text: list.body.text, status: run.status });
    }
    const [rust, node] = results;
    check(
      `搜索 "${query}"`,
      rust.slug === node.slug && rust.text === node.text,
      `rust=${JSON.stringify(rust)} node=${JSON.stringify(node)}`
    );
  }

  // 未知线程与超大请求体的错误语义。
  const unknown = await Promise.all([
    post(rustUrl, 'createRun', { threadId: 'does-not-exist' }),
    post(nodeUrl, 'createRun', { threadId: 'does-not-exist' })
  ]);
  check(
    '未知线程 404',
    unknown[0].status === unknown[1].status && unknown[0].body.error === unknown[1].body.error,
    JSON.stringify(unknown)
  );

  // 几何二进制路由：Node 服务没有，Rust 服务必须有，且内容能被 rhine-geom 解码。
  const rgeom = await probe(rustUrl, '/assets/geometry/home/jellyfish.rgeom');
  const magic = rgeom.body.subarray(0, 8).toString('latin1');
  check('GET .rgeom 返回 200', rgeom.status === 200, rgeom.status);
  check('RGEOM 魔数正确', magic === 'RGEOM2\r\n', JSON.stringify(magic));
  const version = rgeom.body.readUInt32LE(8);
  check('RGEOM 版本为 2', version === 2, version);
  const entryCount = rgeom.body.readUInt32LE(16);
  check('RGEOM 条目数合理', entryCount >= 2 && entryCount <= 16, entryCount);

  const compressed = await probe(rustUrl, '/assets/geometry/home/jellyfish.rgeom', { headers: { 'Accept-Encoding': 'br' } });
  check('br 协商返回 Content-Encoding', compressed.headers['content-encoding'] === 'br', compressed.headers['content-encoding']);
  // Node 的 fetch 会透明解压，arrayBuffer().byteLength 已经是解压后的大小，
  // 所以体积比较必须用响应头里的 Content-Length。
  const brWire = Number(compressed.headers['content-length']);
  const rawWire = Number(rgeom.headers['content-length']);
  check(
    'br 线上的字节数小于裸体',
    Number.isFinite(brWire) && Number.isFinite(rawWire) && brWire < rawWire,
    `br ${brWire} vs 裸体 ${rawWire}`
  );
  check('带 Vary: Accept-Encoding', compressed.headers.vary?.toLowerCase().includes('accept-encoding'), compressed.headers.vary);

  const etag = compressed.headers.etag;
  if (etag) {
    const revalidated = await probe(rustUrl, '/assets/geometry/home/jellyfish.rgeom', {
      headers: { 'Accept-Encoding': 'br', 'If-None-Match': etag }
    });
    check('If-None-Match 得到 304', revalidated.status === 304, revalidated.status);
  } else {
    check('RGEOM 带 ETag', false, '缺少 ETag');
  }

  // 所有几何 JSON 都应有对应 .rgeom，且体积明显更小。
  const geometryRoot = path.join(root, 'public/assets/geometry');
  const jsonFiles = [];
  async function walk(dir) {
    for (const entry of await fs.readdir(dir, { withFileTypes: true })) {
      const target = path.join(dir, entry.name);
      if (entry.isDirectory()) await walk(target);
      else if (entry.name.endsWith('.json')) jsonFiles.push(target);
    }
  }
  await walk(geometryRoot);
  // 顶层是数组的 JSON 是 spline 曲线 / logo 动画采样，不是 BufferGeometry，
  // 容器会显式拒绝（GeomError::NotGeometry），它们本就不该有 .rgeom。
  const vertexFiles = [];
  let nonVertex = 0;
  for (const file of jsonFiles) {
    const head = (await fs.readFile(file, 'utf8')).trimStart();
    if (head.startsWith('[')) nonVertex += 1;
    else vertexFiles.push(file);
  }
  let covered = 0;
  let sourceTotal = 0;
  let binaryTotal = 0;
  for (const file of vertexFiles) {
    try {
      const [source, binary] = await Promise.all([
        fs.stat(file),
        fs.stat(file.replace(/\.json$/, '.rgeom'))
      ]);
      covered += 1;
      sourceTotal += source.size;
      binaryTotal += binary.size;
    } catch {
      /* 缺文件的在下面统一报 */
    }
  }
  check(
    `BufferGeometry 全部有 .rgeom（${covered}/${vertexFiles.length}，另有 ${nonVertex} 个非几何 JSON）`,
    covered === vertexFiles.length,
    `${covered}/${vertexFiles.length}`
  );
  if (covered) {
    // 用总量加权而不是逐文件平均：小文件（几百 KB）的比值没有代表性，
    // 真实传输成本由最大的那几个资产决定。
    const weighted = binaryTotal / sourceTotal;
    check(
      `加权二进制体积比 < 35%（实测 ${(weighted * 100).toFixed(1)}%）`,
      weighted < 0.35,
      weighted
    );
  }

  await fs.mkdir(path.join(root, '.artifacts'), { recursive: true });
  await fs.writeFile(
    path.join(root, '.artifacts/rust-node-parity.json'),
    JSON.stringify({ date: new Date().toISOString(), rustUrl, nodeUrl, checks, passed: failures.length === 0 }, null, 2)
  );
} finally {
  if (nodeServer) {
    nodeServer.child.kill('SIGTERM');
    await new Promise(resolve => nodeServer.child.once('exit', resolve));
  }
}

if (failures.length) {
  console.error(`\n${failures.length} 项不一致：`);
  for (const failure of failures) console.error(`- ${failure.name}: ${failure.detail}`);
  process.exit(1);
}
console.log(`\n通过：${checks.length} 项行为对照与二进制路由检查。`);
