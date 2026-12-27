// App and menu-bar icons from one source of geometry: the Cantor dial, two rings drawn the same at every size.
// Slate tile for dark mode, Paper for light; grey rings, a white (or ink) path, and a dot at each stop in the
// latency series colors: TLD green, Uncached rose, then the answer in Cached blue. Renders exact transparent PNGs with headless Chrome (no other SVG
// rasterizer is assumed), then builds icon.icns with iconutil and icon.ico by hand.
// Usage: node tools/icons.mjs            (writes crates/desktop/icons/ and its src/*.svg; CHROME=<binary> to pick Chrome)
import { spawn, execFileSync } from 'node:child_process';
import { mkdtempSync, writeFileSync, readFileSync, rmSync, mkdirSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const out = join(root, 'crates/desktop/icons');
const f = (v) => (Math.round(v * 10) / 10).toString();

// ---- Geometry -------------------------------------------------------------------------
// Two rings at every size: the outer one whole, the inner one cut in two. The path is the white inner arc,
// turned so its middle sits at the lower right (45°). Stops: TLD green on the outer ring and Uncached rose
// where the path starts, the answer in Cached blue where it ends (covering the arc's end, so no white shows).
// c: { ink, path, tld, uncached, ans }; with no stop colors (the menu-bar template), the answer sits mid-path.
const R0 = 272, R1 = 136, W = 100;
function dial(c) {
  const at = (R, t) => [f(512 + R * Math.cos(t)), f(512 + R * Math.sin(t))];
  const dot = (R, t, r, fill) => { const [x, y] = at(R, t); return `<circle cx="${x}" cy="${y}" r="${f(r)}" fill="${fill}"/>`; };
  const cap = W / 2 / R1, arc = (a, b, stroke) => {
    const [a0, a1] = [at(R1, a + cap), at(R1, b - cap)];
    return `<path d="M${a0}A${R1},${R1} 0 0 1 ${a1}" fill="none" stroke="${stroke}" stroke-width="${W}" stroke-linecap="round"/>`;
  };
  // The inner ring keeps [0.05, 0.45] and [0.55, 0.95] of a turn; the path is the second, centred on 45°.
  const turn = 0.125 - 0.75, seg = (s0, s1) => [2 * Math.PI * (s0 + turn), 2 * Math.PI * (s1 + turn)];
  const [pa, pb] = seg(0.55, 0.95), [ga, gb] = seg(0.05, 0.45);
  const out = [`<circle cx="512" cy="512" r="${R0}" fill="none" stroke="${c.ink}" stroke-width="${W}"/>`, arc(ga, gb, c.ink), arc(pa, pb, c.path)];
  if (!c.tld) return out.concat(dot(R1, (pa + pb) / 2, W * 0.7, c.ans)).join('');
  // The answer sits on the centre of the arc's round end, so it covers the cap all round.
  const start = pa + cap + (pb - pa - 2 * cap) * 0.06, end = pb - cap;
  return out.concat(dot(R0, start, W * 0.34, c.tld), dot(R1, start, W * 0.34, c.uncached), dot(R1, end, W * 0.62, c.ans)).join('');
}

// Tiles, and the series colors for each from app.css (the light-surface values on Paper, dark on Slate).
const SLATE = { t0: '#3b4452', t1: '#171c25', ink: '#7d8796', path: '#e6eaef', top: '#ffffff', sheen: 0.15, shadow: 0.28, edge: '#ffffff', edgeOpacity: 0.12, tld: '#1baf7a', uncached: '#eb6834', cached: '#3987e5' };
const PAPER = { t0: '#fdf9f4', t1: '#ece3d8', ink: '#b5ada4', path: '#4a403c', top: '#1c1614', sheen: 0.5, shadow: 0.14, edge: '#000000', edgeOpacity: 0.08, tld: '#199e70', uncached: '#d95926', cached: '#2a78d6' };
const TRI = (t) => ({ ink: t.ink, path: t.path, tld: t.tld, uncached: t.uncached, ans: t.cached });

const tile = (t) => `
  <defs>
    <linearGradient id="tile" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${t.t0}"/><stop offset="1" stop-color="${t.t1}"/></linearGradient>
    <linearGradient id="sheen" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#ffffff" stop-opacity="${t.sheen}"/><stop offset="0.5" stop-color="#ffffff" stop-opacity="0"/></linearGradient>
    <filter id="shadow" x="-10%" y="-10%" width="120%" height="125%"><feDropShadow dx="0" dy="10" stdDeviation="12" flood-color="#000" flood-opacity="${t.shadow}"/></filter>
  </defs>
  <g filter="url(#shadow)"><rect x="100" y="100" width="824" height="824" rx="185" fill="url(#tile)"/></g>
  <rect x="100" y="100" width="824" height="824" rx="185" fill="url(#sheen)"/>`;
const edge = (t) => `<rect x="101" y="101" width="822" height="822" rx="184" fill="none" stroke="${t.edge}" stroke-opacity="${t.edgeOpacity}" stroke-width="2"/>`;

function appSvg(t, look, note) {
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024" width="1024" height="1024">
  <!-- ${note} -->${tile(t)}
  ${dial(look(t))}
  ${edge(t)}
</svg>
`;
}

// Menu-bar template: black on transparent, the structure at 45% alpha; macOS tints it for the bar.
const TRAY = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="170 170 684 684" width="22" height="22">
  <!-- Menu-bar template image: black on transparent; macOS tints it for light and dark menu bars. -->
  ${dial({ ink: 'rgb(0 0 0 / 0.45)', path: '#000', ans: '#000' })}
</svg>
`;

// The dial alone, for the Windows taskbar button, in colors for a dark and a light taskbar. The light one takes Slate's
// ring, as Paper's is too pale without its tile.
const TASKBAR = (c) => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="170 170 684 684" width="64" height="64">${dial(c)}</svg>
`;

// The bundle icon is Slate; the app swaps the Dock icon to app-light (Paper) in light mode (shell.rs).
const sources = (look, name) => ({
  'app.svg': appSvg(SLATE, look, `Recursa app icon (${name}, Slate, dark mode): the Cantor dial (macOS grid: 824 px body, 100 px margin).`),
  'app-light.svg': appSvg(PAPER, look, `App icon (${name}, Paper): the Dock icon in light mode.`),
});
const SOURCES = { ...sources(TRI, 'Tri'), 'tray.svg': TRAY };

// ---- Rendering --------------------------------------------------------------------------
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function chrome() {
  const profile = mkdtempSync(join(process.env.TMPDIR ?? tmpdir(), 'icons-'));
  const port = 9800 + Math.floor(Math.random() * 400);
  const proc = spawn(process.env.CHROME ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', [
    '--headless=new', `--remote-debugging-port=${port}`, `--user-data-dir=${profile}`, '--no-first-run', '--hide-scrollbars', 'about:blank',
  ], { stdio: 'ignore' });
  let target;
  for (let i = 0; i < 60 && !target; i++) {
    await sleep(150);
    try {
      target = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((t) => t.type === 'page');
    } catch {}
  }
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((r) => ws.addEventListener('open', r));
  let id = 0;
  const pending = new Map();
  ws.addEventListener('message', (m) => {
    const msg = JSON.parse(m.data);
    if (msg.id && pending.has(msg.id)) { pending.get(msg.id)(msg); pending.delete(msg.id); }
  });
  const send = (method, params = {}) => new Promise((r) => { const i = ++id; pending.set(i, r); ws.send(JSON.stringify({ id: i, method, params })); });
  await send('Page.enable');
  await send('Emulation.setDefaultBackgroundColorOverride', { color: { r: 0, g: 0, b: 0, a: 0 } });
  return {
    async render(svg, px) {
      await send('Emulation.setDeviceMetricsOverride', { width: px, height: px, deviceScaleFactor: 1, mobile: false });
      const html = `<!doctype html><style>html,body{margin:0;background:transparent}svg{display:block;width:${px}px;height:${px}px}</style>${svg}`;
      await send('Page.navigate', { url: 'data:text/html;base64,' + Buffer.from(html).toString('base64') });
      await sleep(120);
      const r = await send('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width: px, height: px, scale: 1 } });
      return Buffer.from(r.result.data, 'base64');
    },
    // Chrome keeps writing to its profile until it has exited.
    async close() {
      ws.close();
      const exited = new Promise((r) => proc.once('exit', r));
      proc.kill();
      await exited;
      rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    },
  };
}

// ICO with PNG entries (Windows Vista and later read these directly).
function ico(images) {
  const head = Buffer.alloc(6 + 16 * images.length);
  head.writeUInt16LE(0, 0); head.writeUInt16LE(1, 2); head.writeUInt16LE(images.length, 4);
  let offset = head.length;
  images.forEach(([px, png], i) => {
    const e = 6 + 16 * i;
    head.writeUInt8(px >= 256 ? 0 : px, e); head.writeUInt8(px >= 256 ? 0 : px, e + 1);
    head.writeUInt16LE(1, e + 4); head.writeUInt16LE(32, e + 6);
    head.writeUInt32LE(png.length, e + 8); head.writeUInt32LE(offset, e + 12);
    offset += png.length;
  });
  return Buffer.concat([head, ...images.map(([, png]) => png)]);
}

const c = await chrome();

// macOS: the .iconset names each size and its 2x; 16 pt at 2x keeps the 32 px drawing, as it is still shown small.
async function icns(src, dest, at) {
  const set = mkdtempSync(join(process.env.TMPDIR ?? tmpdir(), 'iconset-')) + '/Recursa.iconset';
  mkdirSync(set);
  for (const pt of [16, 32, 128, 256, 512]) {
    writeFileSync(join(set, `icon_${pt}x${pt}.png`), await at(pt));
    writeFileSync(join(set, `icon_${pt}x${pt}@2x.png`), pt === 16 ? await at(32) : await at(pt * 2));
  }
  execFileSync('/usr/bin/iconutil', ['-c', 'icns', set, '-o', dest]);
  rmSync(dirname(set), { recursive: true, force: true });
}
const renderer = (src) => { const png = {}; return async (px) => (png[px] ??= await c.render(src['app.svg'], px)); };

mkdirSync(join(out, 'src'), { recursive: true });
for (const [name, svg] of Object.entries(SOURCES)) writeFileSync(join(out, 'src', name), svg);
const at = renderer(SOURCES);
await icns(SOURCES, join(out, 'icon.icns'), at);

// Tauri's PNGs, the Windows icon and the menu-bar template (18 pt at 2x).
writeFileSync(join(out, '32x32.png'), await at(32));
writeFileSync(join(out, '128x128.png'), await at(128));
writeFileSync(join(out, '128x128@2x.png'), await at(256));
writeFileSync(join(out, 'icon.png'), await at(512));
writeFileSync(join(out, 'icon.ico'), ico(await Promise.all([16, 24, 32, 48, 64, 256].map(async (px) => [px, await at(px)]))));
writeFileSync(join(out, 'tray.png'), await c.render(TRAY, 36));
// The same glyph for the Windows tray, which the app turns white on a dark taskbar (shell.rs).
writeFileSync(join(out, 'tray-windows.png'), await c.render(TRAY, 32));
writeFileSync(join(out, 'taskbar-dark.png'), await c.render(TASKBAR(TRI(SLATE)), 64));
writeFileSync(join(out, 'taskbar-light.png'), await c.render(TASKBAR({ ...TRI(PAPER), ink: SLATE.ink }), 64));
// The light-mode Dock icon the app switches to (icon.png is the dark one).
writeFileSync(join(out, 'icon-light.png'), await c.render(SOURCES['app-light.svg'], 512));
await c.close();
console.log('icons written to', out);
