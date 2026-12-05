// RGEOM 接线的真实浏览器验证：起站点 → 打开首页 → 走完六个场景 → 统计命中。
//
// 为什么要额外「主动加载」：这个站点除 monogram-home 外，其余场景几何全是
// draco 压缩的 .bin（rgeomEligible 会正确排除它们，不算 miss），而 monogram-tree /
// monogram-particles 挂在下拉树里 visible:false。So 只靠滚动，hits 会停在 1，
// 无法证明二进制链路在更多几何上成立。这里在场景遍历之后，用站点自己的
// GeomThread.loadGeometry 去加载 every 纯 JSON 几何（也就是 rgeomEligible 认可的那批），
// 这正是生产环境里这些几何被请求时走的同一条代码路径。
//
// 与 npm test 互补：这里只关心几何链路，跑得快，可以在软渲染环境里反复跑。
import { spawn } from 'node:child_process';
import fs from 'node:fs/promises';
import path from 'node:path';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium, pageInitScript, bootTimeout } from './browser.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const output = path.join(root, '.artifacts');
await fs.mkdir(output, { recursive: true });

// 目标命中数：首页 1 个 + 主动加载其余纯 JSON 几何。
const MIN_HITS = Number(process.env.RHINE_RGEOM_MIN_HITS || 5);
const SCENE_SETTLE = Number(process.env.RHINE_RGEOM_SETTLE || 4000);
const FINAL_SETTLE = Number(process.env.RHINE_RGEOM_FINAL_SETTLE || 8000);

// 与 verify.mjs 完全一致的分段；fraction 是各 view 内部的滚动比例。
const SCENES = [
  ['home-mid', 'Home', .65],
  ['home-about-transition', 'Home', .97],
  ['about', 'About', .5],
  ['work', 'Work', .35],
  ['tree', 'TreeScene', .5],
  ['lab', 'CleanRoom', .5],
  ['footer', 'Footer', .62]
];

// 默认验证 Node 版服务端；设 RHINE_SERVER=rust 时换成 Rust 二进制，
// 这样压缩协商、Range、ETag 这些只有 Rust 侧才有的行为也能被验到。
const useRust = process.env.RHINE_SERVER === 'rust';
const rustBinary = path.join(root, 'rust/target/release/rhine-server');

async function startServer() {
  if (useRust) {
    const { existsSync } = await import('node:fs');
    if (!existsSync(rustBinary)) {
      throw new Error(`未找到 Rust 服务端 ${rustBinary}；先运行 cd rust && cargo build --release -p rhine-server`);
    }
    const server = spawn(rustBinary, [], {
      cwd: root,
      env: { ...process.env, PORT: '0', HOST: '127.0.0.1', RHINE_ROOT: path.join(root, 'public') },
      // stderr 必须是 pipe：下面两个流都要挂 onData。写 'inherit' 会让
      // server.stderr 变成 null，`.on` 直接抛 TypeError，整个脚本在断言之前就死掉——
      // 而这种崩溃看起来像「检查失败」，实际上一条断言都没跑过。
      stdio: ['ignore', 'pipe', 'pipe']
    });
    const url = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('服务器启动超时')), 15000);
      let buffer = '';
      const onData = chunk => {
        buffer += chunk.toString();
        const found = buffer.match(/http:\/\/localhost:(\d+)/) || buffer.match(/127\.0\.0\.1:(\d+)/);
        if (found) { clearTimeout(timer); resolve(`http://127.0.0.1:${found[1]}`); }
      };
      server.stdout.on('data', onData);
      server.stderr.on('data', onData);
      server.once('error', error => { clearTimeout(timer); reject(error); });
      server.once('exit', code => { clearTimeout(timer); reject(new Error(`服务器提前退出：${code}`)); });
    });
    return { server, url };
  }
  const server = spawn(process.execPath, ['scripts/server.mjs'], { cwd: root, env: { ...process.env, PORT: '0' }, stdio: ['ignore', 'pipe', 'inherit'] });
  const url = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('服务器启动超时')), 15000);
    let buffer = '';
    server.stdout.on('data', chunk => {
      buffer += chunk.toString();
      const found = buffer.match(/http:\/\/localhost:(\d+)/);
      if (found) { clearTimeout(timer); resolve(found[0]); }
    });
    server.once('error', error => { clearTimeout(timer); reject(error); });
    server.once('exit', code => { clearTimeout(timer); reject(new Error(`服务器提前退出：${code}`)); });
  });
  return { server, url };
}

async function stopServer(server) {
  if (!server || server.exitCode !== null || server.signalCode !== null) return;
  const exited = new Promise(resolve => server.once('exit', resolve));
  server.kill('SIGTERM');
  await exited;
}

// 站点加载几何时统一写 assets/geometry/ 前缀、缺扩展名补 .json，
// 所以这里传相对文件名即可（与 UIL 里 src 的写法一致）。
const EXTRA_GEOMETRIES = [
  'daily/monogram-tree.json',
  'daily/monogram-particles.json',
  'home/logo.json',
  'jellyfish/bulb3.json',
  'logo_animation/A_logorest.json',
  'logo_animation/ring_logorest.json'
];

const { server, url } = await startServer();
const browser = await chromium.launch({ headless: true, args: ['--autoplay-policy=no-user-gesture-required'] });
const rgeomRequests = new Map();
const failedRequests = [];
const fallbackWarnings = [];
const sceneSamples = [];
const extraResults = [];
let report;
try {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  const page = await context.newPage();
  if (pageInitScript) await page.addInitScript(pageInitScript);
  page.on('response', response => {
    const target = response.url();
    if (!target.endsWith('.rgeom')) return;
    const key = target.replace(url, '');
    const entry = rgeomRequests.get(key) || { url: key, statuses: [], count: 0, bytes: 0 };
    entry.count += 1;
    entry.statuses.push(response.status());
    const length = Number(response.headers()['content-length'] || 0);
    if (length) entry.bytes = Math.max(entry.bytes, length);
    rgeomRequests.set(key, entry);
    if (!response.ok()) failedRequests.push({ url: key, status: response.status() });
  });
  page.on('requestfailed', request => failedRequests.push({ url: request.url().replace(url, ''), error: request.failure()?.errorText }));
  page.on('console', message => {
    const text = message.text();
    if (/RGEOM (fallback|magic|bad|unsupported|missing|entry)/i.test(text)) fallbackWarnings.push(text);
  });
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));

  const sample = async label => {
    const state = await page.evaluate(() => ({ ...(window.__RHINE_RGEOM__ || {}) }));
    sceneSamples.push({ scene: label, ...state });
    return state;
  };

  await page.goto(url, { waitUntil: 'domcontentloaded' });
  // 软渲染下启动可能要好几分钟，按时打点，卡住时能看出卡在哪一步。
  const bootStarted = Date.now();
  const bootDeadline = bootStarted + bootTimeout;
  let lastLog = 0;
  while (true) {
    const state = await page.evaluate(() => ({
      unsupported: location.pathname.endsWith('/unsupported.html'),
      appState: !!window.AppState,
      visibleV: window.AppState ? AppState.get('ViewController/visibleV') : null,
      fx: window.AppState ? !!AppState.get('FXScroll/initialized') : null
    })).catch(() => null);
    if (state?.unsupported) break;
    if (state?.appState && state.visibleV > .99 && state.fx) break;
    if (Date.now() > bootDeadline) {
      throw new Error(`站点启动 ${((Date.now() - bootStarted) / 1000).toFixed(0)}s 仍未完成：${JSON.stringify(state)}`);
    }
    if (Date.now() - lastLog > 30000) {
      lastLog = Date.now();
      console.log(`启动中 ${((Date.now() - bootStarted) / 1000).toFixed(0)}s：visibleV ${state?.visibleV} / FXScroll ${state?.fx}`);
    }
    await page.waitForTimeout(2000);
  }
  assert.ok(!page.url().endsWith('/unsupported.html'), '当前浏览器被原站 GPU 检测拒绝');

  await page.waitForTimeout(Number(process.env.RHINE_RGEOM_HOME_SETTLE || 8000));
  const home = await sample('home');
  console.log(`home：hits ${home.hits} / misses ${home.misses}`);

  try {
    await page.locator('a[aria-label="Archive"]').focus();
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => AppState.get('Router/state') === 'work', null, { timeout: 15000 });
  } catch (error) {
    console.log(`（Archive 导航未完成，继续按 view 名滚动：${error.message.split('\n')[0]}）`);
  }

  for (const [label, scene, fraction] of SCENES) {
    const moved = await page.evaluate(({ scene, fraction }) => {
      const scroll = AppState.get('ViewController/scroll');
      const view = scroll.views.find(v => v.fragName === scene);
      if (!view) return false;
      scroll.scrollTo(view.start + (view.end - view.start) * fraction, 0);
      return true;
    }, { scene, fraction });
    if (!moved) { console.log(`${label}：视图 ${scene} 不存在，跳过`); continue; }
    await page.waitForTimeout(SCENE_SETTLE);
    const state = await sample(label);
    console.log(`${label}（${scene} ${fraction}）：hits ${state.hits} / misses ${state.misses} / .rgeom ${rgeomRequests.size} 个`);
  }

  // 场景推进不会触发剩下的纯 JSON 几何（其余场景几何都是 draco .bin），
  // 所以用站点自己的 GeomThread.loadGeometry 把这批几何真正加载一次。
  console.log('\n主动加载纯 JSON 几何（走站点自己的 loadGeometry 分支）：');
  for (const geometry of EXTRA_GEOMETRIES) {
    const before = { ...(await page.evaluate(() => ({ ...(window.__RHINE_RGEOM__ || {}) }))) };
    const outcome = await page.evaluate(async file => {
      try {
        const geometry = await GeomThread.loadGeometry(file);
        return {
          ok: !!geometry && !!geometry.attributes?.position,
          vertices: geometry?.attributes?.position?.count ?? null,
          index: geometry?.index?.count ?? null,
          hasBounds: !!geometry?.boundingSphere,
          src: geometry?._src || null
        };
      } catch (error) {
        return { ok: false, error: error?.message || String(error) };
      }
    }, geometry);
    await page.waitForTimeout(1200);
    const after = await page.evaluate(() => ({ ...(window.__RHINE_RGEOM__ || {}) }));
    const delta = { hits: after.hits - before.hits, misses: after.misses - before.misses };
    extraResults.push({ geometry, ...outcome, delta, total: { hits: after.hits, misses: after.misses } });
    console.log(`  ${geometry.padEnd(34)} ok=${outcome.ok} 顶点=${outcome.vertices} Δhits=${delta.hits} Δmisses=${delta.misses}${outcome.error ? ` 错误：${outcome.error}` : ''}`);
  }

  await page.waitForTimeout(FINAL_SETTLE);
  report = await page.evaluate(() => ({ ...(window.__RHINE_RGEOM__ || {}) }));
  assert.equal(errors.length, 0, `页面报错：${errors.join(' | ')}`);
  assert.ok(report.enabled, 'window.__RHINE_RGEOM__ 未初始化，二进制分支没有接线');
  assert.ok(report.hits >= MIN_HITS, `RGEOM 命中只有 ${report.hits}，目标至少 ${MIN_HITS}`);
  assert.equal(report.misses, 0, `出现了 RGEOM 回落，说明二进制链路有失败：${JSON.stringify({ report, fallbackWarnings })}`);
  const served = [...rgeomRequests.values()].filter(entry => entry.statuses.includes(200));
  assert.ok(served.length > 0, `没有观察到 .rgeom 200 响应：${JSON.stringify([...rgeomRequests.values()])}`);
  // 主动加载的每个几何都必须真的解析出了顶点，否则「命中」只是计数器骗人。
  const broken = extraResults.filter(entry => !entry.ok || !entry.vertices);
  assert.equal(broken.length, 0, `这些几何没有解析出顶点：${JSON.stringify(broken)}`);
  report.requests = [...rgeomRequests.values()];
  report.scenes = sceneSamples;
  report.extra = extraResults;
  report.fallbackWarnings = fallbackWarnings;
  report.failed = failedRequests;
} finally {
  await browser.close().catch(() => {});
  await stopServer(server);
}

await fs.writeFile(path.join(output, 'rgeom-verification.json'), JSON.stringify(report, null, 2));
console.log(`\n__RHINE_RGEOM__：hits ${report.hits} / misses ${report.misses} / enabled ${report.enabled}`);
console.log(`场景采样：${report.scenes.map(s => `${s.scene}=${s.hits}`).join(' → ')}`);
const requests = [...report.requests].sort((a, b) => a.url.localeCompare(b.url));
console.log(`\n.rgeom 共 ${requests.length} 个不同 URL：`);
for (const request of requests) console.log(`  ${request.statuses.join(',')} ×${request.count} ${(request.bytes / 1048576).toFixed(2)}MB ${request.url}`);
if (report.fallbackWarnings.length) {
  console.log(`\nRGEOM 回落告警 ${report.fallbackWarnings.length} 条：`);
  for (const warning of report.fallbackWarnings.slice(0, 20)) console.log(`  ${warning}`);
}
if (report.failed.length) {
  console.log(`\n其它非 2xx 请求 ${report.failed.length} 个（仅提示，不影响几何断言）：`);
  for (const request of report.failed.slice(0, 8)) console.log(`  ${request.status || 'FAILED'} ${request.url}`);
}
console.log(`\n通过：${report.hits} 个几何走了 RGEOM 二进制路径（首页 1 + 主动加载 ${report.extra.length}），misses 为 0。`);
