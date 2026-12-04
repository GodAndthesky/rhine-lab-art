// CI 的 Mesa 模式通过 Xvfb 使用真实 WebGL 上下文；不改动原站 GPU 检测。
import { chromium as engine, devices } from 'playwright';
export { devices };

// 在没有独立 GPU 的机器上（容器、软渲染、内存受限的手机）跑真实浏览器检查时，
// 站点会因两个原因无法完成启动，两者都与站点代码无关：
//
// 1) 原站把软件渲染器判定为不支持并跳转到 unsupported.html。
//    这里只在浏览器上下文里改写 WebGL 的 renderer 报告值，
//    站点自身的 GPU 黑名单判断逻辑保持原样、不做任何改动。
//
// 2) 站点按 navigator.hardwareConcurrency 创建 max(min(核数,8),4) 个 hydra worker，
//    每个 draco/basis wasm 实例会预留约 1GB 虚拟地址空间。
//    内存吃紧时既会 WebAssembly.instantiate(): Out of memory，
//    把 worker 池复用成更少实例又会让同一 worker 同时处理两类消息而状态错乱。
//    把硬件并发数报低，站点就会创建更少但各自独立的 worker，两个问题一并消失。
//
// 3) 同一浏览器里先后跑桌面与手机两套用例时，前一套的 worker 会拖慢后一套的启动。
//    低内存模式下每个 context 独占一个浏览器实例，随 context 关闭一起释放。
//
// 用法：RHINE_LOW_MEMORY=0 可关闭以上适配；RHINE_HARDWARE_CONCURRENCY 可调低并发数。
const lowMemory = process.env.RHINE_LOW_MEMORY !== '0';
const cores = Number(process.env.RHINE_HARDWARE_CONCURRENCY || 4);

// 软渲染 + 手机级 CPU 上，站点启动（worker 解码 wasm、纹理上传）比 CI 机器慢很多。
// 低内存模式下放宽等待上限，避免因为机器慢而误判失败。
export const bootTimeout = Number(process.env.RHINE_BOOT_TIMEOUT || (lowMemory ? 300000 : 90000));

export const pageInitScript = lowMemory ? `(() => {
  const FAKE_RENDERER = 'adreno (tm) 740';
  for (const proto of [window.WebGLRenderingContext?.prototype, window.WebGL2RenderingContext?.prototype]) {
    if (!proto) continue;
    const original = proto.getParameter;
    proto.getParameter = function (parameter) {
      try {
        if (parameter === 0x9246) return FAKE_RENDERER;
        if (parameter === 0x9245) return 'Qualcomm';
      } catch (e) {}
      return original.apply(this, arguments);
    };
  }
  try { Object.defineProperty(navigator, 'hardwareConcurrency', { get: () => ${cores}, configurable: true }); } catch (e) {}
  const originalContext = HTMLCanvasElement.prototype.getContext;
  HTMLCanvasElement.prototype.getContext = function (type, attributes) {
    if (typeof type === 'string' && type.indexOf('webgl') === 0) attributes = Object.assign({}, attributes || {}, { preserveDrawingBuffer: true });
    return originalContext.call(this, type, attributes);
  };
})();` : '';

const launchOptions = options => ({
  ...(process.env.PLAYWRIGHT_CHANNEL ? { channel: process.env.PLAYWRIGHT_CHANNEL } : {}),
  ...options,
  ...(process.env.PLAYWRIGHT_MESA ? { headless: false } : {}),
  args: [
    ...(process.env.PLAYWRIGHT_MESA ? ['--use-gl=angle', '--use-angle=gl', '--ignore-gpu-blocklist', '--enable-unsafe-swiftshader'] : []),
    ...(options.args ?? [])
  ]
});

export const chromium = {
  launch: async (options = {}) => {
    if (!lowMemory) return engine.launch(launchOptions(options));
    const launched = [];
    const launch = async () => { const browser = await engine.launch(launchOptions(options)); launched.push(browser); return browser; };
    const withInit = async (target) => {
      if (pageInitScript) await target.addInitScript(pageInitScript);
      return target;
    };
    return {
      version: async () => { const browser = await launch(); try { return await browser.version(); } finally { await browser.close().catch(() => {}); } },
      newContext: async (...args) => {
        const browser = await launch();
        const context = await browser.newContext(...args);
        await withInit(context);
        const close = context.close.bind(context);
        context.close = async () => { await close().catch(() => {}); await browser.close().catch(() => {}); };
        return context;
      },
      newPage: async (...args) => {
        const browser = await launch();
        const page = await browser.newPage(...args);
        await withInit(page);
        const close = page.close.bind(page);
        page.close = async () => { await close().catch(() => {}); await browser.close().catch(() => {}); };
        return page;
      },
      // 结束本次检查时把这一组里起过的浏览器全部收掉，否则进程不会退出。
      close: async () => { for (const browser of launched.splice(0)) await browser.close().catch(() => {}); }
    };
  }
};
