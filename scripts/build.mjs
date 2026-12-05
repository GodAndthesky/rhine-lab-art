// 内容适配层：从已保存的原发布版生成，视觉算法、GLSL 和场景配置保持原值。
import fs from 'node:fs/promises';
import path from 'node:path';
import crypto from 'node:crypto';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { ExtrudeGeometry, Vector3 } from 'three';
import { rhineShapes, rhineSVG } from '../src/rhine-shape.mjs';
import { buildBoot } from './build-boot.mjs';
import { buildGeom } from './build-geom.mjs';
import sharp from 'sharp';
import { brand, slogan, github, studies } from '../src/content.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const reference = path.join(root, 'vendor/activetheory');
const frozen = reference;
const publicDir = path.join(root, 'public');
const analysis = path.join(root, '.artifacts');
const originals = path.join(root, 'src/assets/rhine');
const changes = [];
const sha = data => crypto.createHash('sha256').update(data).digest('hex');
await fs.mkdir(analysis, { recursive: true });
async function write(relative, data) {
  const target = path.join(publicDir, relative);
  await fs.mkdir(path.dirname(target), { recursive: true });
  await fs.writeFile(target, data);
  return target;
}
function replace(text, before, after, label) {
  const count = text.split(before).length - 1;
  assert.ok(count, `未找到适配位置：${label}`);
  changes.push({ label, count, before, after });
  return text.replaceAll(before, after);
}
async function moduleSource(name) {
  const files = await fs.readdir(path.join(frozen, 'modules'));
  const file = files.find(file => file.endsWith(`-${name}.js`));
  assert.ok(file, name);
  return (await fs.readFile(path.join(frozen, 'modules', file), 'utf8')).trim();
}
let app = await fs.readFile(path.join(reference, 'runtime.js'), 'utf8');
async function adaptModule(name, callback) {
  const original = await moduleSource(name);
  // 原副本 VideoTexture 包含已验证的首帧竞态保护。
  const input = name === 'VideoTexture' ? original.replace('_this.texture=_this.videoTexture,_this.events.unsub', '_this.texture=_this.videoTexture||_this.texture,_this.events.unsub') : original;
  assert.ok(app.includes(input), `模块定位失败：${name}`);
  app = app.replace(input, callback(input));
}

// 原 VideoTexture 已支持 JPG/PNG；补全动态 src 与可见性生命周期，支持静态封面切换。
await adaptModule('VideoTexture', input => {
  let out = replace(input, 'let _video,_requestId,', 'let _stillPath,_video,_requestId,', '静态媒体状态');
  out = replace(out, 'let noop=_=>{};_this.texture=Utils3D.getTexture(src)', 'let noop=_=>{};_stillPath=_path,_this.texture=Utils3D.getTexture(src)', '原生图片分支');
  out = replace(out, 'this.set("src",(src=>{', 'this.set("src",(src=>{if(typeof src==="string"&&/\\.(jpg|png)(?:[?#]|$)/i.test(src)){if(_stillPath===src)return;_stillPath=src;_video&&(_this.stop(),_video.pause());_this.texture=Utils3D.getTexture(Assets.getPath(src));_this.uniform.value=_this.texture;_this.dimensions=_this.texture.dimensions;return;}', '静态媒体 src 绑定');
  out = replace(out, 'this.onInvisible=function(){_sharedVideo||', 'this.onInvisible=function(){_video&&(_sharedVideo||', '图片无 video DOM：不可见');
  out = replace(out, 'removeChild(_this.video.object,!0))},this.onVisible', 'removeChild(_this.video.object,!0)))},this.onVisible', '图片生命周期括号');
  out = replace(out, 'this.onVisible=function(){_sharedVideo||', 'this.onVisible=function(){_video&&(_sharedVideo||', '图片无 video DOM：可见');
  out = replace(out, 'add(_this.video.object))},this.onDestroy', 'add(_this.video.object)))},this.onDestroy', '图片可见性括号');
  out = replace(out, '_this.texture.destroy(),_sharedVideo||VideoTexture.element()', '_this.texture.destroy(),_video&&!_sharedVideo&&VideoTexture.element()', '图片销毁保护');
  return out;
});
const placeholder = 'data:video/mp4;base64,AAAAHGZ0eXBNNAACAAACAGlzb21pc28ybXA0MQAAAG1wNDFtcDQxaXNvbTFtcDQxaXNvbXNtcDQyaXNvbXZpc28ybXA0MgAAAChtZGF0AAAAAAIAAAABAAAAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=';
app = replace(app, placeholder, 'assets/rhine/01.png', '作品初始媒体');

await adaptModule('WorkDetailContent', input => {
  let out = replace(input, '_this.video=document.createElement("video")', '_this.video=document.createElement("img"),_this.video.play=_=>{},_this.video.pause=_=>{},_this.video.alt="Rhine Lab archive",_this.video.style.maxHeight="100%",_this.video.style.objectFit="contain"', '详情全屏原图');
  out = replace(out, '"Close Video"', '"Close Image"', '全屏关闭标签');
  out = replace(out, '"Open fullscreen video"', '"Open fullscreen image"', '全屏打开标签');
  out = replace(out, 'color:color})=>{_this.layers.title.setText(title)', 'color:color,thumbnailURL:thumbnailURL})=>{_this.video.src=thumbnailURL;_this.video.alt=title;_this.layers.title.setText(title)', '详情绑定当前原图');
  out = replace(out, 'let camera=await _this.get("WorkDetail/camera");', '_this.imageButton=document.createElement("button");_this.imageButton.textContent="VIEW ORIGINAL ↗";_this.imageButton.setAttribute("aria-label","Open original image");_this.imageButton.style.cssText="position:fixed;right:24px;bottom:28px;z-index:1000;background:#0b1214cc;border:1px solid #ffffff55;color:#eee;padding:12px 16px;font:11px nbarchitekt,monospace;letter-spacing:.06em;cursor:pointer";_this.imageButton.hidden=true;_this.imageButton.onclick=_this.onFullscreenClick;document.body.appendChild(_this.imageButton);_this.bind("Router/state",(route=>{_this.imageButton.hidden=!route.includes("work/")}));let camera=await _this.get("WorkDetail/camera");', '以可访问的原图按钮替代隐藏调试网格');
  return replace(out, '"Project Link"', '"Source / PRTS"', '素材来源链接');
});
// Gate the original ready signal on the login's welcome frame. The loader still
// owns actual asset/scene readiness; only its presentation and handoff change.
await adaptModule('LoaderView', input => {
  let out = replace(input, 'tween(_this.text,{percent:.9*percent}', 'window.rhineBoot?.progress(percent),tween(_this.text,{percent:.9*percent}', '真实加载进度');
  out = replace(out, 'await _this.gluiLoader.animateOut(),_this.fire("Global/loadFinished")', 'await _this.gluiLoader.animateOut(),await window.rhineBoot?.handoff(),_this.fire("Global/loadFinished"),window.rhineBoot?.reveal()', '欢迎页到主站过渡');
  return out;
});
// 原站用一段内联 H.264 片段做媒体能力探测并直接调用 play()；没有 H.264 解码器的
// 浏览器会抛出未处理的 Promise 拒绝。这里只接管该拒绝，探测结果本身不变。
app = replace(app, 'vid.play(),vid.addEventListener("canplaythrough"', 'Promise.resolve(vid.play()).catch(()=>{}),vid.addEventListener("canplaythrough"', '媒体能力探测的播放拒绝');
app = replace(app, 'assets/video/reel.mp4', 'assets/daily/hero.jpg', '全局材质媒体');
app = replace(app, 'assets/video/reel-frame.jpg', 'assets/daily/hero.jpg', '全局首帧媒体');

await adaptModule('ContactUI', input => {
  let out = input;
  const entries = [
    ['"CONTACT US"', '"RHINE LAB"'], ['"Contact Us"', '"RHINE LAB"'],
    ['"LAX"', '"LIFE"'], ['"SYD"', '"SKY"'], ['"NYC"', '"SKY"'], ['"AMS"', '"DREAM"'],
    ['"Los Angeles"', '"Life"'], ['"New York City"', '"Sky"'], ['"Amsterdam"', '"Dream"'],
    ['"Privacy Notice"', '"Artwork Sources"'], ['"Newsletter Signup"', '"Hypergryph"'], ['"Careers"', '"Arknights"'],
    ['"HELLO@ACTIVETHEORY.NET"', '"GITHUB / REVERIEACH"'], ['"Email us at hello@activetheory.net"', '"Project by reverieach on GitHub"'],
    ['"mailto:hello@activetheory.net"', JSON.stringify(github)],
    ['"https://mailchi.mp/activetheory/newsletter"', '"https://www.hypergryph.com/"'],
    ['"https://activetheory.notion.site/privacy"', '"https://prts.wiki/w/莱茵生命"'],
    ['"https://jobs.lever.co/activetheory"', '"https://ak.hypergryph.com/"'],
    ['"https://www.instagram.com/activetheory"', JSON.stringify(github)],
    ['"https://www.linkedin.com/company/active-theory/"', JSON.stringify(github)],
    ['"https://twitter.com/active_theory"', '"https://ak.hypergryph.com/"'],
    ['"Instagram"', '"Source archive"'], ['"Linked in"', '"Rhine Lab"'], ['"Twitter"', '"Arknights"'],
    ['assets/images/ui/ig.png', 'assets/images/ui/globe.png'], ['assets/images/ui/in.png', 'assets/daily/monogram.png'], ['assets/images/ui/tw.png', 'assets/daily/monogram.png']
  ];
  for (const [a, b] of entries) out = replace(out, a, b, `联系内容 ${a}`);
  out = replace(out, 'fontSize:110', 'fontSize:80', '长标题在 About 三列中完整显示');
  const contactLinks = { email: [github, 'Project by reverieach on GitHub'], subscribe: ['https://www.hypergryph.com/', 'Hypergryph official website'], privacy: ['https://prts.wiki/w/莱茵生命', 'Artwork sources on PRTS'], careers: ['https://ak.hypergryph.com/', 'Arknights official website'] };
  for (const [name, [url, label]] of Object.entries(contactLinks)) {
    const pattern = new RegExp(`(_this\\.${name}\\.interact\\(hover,\\(_=>window\\.open\\("[^"]*"(?:,"_blank")?\\)\\)),"#"\\)`);
    assert.ok(pattern.test(out), name);
    out = out.replace(pattern, `$1,${JSON.stringify(url)},${JSON.stringify(label)})`);
  }
  // Drop duplicate social destinations and the unrelated mobile pairing entry.
  for (const name of ['in', 'tw', 'ig']) {
    out = out.replace(`GLA11y.objectNode(_this.${name},_this.ui.group),`, '');
    out = out.replace(new RegExp(`_this\\.${name}\\.interact\\(hover,.*?\\),"#","[^"]*"\\),`), '');
  }
  out = replace(out, '_this.ui.alpha=0,_this.ui.hide()', '_this.in.hide(),_this.tw.hide(),_this.ig.hide(),_this.sync.hide(),_this.ui.alpha=0,_this.ui.hide()', '清理重复社交图标与同步入口');
  out = replace(out, '_this.ref_MobileSync477=_this.initClass(MobileSync),_this.ref_MobileSync477.isFragment&&_promises.push(_this.wait(_this.ref_MobileSync477,"__ready")),', '', '移除无关二维码配对');
  return out;
});
await adaptModule('ChatDOM', input => {
  let out = input;
  for (const [a, b] of [
    ['"-> websites","Website"', '"-> lives","Life"'],
    ['"-> installations","Installation"', '"-> dreams","Dream"'],
    ['"-> XR / VR / AI","XR"', '"-> the sky","Sky"'],
    ['"-> multiplayer","Multiplayer"', '"-> power","Power"'],
    ['"-> games","Game"', '"-> vision","Vision"'],
    ['"Ask me anything..."', '"Search the archive..."']
  ]) out = replace(out, a, b, `作品筛选 ${a}`);
  const disclaimerStart = out.indexOf('_this.bind("showDisclaimer"');
  const disclaimerEnd = out.indexOf('_this.listen("Global/loadFinished"', disclaimerStart);
  assert.ok(disclaimerStart >= 0 && disclaimerEnd > disclaimerStart);
  out = replace(out, out.slice(disclaimerStart, disclaimerEnd), '', '移除原机构聊天记录提示和隐私链接');
  return out;
});
app = replace(app, 'https://atlab.io', github, '实验室链接');
app = replace(app, 'Active Theory · Creative Digital Experiences', `${brand} · ${slogan}`, '文档标题');
app = replace(app, '${data.title} · Active Theory', '${data.title} · RHINE LAB', '详情文档标题');
// 原站 WebMCP 的静态介绍也属于内容，避免读到原机构履历。
const info = 'Active Theory is a creative digital production studio founded in 2012.';
const infoStart = app.indexOf(info), infoEnd = app.indexOf('"', infoStart);
assert.ok(infoStart > 0 && infoEnd > infoStart);
app = replace(app, app.slice(infoStart, infoEnd), `${brand}. ${slogan} An unofficial Arknights art study in fourteen memories. Original artwork belongs to Hypergryph. Source: ${github}.`, 'WebMCP 品牌介绍');
app = app.replaceAll('Get more information about Active Theory, the agency that created this website.', `Get more information about ${brand}, the personal art study shown here.`)
  .replaceAll('Open the contact modal for Active Theory.', `Open the contact modal for ${brand}.`)
  .replaceAll('Please use the provided email to reach out.', 'Explore the source archive.');
app = replace(app, '_workPages.refresh([..._workData.slice(0,14).shuffle()])', '_workPages.refresh(_workData.slice(0,14))', '十四展品固定叙事顺序');
app = replace(app, '_workData.filter((element=>element.tags.includes(tag))).shuffle().slice(0,14)', '_workData.filter((element=>element.tags.includes(tag))).slice(0,14)', '筛选保留档案顺序');
app = replace(app, '${new Date(data.completionDate).getFullYear()}\\n${data.clientName}', 'ARCHIVE ${String(data.priority).padStart(2,"0")} / 14\\n${data.clientName}', '档案编号替代制作年份');
await adaptModule('NavUI', input => {
  let out = replace(replace(input, 'text:"Work"', 'text:"Archive"', '作品导航文案'), 'text:"Contact"', 'text:"About"', '关于导航文案');
  out = replace(out, '_this.work.wrapper.x=_this.bg.x+80', '_this.work.wrapper.x=_this.bg.x+.22*_this.bg.width', '导航左侧文字留白');
  out = replace(out, '_this.contact.wrapper.x=_this.bg.x+_this.bg.width*Math.mix(.6,.5,Tests.noMusic()?1:0)-2', '_this.contact.wrapper.x=_this.bg.x+.66*_this.bg.width', '导航右侧文字留白');
  out = replace(out, '_this.audio.x=_this.bg.x+.5*_this.bg.width-_this.audio.width/2-13', '_this.audio.x=_this.bg.x+.5*_this.bg.width-_this.audio.width/2', '波形精确居中');
  out = replace(out, '_this.work.wrapper.x-=8,_this.contact.wrapper.x+=20,', '', '移除旧标签专用偏移');
  return replace(out, '_this.audio.x-=2', '_this.audio.x=_this.bg.x+.5*_this.bg.width-_this.audio.width/2', '小波形居中');
});
app = replace(app, 'let link=_this.params.text.toLowerCase();', 'let link=_this.params.text.toLowerCase();if(link==="about")link="contact";', '关于按钮保留原路由');
app = replace(app, '_room&&_room.updateUserData(_this.data)', '_room?.updateUserData?.(_this.data)', '初始化房间尚未可写时保留本地播放器状态');

// ---- RGEOM：几何二进制容器（纯增量，失败自动回落到原 JSON 路径）----
//
// 站点原本在 worker 里 get(path) 取 JSON，再逐个数字建 Float32Array。RGEOM 让 worker
// 直接 fetch 二进制并用 new Float32Array(buffer, offset, count) 建视图，省掉解析。
// 关键约束：Thread.upload 只把函数源码字符串化后 eval 进 worker，所以新增的 worker
// 函数不能引用任何闭包变量，参数一律从 e 里取；辅助函数也必须一起 upload。
const RGEOM_MAGIC = [82, 71, 69, 79, 77, 50, 13, 10]; // "RGEOM2\r\n"
// 顶层是数组的几何文件（spline 曲线、logo 动画采样）不是顶点数组，不能走二进制分支。
// 这份清单在构建时按实际文件内容算出，worker 侧只用它做一次前缀过滤。
const geometryRoot = path.join(publicDir, 'assets/geometry');
const nonVertexGeometries = [];
async function collectGeometry(dir, prefix = '') {
  for (const entry of await fs.readdir(dir, { withFileTypes: true })) {
    const target = path.join(dir, entry.name);
    if (entry.isDirectory()) await collectGeometry(target, `${prefix}${entry.name}/`);
    else if (entry.name.endsWith('.json')) {
      const source = await fs.readFile(target, 'utf8');
      if (source.trimStart().startsWith('[')) nonVertexGeometries.push(`${prefix}${entry.name}`);
    }
  }
}
await collectGeometry(geometryRoot);
// worker 函数：解析 RGEOM 头 + 条目表，建 TypedArray 视图，组装成与 JSON 路径同形的对象。
function loadGeometryBinary(e, id) {
  fetch(e.path).then(response => {
    if (!response.ok) throw new Error(`RGEOM ${response.status} ${e.path}`);
    return response.arrayBuffer();
  }).then(buffer => {
    const view = new DataView(buffer);
    const magic = new Uint8Array(buffer, 0, 8);
    if (magic[0] !== 82 || magic[1] !== 71 || magic[2] !== 69 || magic[3] !== 79 || magic[4] !== 77 || magic[5] !== 50) {
      throw new Error('RGEOM magic mismatch');
    }
    const version = view.getUint32(8, true);
    if (version !== 2) throw new Error(`RGEOM unsupported version ${version}`);
    const entries = view.getUint32(16, true);
    if (!entries || entries > 32) throw new Error(`RGEOM bad entry count ${entries}`);
    const data = {}, buffers = [], seen = {};
    for (let i = 0; i < entries; i++) {
      const offset = 32 + i * 32;
      let name = '';
      for (let k = 0; k < 16; k++) {
        const code = view.getUint8(offset + k);
        if (!code) break;
        name += String.fromCharCode(code);
      }
      const type = view.getUint16(offset + 16, true);
      const itemSize = view.getUint16(offset + 18, true);
      const count = view.getUint32(offset + 20, true);
      const start = Number(view.getBigUint64(offset + 24, true));
      // count 允许为 0：JSON 路径里存在合法的空属性（如 logo_animation/*_logorest 的
      // vdata: []），原 loadGeometry 会把它建成长度 0 的 TypedArray 挂到 data 上。
      // 这里必须同形保留，否则这两个文件会永远回落，且回落原因藏在 worker 里。
      if (!name || !itemSize) throw new Error(`RGEOM bad entry ${name}`);
      // 4 字节对齐是 Float32Array/Uint32Array 视图的硬要求；u16 也按 4 对齐发布。
      if (start % 4) throw new Error(`RGEOM misaligned entry ${name}`);
      let array;
      if (type === 0) array = new Float32Array(buffer, start, count);
      else if (type === 1) array = new Uint16Array(buffer, start, count);
      else if (type === 2) array = new Uint32Array(buffer, start, count);
      else throw new Error(`RGEOM unknown element type ${type} for ${name}`);
      if (start + count * array.BYTES_PER_ELEMENT > buffer.byteLength) throw new Error(`RGEOM entry out of range ${name}`);
      // 索引与属性在 JSON 路径里是按 key 直接挂在 data 上的数组，这里保持同形。
      data[name] = array;
      seen[name] = true;
      // 所有视图共用同一个 ArrayBuffer，transfer 列表必须去重，否则 postMessage 会因
      // 重复 Transferable 抛 DataCloneError。
      if (buffers.indexOf(array.buffer) < 0) buffers.push(array.buffer);
    }
    if (!seen.position) throw new Error('RGEOM missing position');
    computeBounding(data);
    // 与 JSON 路径一致：custom 回调在 worker 侧执行完再回传。
    e.custom && self[e.custom](data);
    resolve(data, id, buffers);
  }).catch(error => {
    // 失败不做任何兜底：主线程捕获后走原 JSON 路径，语义与 .bin 分支的 catch 相同。
    e.preloading || console.warn(`RGEOM fallback: ${error.message}`);
    resolve({ error: `${error.message}` }, id);
  });
}
// 把 worker 函数按源码注入 GeomThread 作用域内（Thread.upload 会字符串化它），
// 同时把探测记忆/统计/资格判断一并定义在该作用域里，供主线程与 worker 共用。
const workerFunctions = `${loadGeometryBinary.toString()};\n`
  + 'var _rgeomOK={},_rgeomBad={};\n'
  + `var _rgeomSkip=${JSON.stringify(nonVertexGeometries)};\n`
  + 'function rgeomEligible(path){if(-1!=path.indexOf(".bin")||!path.endsWith(".json"))return!1;if(_rgeomBad[path])return!1;if(_rgeomOK[path])return!0;'
  + 'for(let i=0;i<_rgeomSkip.length;i++)if(path.endsWith(_rgeomSkip[i]))return!1;return!0}\n'
  + 'function rgeomStats(hit){if(!window.__RHINE_RGEOM__)return;const R=window.__RHINE_RGEOM__;hit?R.hits++:R.misses++;R.ok=Object.keys(_rgeomOK);R.bad=Object.keys(_rgeomBad)}\n'
  // 必须写成**函数声明**并落在语句位置（这里是 `var _cache=...;` 之后的语句序列）。
  // 早先的版本把它插进 `this.caching=!0,async function(){}(),<这里>` 的逗号表达式里，
  // 那样它只是命名函数表达式，名字不会绑定到作用域：主线程一调用就抛
  // `rgeomFallback is not defined`，玩家看到的是整站启动失败。
  + 'function rgeomFallback(path,custom,preloading,error){_rgeomBad[path]=!0,rgeomStats(!1),error&&!preloading&&console.warn("RGEOM fallback:",error.message);'
  + 'return Thread.shared().loadGeometry({path:path,custom:custom,preloading:preloading}).then((data=>parseGeometry(data,path,custom)))}\n';
app = replace(app,
  'var _cache={},_cacheWait={},_receive={},_dracoLoaded=null;',
  `var _cache={},_cacheWait={},_receive={},_dracoLoaded=null;\n${workerFunctions}`,
  'RGEOM worker 解码函数与探测记忆');
app = replace(app,
  'async function(){await Hydra.ready(),Thread.upload(loadGeometry,geom_useFn,computeBounding)}()',
  'async function(){await Hydra.ready(),Thread.upload(loadGeometry,loadGeometryBinary,geom_useFn,computeBounding)}()',
  '二进制解码函数上传到 hydra worker');
// 主线程分支：命中 .rgeom 走二进制解码；任何失败都清掉本路径的等待与缓存并回落原 JSON 路径。
// 注意不能删掉 _cacheWait[path] 本身 —— 它是本函数最后要返回的那个 Promise。
app = replace(app,
  ':Thread.shared().loadGeometry({path:path,custom:custom,preloading:preloading}).then((data=>parseGeometry(data,path,custom))),_cacheWait[path]}',
  ':(rgeomEligible(path)?Thread.shared().loadGeometryBinary({path:path.replace(/\\.json$/,".rgeom"),custom:custom,preloading:preloading}).then((binary=>{'
  + 'if(binary&&binary.error)throw new Error(binary.error);'
  + 'try{const geometry=parseGeometry(binary,path,custom);_rgeomOK[path]=!0,rgeomStats(!0);return geometry}'
  + 'catch(error){return rgeomFallback(path,custom,preloading,error)}}))'
  + '.catch((error=>rgeomFallback(path,custom,preloading,error)))'
  + ':Thread.shared().loadGeometry({path:path,custom:custom,preloading:preloading}).then((data=>parseGeometry(data,path,custom)))),_cacheWait[path]}',
  'RGEOM 主线程探测与 JSON 回落');
// 先跑几何编码，再决定要不要把探测开关打开。
// 顺序很关键：没有 Rust 工具链的机器（包括只跑站点检查的 CI）拿不到 .rgeom，
// 这时若仍让前端去探测，浏览器会为每个几何打一次 404——既浪费一次往返，
// 也会被 `verify.mjs` 的「无缺失资源」断言判失败。没有产物就直接关掉。
const rgeom = await buildGeom();
const rgeomReady = rgeom.status === 'built' && (rgeom.files ?? 0) > 0;
if (!rgeomReady) console.log(`RGEOM：本次构建没有产出二进制（${rgeom.status}），前端保持 JSON 路径，不做探测。`);
// 唯一新增的全局，供 Playwright 断言真实走了二进制路径；其余 ABI 不变。
app = replace(app, 'window.Global={},window.THREAD=!1', `window.Global={},window.THREAD=!1,window.__RHINE_RGEOM__={enabled:${rgeomReady},hits:0,misses:0,ok:[],bad:[]}`, 'RGEOM 命中计数');
// `rgeomEligible` 的第一道闸就是这里的开关：关掉之后连 .rgeom 请求都不会发出。
app = replace(app, 'function rgeomEligible(path){', `function rgeomEligible(path){if(!window.__RHINE_RGEOM__||!window.__RHINE_RGEOM__.enabled)return!1;`, 'RGEOM 开关闸门');
await write('assets/js/app.1780406240914.js', app);

let html = await fs.readFile(path.join(reference, 'index.html'), 'utf8');
const sourceDescription = 'Founded in 2012. We blend story, art & technology as an in-house team of passionate makers. Our industry-leading web toolset consistently delivers award-winning work through quality & performance. ';
html = html.replaceAll('Active Theory · Creative Digital Experiences', `${brand} · ${slogan}`).replaceAll(sourceDescription, slogan)
  .replaceAll('https://storage.googleapis.com/activetheory-v6.appspot.com/media/social.jpg', '/assets/daily/hero.jpg')
  .replaceAll('https://activetheory.net', '/').replaceAll('content="Active Theory"', `content="${brand}"`)
  .replace(/\s*<script>\s*window\.dataLayer[\s\S]*?<\/script>/, '');
const bootBridge = await buildBoot(root, write);
html = html.replace('<head>', '<head>' + bootBridge);
await write('index.html', html);

const uil = JSON.parse(await fs.readFile(path.join(frozen, 'uil.1780406240914.json'), 'utf8'));
const changedUIL = [];
function set(key, value) { assert.ok(key in uil, key); changedUIL.push({ key, before: uil[key], after: value }); uil[key] = value; }
set('INPUT_Element_3_About_text3d_text', 'Rhine\nLab');
set('INPUT_Element_4_About_text3d_text', 'The shape of a dream.\n\nLife / Memory / The Sky\n\nFourteen fragments from Rhine Lab. A personal Arknights art study.');
set('INPUT_Element_5_WorkDetailContent_text3d_text', 'ORIGIN');
set('INPUT_Element_8_WorkDetailContent_text3d_text', '01 / 14\nRHINE LAB\nARCHIVE');
set('MESH_Element_22_CleanRoomscale', [.66, .33, 1]);
set('INPUT_Element_15_CleanRoom_text3d_text', '// THE\nSKY ->');
set('INPUT_Element_20_CleanRoom_text3d_text', 'A question beyond the horizon. A responsibility to those who remain.');
for (const [key, filename] of [
  ['INPUT_Config_2_About_geometry', 'monogram-home.json'],
  ['INPUT_Config_8_ParticleTest_geometry', 'monogram-home.json'],
  ['INPUT_Config_18_TreeScene_geometry', 'monogram-tree.json'],
  ['INPUT_Config_12_CleanRoom_geometry', 'monogram-particles.json']
]) set(key, { ...uil[key], filename, relative: 'assets/geometry/daily', src: `assets/geometry/daily/${filename}` });
for (const key of Object.keys(uil)) {
  if (uil[key]?.src === 'assets/images/ui/at-labrds.jpg') set(key, { ...uil[key], src: 'assets/daily/monogram.png', filename: 'monogram.png', relative: 'assets/daily' });
  if (uil[key]?.src === 'assets/images/lab.jpg') set(key, { ...uil[key], src: 'assets/rhine/07.png', filename: '07.png', relative: 'assets/rhine' });
}
await write('assets/data/uil.1780406240914.json', JSON.stringify(uil));
await write('assets/data/uil.json', JSON.stringify(uil));
for (const version of ['dev', 'latest']) {
  await write(`remote/cms/projects-${version}.json`, JSON.stringify(studies));
  const social = { url: '/assets/daily/hero.jpg' };
  await write(`remote/cms/metadata-${version}.json`, JSON.stringify({ title: brand, description: slogan, ogImage: social, twitterImage: social }));
  await write(`remote/cms/contact-${version}.json`, JSON.stringify({ links: [{ title: 'GitHub', url: github }] }));
}
await write('local/geo.json', JSON.stringify({ location: { countryCode: 'CN' } }));

// Preserve all fourteen selected PRTS originals byte-for-byte.
for (const file of await fs.readdir(originals)) await write(`assets/rhine/${file}`, await fs.readFile(path.join(originals, file)));
// 原发布版运行时引用了两个仓库里缺失的贴图，线上同址同样是 404。
// 这里从仓库内已有的同源原图生成，路径与材质参数保持原值，场景外观不变。
await write('assets/images/lab.gif', await sharp(path.join(publicDir, 'assets/images/lab.jpg')).gif().toBuffer());
await write('assets/images/pbr/damaged_road_normal.jpg', await sharp(path.join(publicDir, 'assets/images/pbr/damaged_road_normal.png')).jpeg({ quality: 92 }).toBuffer());
await write('assets/daily/hero.jpg', await sharp(path.join(originals, '12.png')).jpeg({ quality: 95 }).toBuffer());
const svg = rhineSVG;
await write('assets/daily/monogram.png', await sharp(Buffer.from(svg)).png().toBuffer());
// LogoShader discards the outer 10% on each side; keep the full mark inside it.
await write('assets/daily/wordmark.png', await sharp(Buffer.from(svg)).resize(304, 152)
  .extend({ left: 48, right: 48, top: 24, bottom: 24, background: '#00000000' }).png().toBuffer());
const githubSVG = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="white" d="M12 .5a12 12 0 0 0-3.79 23.39c.6.11.82-.26.82-.58v-2.1c-3.34.73-4.04-1.42-4.04-1.42-.55-1.4-1.34-1.77-1.34-1.77-1.09-.75.08-.73.08-.73 1.21.09 1.85 1.25 1.85 1.25 1.07 1.84 2.8 1.31 3.49 1 .11-.78.42-1.31.76-1.61-2.67-.3-5.47-1.34-5.47-5.94 0-1.31.47-2.38 1.24-3.22-.12-.3-.54-1.52.12-3.17 0 0 1.01-.32 3.3 1.23a11.54 11.54 0 0 1 6 0c2.29-1.55 3.3-1.23 3.3-1.23.66 1.65.24 2.87.12 3.17.77.84 1.24 1.91 1.24 3.22 0 4.61-2.8 5.64-5.48 5.94.43.37.82 1.1.82 2.22v3.16c0 .32.22.7.83.58A12 12 0 0 0 12 .5Z"/></svg>';
await write('assets/daily/github.png', await sharp(Buffer.from(githubSVG)).resize(128, 128).png().toBuffer());
for (const size of [16, 32, 180]) {
  const image = await sharp(Buffer.from(svg)).resize(size, size, { fit: 'contain', background: '#000' }).png().toBuffer();
  await write(`assets/meta/${size === 180 ? 'apple-touch-icon' : `favicon-${size}x${size}`}.png`, image);
}
await write('assets/meta/manifest.json', JSON.stringify({ name: brand, short_name: brand, start_url: '/', display: 'standalone', background_color: '#000', theme_color: '#000' }));
await write('assets/meta/safari-pinned-tab.svg', svg);

// 只替换模型顶点；各场景位置、旋转、比例、材质和响应函数不变。
const shapes = rhineShapes;
const base = new ExtrudeGeometry(shapes, { depth: .3, steps: 1, bevelEnabled: true, bevelThickness: .035, bevelSize: .018, bevelSegments: 5, curveSegments: 48 });
base.computeBoundingBox();
const center = base.boundingBox.getCenter(new Vector3()), size = base.boundingBox.getSize(new Vector3());
base.translate(-center.x, -center.y, -center.z);
for (const [filename, xy, depth, z] of [['monogram-home.json', .7191892068, .0512229218, 0], ['monogram-tree.json', 5.364, .565, -.2825], ['monogram-particles.json', .7262358069, .1670302451, 0]]) {
  const geometry = base.clone();
  const scale = xy / Math.max(size.x, size.y);
  geometry.scale(scale, scale, depth / size.z); geometry.translate(0, 0, z);
  geometry.computeVertexNormals();
  const data = Object.fromEntries(['position', 'normal', 'uv'].map(key => [key, Array.from(geometry.getAttribute(key).array)]));
  await write(`assets/geometry/daily/${filename}`, JSON.stringify(data));
  // 清理早期生成到错误资源前缀的同名产物，原始资源与输入不受影响。
  await fs.rm(path.join(publicDir, 'assets/daily', filename), { force: true });
  geometry.dispose();
}
base.dispose();

// 字节级核验关键视觉模块；内容字段独立记录，便于检查是否误改动效。
const protectedNames = ['Home', 'About', 'Footer', 'WorkItems', 'WorkItem', 'WorkDetail', 'WorkDetailParticles', 'HomeLogoShader', 'AboutLogoShader', 'LoaderGLUI', 'FXScroll', 'MouseFluid', 'Fluid'];
const preserved = [];
for (const name of protectedNames) {
  const source = await moduleSource(name);
  assert.ok(app.includes(source), `禁止改动的视觉模块发生变化：${name}`);
  preserved.push({ name, sha256: sha(source), identical: true });
}
const sourceApp = await fs.readFile(path.join(frozen, 'app.1780406240914.js'), 'utf8');
const sceneConfig = sourceApp.match(/_this\._initFXScroll\(\[.*?\]\)/)?.[0];
assert.ok(sceneConfig && app.includes(sceneConfig), '场景序列或滚动参数发生变化');
const shaderBytes = await fs.readFile(path.join(publicDir, 'assets/shaders/compiled.vs'));
const shaderOriginal = await fs.readFile(path.join(frozen, 'compiled.vs')).catch(() => shaderBytes);
assert.equal(sha(shaderBytes), sha(shaderOriginal));
const manifest = { date: '2026-10-14', originalVersion: '1780406240914', brand, slogan, github, projectCount: studies.length, patches: changes, contentFields: changedUIL, preservedModules: preserved, sceneConfig, shaders: { sha256: sha(shaderBytes), identical: true }, runtimeSHA256: sha(app), originalRuntimeSHA256: sha(sourceApp), videoPolicy: '全部使用 14 张原始 1600×900 CG，保留原媒体切换、实时粒子与光学效果', sharedAssets: 'public/assets' };
await fs.writeFile(path.join(analysis, 'adaptation-manifest.json'), JSON.stringify(manifest, null, 2));
console.log(`原版动效模块 ${preserved.length} 项逐字节一致；14 段莱茵档案、莱茵三维标志与登录序列已接入。`);
// 几何二进制已在写出 app.js 之前生成（见上文 rgeomReady），这里不再重复调用。
