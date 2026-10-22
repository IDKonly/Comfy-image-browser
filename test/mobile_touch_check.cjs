// Drives the phone page in headless Chrome with REAL touch input (CDP Input.dispatchTouchEvent goes
// through the browser's own gesture pipeline, so native scrolling, touch-action and passive
// listeners behave as on a phone), then reports what happened. Also measures memory over a long
// session. Not a unit test: a check to run by hand against the mock server or the real one.
//
//   node test/mobile_touch_check.cjs --base http://127.0.0.1:4883 --suite gestures
//   node test/mobile_touch_check.cjs --base http://127.0.0.1:4883 --suite memory
//   node test/mobile_touch_check.cjs --base http://localhost:4399 --suite live
//   node test/mobile_touch_check.cjs --base http://localhost:4399 --suite features
//
// Node 22+ (global WebSocket). Chrome or Edge at the usual install path, or CHROME=<exe>.
const { spawn, execFileSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const args = process.argv.slice(2);
const opt = (name, def) => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : def; };
const BASE = opt('--base', 'http://localhost:4399');
const SUITE = opt('--suite', 'gestures');
const PORT = 9333 + Math.floor(Math.random() * 500);
const W = 412, H = 915;

const CHROME = process.env.CHROME || [
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
].find(p => fs.existsSync(p));

const sleep = ms => new Promise(r => setTimeout(r, ms));

async function launch() {
  const profile = fs.mkdtempSync(path.join(os.tmpdir(), 'cv-touch-'));
  const proc = spawn(CHROME, [
    '--headless=new', '--remote-debugging-port=' + PORT, '--user-data-dir=' + profile,
    '--no-first-run', '--no-default-browser-check', '--window-size=' + W + ',' + H, 'about:blank'
  ], { stdio: 'ignore' });
  for (let i = 0; i < 50; i++) {
    try { await (await fetch('http://127.0.0.1:' + PORT + '/json/version')).json(); break; }
    catch (e) { await sleep(200); }
  }
  const targets = await (await fetch('http://127.0.0.1:' + PORT + '/json')).json();
  const page = targets.find(t => t.type === 'page');
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise(r => ws.addEventListener('open', r, { once: true }));
  let id = 0;
  const pending = new Map();
  const listeners = [];
  ws.addEventListener('message', ev => {
    const m = JSON.parse(ev.data);
    if (m.id && pending.has(m.id)) {
      const { resolve, reject } = pending.get(m.id);
      pending.delete(m.id);
      m.error ? reject(new Error(m.error.message)) : resolve(m.result);
    } else if (m.method) listeners.forEach(l => l(m));
  });
  const send = (method, params) => new Promise((resolve, reject) => {
    const n = ++id;
    pending.set(n, { resolve, reject });
    ws.send(JSON.stringify({ id: n, method, params: params || {} }));
  });
  return { proc, profile, send, on: l => listeners.push(l), close: () => { try { ws.close(); } catch (e) {} proc.kill(); } };
}

/** Private memory of this Chrome instance's processes, in MB, total and by process type. */
function chromeMemoryMB(profile) {
  try {
    const needle = profile.replace(/'/g, "''");
    const out = execFileSync('powershell', ['-NoProfile', '-Command',
      "Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -like '*" + needle + "*' } | ForEach-Object { " +
      "$t = if ($_.CommandLine -match '--type=([a-z-]+)') { $matches[1] } else { 'browser' }; " +
      "if ($_.CommandLine -match 'utility-sub-type=[a-z_.]*\\.([a-z_]+)') { $t = $t + ':' + $matches[1] }; " +
      "$t + ' ' + $_.PrivatePageCount }"
    ]).toString().trim().split(/\r?\n/);
    const by = {};
    let total = 0;
    out.forEach(line => { const [t, v] = line.trim().split(' '); const mb = parseInt(v, 10) / 1048576; by[t] = Math.round((by[t] || 0) + mb); total += mb; });
    return { total: Math.round(total), by };
  } catch (e) { return { total: -1 }; }
}

async function main() {
  if (!CHROME) throw new Error('No Chrome/Edge found; set CHROME=<exe>');
  const b = await launch();
  const { send } = b;
  const errors = [];
  b.on(m => {
    if (m.method === 'Runtime.exceptionThrown') errors.push(m.params.exceptionDetails.exception?.description || m.params.exceptionDetails.text);
    if (m.method === 'Runtime.consoleAPICalled' && m.params.type === 'error') errors.push(m.params.args.map(a => a.value || a.description).join(' '));
  });
  await send('Runtime.enable');
  await send('Performance.enable');
  await send('Emulation.setDeviceMetricsOverride', { width: W, height: H, deviceScaleFactor: 2.625, mobile: true });
  await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await send('Emulation.setUserAgentOverride', { userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Mobile Safari/537.36' });

  const evaluate = async (expr) => {
    const r = await send('Runtime.evaluate', { expression: '(async () => { ' + expr + ' })()', awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  };
  const touch = (type, points) => send('Input.dispatchTouchEvent', {
    type, touchPoints: points.map((p, i) => ({ x: p[0], y: p[1], id: i, radiusX: 4, radiusY: 4, force: 1 }))
  });
  const drag = async (from, to, ms, holdMs) => {
    await touch('touchStart', [from]);
    if (holdMs) await sleep(holdMs);
    const steps = Math.max(4, Math.round(ms / 16));
    for (let i = 1; i <= steps; i++) {
      await touch('touchMove', [[from[0] + (to[0] - from[0]) * i / steps, from[1] + (to[1] - from[1]) * i / steps]]);
      await sleep(ms / steps);
    }
    await touch('touchEnd', []);
  };
  const tap = async (p) => { await touch('touchStart', [p]); await sleep(60); await touch('touchEnd', []); };
  const metrics = async () => {
    const m = Object.fromEntries((await send('Performance.getMetrics')).metrics.map(x => [x.name, x.value]));
    const mem = chromeMemoryMB(b.profile);
    return { heapMB: Math.round(m.JSHeapUsedSize / 1048576 * 10) / 10, nodes: m.Nodes, listeners: m.JSEventListeners, processMB: mem.total, byProcess: mem.by };
  };
  const gc = () => send('HeapProfiler.collectGarbage').catch(() => {});
  const waitFor = async (expr, ms) => {
    const t0 = Date.now();
    while (Date.now() - t0 < (ms || 10000)) { if (await evaluate('return !!(' + expr + ')')) return Date.now() - t0; await sleep(100); }
    return -1;
  };
  /** Centre of a visible tile (not under the header/bar), in viewport px. */
  const tileAt = async (n) => evaluate(`
    const top = document.getElementById('gridScroll').getBoundingClientRect().top + 30;
    const t = [...document.querySelectorAll('.tile')].map(t => [t, t.getBoundingClientRect()])
      .filter(([t, r]) => r.top > top && r.bottom < ${H} - 120).sort((a, b) => a[1].top - b[1].top || a[1].left - b[1].left)[${n}];
    return t && { x: Math.round(t[1].left + t[1].width / 2), y: Math.round(t[1].top + t[1].height / 2), path: t[0].dataset.path };`);

  const state = await (await fetch(BASE + '/api/state')).json();
  const folder = state.authorizedFolders[0];
  const results = { base: BASE, suite: SUITE, folder: folder };
  // Positions are remembered per folder; start each run from the top.
  await send('Page.navigate', { url: BASE + '/' });
  await sleep(800);
  await evaluate("localStorage.clear(); localStorage.setItem('cv_hide_install_hint', '1'); return 1");
  await send('Page.navigate', { url: BASE + '/#/grid?p=' + encodeURIComponent(folder) });
  results.firstThumbsMs = await waitFor("document.querySelectorAll('.tile-img.loaded').length >= 12", 30000);
  results.visibleThumbsMs = await waitFor(`[...document.querySelectorAll('.tile')].filter(t => t.getBoundingClientRect().top < ${H}).every(t => t.querySelector('.tile-img.loaded'))`, 60000);

  if (SUITE === 'gestures') {
    const g = {};
    // 1. A flick scrolls natively and selects nothing.
    const st0 = await evaluate("return document.getElementById('gridScroll').scrollTop");
    await drag([200, 700], [200, 250], 120);
    await sleep(700);
    g.flick = await evaluate(`return { scrolled: document.getElementById('gridScroll').scrollTop - ${st0},
      selected: document.querySelectorAll('.tile.selected').length, view: location.hash.slice(2, 6) }`);

    // 2. Tap opens the viewer on that image; Back returns.
    let t = await tileAt(1);
    await tap([t.x, t.y]);
    await sleep(900);
    g.tap = await evaluate(`const p = [...document.querySelectorAll('.feed-post')].find(p => Math.abs(p.getBoundingClientRect().top - document.getElementById('feedContainer').getBoundingClientRect().top) < 5);
      return { view: location.hash.slice(2, 6), sameImage: !!p && p.dataset.path === ${JSON.stringify(t.path)} }`);
    await evaluate('history.back(); return 1');
    await sleep(700);
    g.back = await evaluate("return location.hash.slice(2, 6)");

    // 3. Long-press, then drag down across tiles: selects a run, does not scroll.
    t = await tileAt(0);
    const stBefore = await evaluate("return document.getElementById('gridScroll').scrollTop");
    await drag([t.x, t.y], [t.x, t.y + 420], 500, 650);
    await sleep(200);
    g.longPressDrag = await evaluate(`return { selected: document.querySelectorAll('.tile.selected').length,
      scrolledDuringPaint: document.getElementById('gridScroll').scrollTop - ${stBefore},
      bar: document.getElementById('gridBar').innerText.split('\\n')[0] }`);

    // 4. While selecting, a quick tap toggles one more; a plain flick still scrolls.
    t = await tileAt(2);
    const selBefore = await evaluate("return document.querySelectorAll('.tile.selected').length");
    const wasSelected = await evaluate(`return [...document.querySelectorAll('.tile')].find(x => x.dataset.path === ${JSON.stringify(t.path)}).classList.contains('selected')`);
    await tap([t.x, t.y]);
    await sleep(150);
    g.selectTap = { before: selBefore, after: await evaluate("return document.querySelectorAll('.tile.selected').length"), wasSelected };
    const st2 = await evaluate("return document.getElementById('gridScroll').scrollTop");
    await drag([200, 700], [200, 300], 120);
    await sleep(600);
    g.selectFlick = await evaluate(`return { scrolled: document.getElementById('gridScroll').scrollTop - ${st2}, selected: document.querySelectorAll('.tile.selected').length }`);
    await evaluate("document.querySelector('#gridBar .bar-btn.ghost').click(); return 1");

    // 5. Cull: a tap Keeps, a second Trashes, a third clears. Scrolling must imply nothing
    //    — the mode used to count everything flicked past as kept.
    await evaluate("document.getElementById('dockCullBtn').click(); return 1");
    await sleep(100);
    const entered = await evaluate("return document.querySelectorAll('.tile.kept, .tile.marked').length");
    const tile0 = await tileAt(0);
    // Read the tile under the finger, not the first in the DOM: the grid is a masonry of
    // recycled tiles, so document order is not screen order.
    const markAt = (x, y) => evaluate(`const t = document.elementFromPoint(${x}, ${y}).closest('.tile');
      return t.classList.contains('kept') ? 'keep' : t.classList.contains('marked') ? 'trash' : 'none'`);
    const cycle = [];
    for (let i = 0; i < 3; i++) {
      await tap([tile0.x, tile0.y]); await sleep(140);
      cycle.push(await markAt(tile0.x, tile0.y));
    }
    const tile3 = await tileAt(3);
    await tap([tile3.x, tile3.y]); await sleep(140);
    const marksBeforeFlick = await evaluate("return document.querySelectorAll('.tile.kept, .tile.marked').length");
    await drag([200, 650], [200, 350], 200);
    await sleep(700);
    g.cull = await evaluate(`return { enteredWithMarks: ${entered}, cycle: ${JSON.stringify(cycle)},
      marksBeforeFlick: ${marksBeforeFlick},
      marksAfterFlick: document.querySelectorAll('.tile.kept, .tile.marked').length,
      bar: document.getElementById('gridBar').innerText.replace(/\\n/g, ' | ') }`);
    await evaluate("document.getElementById('dockCullBtn').click(); return 1");

    // 6. Pinch: spread two fingers -> fewer columns; squeeze -> more.
    const cols = () => evaluate("return document.querySelector('[data-cols].on').dataset.cols");
    g.pinch = { start: await cols() };
    await touch('touchStart', [[180, 450], [230, 450]]);
    for (let i = 1; i <= 10; i++) { await touch('touchMove', [[180 - i * 12, 450], [230 + i * 12, 450]]); await sleep(16); }
    await touch('touchEnd', []);
    await sleep(300);
    g.pinch.afterSpread = await cols();
    await touch('touchStart', [[80, 450], [330, 450]]);
    for (let i = 1; i <= 10; i++) { await touch('touchMove', [[80 + i * 11, 450], [330 - i * 11, 450]]); await sleep(16); }
    await touch('touchEnd', []);
    await sleep(300);
    g.pinch.afterSqueeze = await cols();
    g.pinch.pageZoom = await evaluate("return visualViewport.scale");
    results.gestures = g;
  }

  if (SUITE === 'features') {
    // Order, position, scrubber, seen rings and the swipe layer, by touch.
    const f = {};
    const counter = () => evaluate("return document.getElementById('counter').textContent");
    const firstPath = () => evaluate(`const t = [...document.querySelectorAll('.tile')].map(t => [t, t.getBoundingClientRect()])
      .sort((a, b) => a[1].top - b[1].top || a[1].left - b[1].left)[0]; return t && t[0].dataset.path`);
    const listed = async sort => (await (await fetch(BASE + '/api/images?folder=' + encodeURIComponent(folder) + '&limit=1&sort=' + sort)).json()).images[0].path;
    const ringed = () => evaluate(`const v = [...document.querySelectorAll('.tile')].filter(t => { const r = t.getBoundingClientRect(); return r.bottom > 80 && r.top < ${H}; });
      return v.filter(t => t.classList.contains('unseen')).length + '/' + v.length`);
    const setOrder = async s => { await evaluate(`const p = document.getElementById('gridSort'); p.value = '${s}'; p.dispatchEvent(new Event('change')); return 1`); await sleep(1500); };

    // Seen: a fresh phone rings everything; the first screen, looked at and scrolled away from, is not.
    f.seen = { fresh: await ringed() };
    await sleep(1000);
    for (let i = 0; i < 2; i++) { await drag([200, 780], [200, 250], 700); await sleep(300); }
    for (let i = 0; i < 4; i++) { await drag([200, 200], [200, 800], 500); await sleep(200); }
    await sleep(500);
    f.seen.backAtTop = await ringed();

    // Order: oldest first by default; newest first puts the newest at the top.
    f.order = { picker: await evaluate("return document.getElementById('gridSort').value"), firstIsOldest: (await firstPath()) === await listed('mtime') };
    await setOrder('mtime_desc');
    f.order.newestAtTop = (await firstPath()) === await listed('mtime_desc');
    f.order.remembered = await evaluate("return localStorage.getItem('cv_order')");
    await setOrder('mtime');

    // Position in the whole folder while scrolling; the scrubber shows, then fades.
    await drag([200, 700], [200, 400], 150);
    await sleep(200);
    f.position = { counter: await counter(), scrubber: await evaluate("return document.getElementById('gridScrub').classList.contains('show')") };
    await sleep(1900);
    f.position.fadedAfterIdle = await evaluate("return !document.getElementById('gridScrub').classList.contains('show')");

    // Scrubber: the thumb dragged to the middle opens the grid there.
    await drag([200, 700], [200, 620], 100);
    await sleep(200);
    const thumb = await evaluate("const r = document.getElementById('scrubThumb').getBoundingClientRect(); return [Math.round(r.left + r.width / 2), Math.round(r.top + r.height / 2)]");
    const mid = await evaluate("const r = document.getElementById('gridScrub').getBoundingClientRect(); return Math.round(r.top + r.height / 2)");
    await drag(thumb, [thumb[0], mid], 400);
    await sleep(1800);
    f.scrub = { counter: await counter() };

    // Viewer: nothing over the picture at rest; a drag uncovers Keep behind it, arming past the line.
    const t = await tileAt(0);
    await tap([t.x, t.y]);
    await sleep(1200);
    f.swipe = { overlaysAtRest: await evaluate("return document.querySelectorAll('.swipe-hint, .status-overlay').length"),
      layerAtRest: await evaluate("return getComputedStyle(document.getElementById('swipeUnder')).opacity") };
    const total0 = (await (await fetch(BASE + '/api/images?folder=' + encodeURIComponent(folder) + '&limit=1')).json()).total;
    await touch('touchStart', [[150, 450]]);
    for (let i = 1; i <= 8; i++) { await touch('touchMove', [[150 + i * 7, 452]]); await sleep(16); }
    f.swipe.partway = await evaluate("const u = document.getElementById('swipeUnder'); return u.className + ' @' + (+u.style.opacity).toFixed(2)");
    for (let i = 1; i <= 8; i++) { await touch('touchMove', [[206 + i * 10, 454]]); await sleep(16); }
    f.swipe.pastTheLine = await evaluate("return document.getElementById('swipeUnder').className");
    await touch('touchEnd', []);
    await sleep(900);
    f.swipe.kept = { toast: await evaluate("return [...document.querySelectorAll('.toast-msg')].map(t => t.textContent).pop()"),
      folderShrankBy: total0 - (await (await fetch(BASE + '/api/images?folder=' + encodeURIComponent(folder) + '&limit=1')).json()).total };
    await evaluate("document.querySelector('.toast .toast-action').click(); return 1");
    await sleep(900);
    f.swipe.undone = (await (await fetch(BASE + '/api/images?folder=' + encodeURIComponent(folder) + '&limit=1')).json()).total === total0;
    results.features = f;
  }

  if (SUITE === 'live') {
    const l = {};
    await evaluate("document.getElementById('liveBtn').click(); return 1");
    await sleep(900);
    await fetch(BASE + '/mock/add?n=2');
    await sleep(600);
    l.opened = await evaluate("return { view: location.hash.slice(2, 6), status: document.getElementById('counter').innerText, name: document.getElementById('liveName').textContent }");
    // Tap pauses; tap again resumes.
    await tap([200, 400]); await sleep(150);
    l.paused = await evaluate("return !document.getElementById('livePaused').classList.contains('hidden')");
    await tap([200, 400]); await sleep(150);
    l.resumed = await evaluate("return document.getElementById('livePaused').classList.contains('hidden')");
    // Swipe left on the slide: trash.
    const name = await evaluate("return document.getElementById('liveName').textContent");
    const total0 = (await (await fetch(BASE + '/api/images?folder=' + encodeURIComponent(folder) + '&limit=1')).json()).total;
    await drag([300, 450], [60, 460], 180);
    await sleep(800);
    const total1 = (await (await fetch(BASE + '/api/images?folder=' + encodeURIComponent(folder) + '&limit=1')).json()).total;
    l.swipeTrash = { name, folderShrankBy: total0 - total1, toast: await evaluate("return [...document.querySelectorAll('.toast-msg')].map(t => t.textContent)"), paused: await evaluate("return !document.getElementById('livePaused').classList.contains('hidden')") };
    // A vertical drag on the slide is not a swipe.
    await drag([200, 300], [210, 650], 200);
    await sleep(300);
    l.verticalDrag = { folderShrank: total1 - (await (await fetch(BASE + '/api/images?folder=' + encodeURIComponent(folder) + '&limit=1')).json()).total };
    l.wakeLock = await evaluate("return { secure: isSecureContext, api: 'wakeLock' in navigator }");
    results.live = l;
  }

  if (SUITE === 'viewer') {
    // Flick through the viewer and record, per flick, which posts exist and where we are.
    const t = await tileAt(0);
    await tap([t.x, t.y]);
    await sleep(1200);
    const trace = [];
    const n = parseInt(opt('--flicks', '80'), 10);
    const back = parseInt(opt('--back', '0'), 10);
    for (let i = 1; i <= n + back; i++) {
      if (i <= n) await drag([200, 760], [200, 260], 70);
      else await drag([200, 260], [200, 760], 70);   // then back up again
      if (args.includes('--act') && i <= n && i % 5 === 0) {
        // Keep whatever is on screen, and let its undo lapse on the next flicks.
        await sleep(400);
        await evaluate(`const c = document.getElementById('feedContainer');
          const p = [...c.querySelectorAll('.feed-post')].find(p => p.style.display !== 'none' && Math.abs(p.getBoundingClientRect().top - c.getBoundingClientRect().top) < 40);
          if (p) p.querySelector('.action-btn.keep').click(); return 1`);
      }
      await sleep(parseInt(opt('--gap', '220'), 10));
      trace.push(await evaluate(`const c = document.getElementById('feedContainer');
        const posts = [...c.querySelectorAll('.feed-post')];
        const idx = posts.map(p => +p.dataset.index);
        const cur = posts.find(p => Math.abs(p.getBoundingClientRect().top - c.getBoundingClientRect().top) < 40);
        return ${i} + ' ' + document.getElementById('counter').textContent + ' onScreen=' + (cur ? cur.dataset.index : '-') +
          ' posts=' + posts.length + ' [' + Math.min(...idx) + '..' + Math.max(...idx) + '] top=' + Math.round(c.scrollTop) + '/' + (c.scrollHeight - c.clientHeight)`));
    }
    results.viewer = trace;
    results.viewerBroken = await evaluate("return document.querySelectorAll('.feed-post .post-error').length");
  }

  if (SUITE === 'actions') {
    // Classification from the grid, by touch, checked against the folder itself (mock server).
    const a = {};
    const total = async () => (await (await fetch(BASE + '/api/images?folder=' + encodeURIComponent(folder) + '&limit=1')).json()).total;
    const counter = () => evaluate("return document.getElementById('counter').textContent");
    const click = sel => evaluate(`[...document.querySelectorAll('${sel}')].pop().click(); return 1`);
    const clickText = (sel, text) => evaluate(`[...document.querySelectorAll('${sel}')].find(b => b.textContent.includes(${JSON.stringify(text)})).click(); return 1`);

    // Long-press + drag selects a run; Trash moves them; Undo brings them back.
    let t = await tileAt(0);
    const t0 = await total();
    await drag([t.x, t.y], [t.x, t.y + 420], 500, 650);
    await sleep(200);
    const selected = await evaluate("return document.querySelectorAll('.tile.selected').length");
    await clickText('#gridBar .bar-btn', 'Trash');
    await sleep(800);
    a.selectTrash = { selected, folderShrankBy: t0 - await total(), counter: await counter(),
      tileGone: await evaluate(`return ![...document.querySelectorAll('.tile')].some(x => x.dataset.path === ${JSON.stringify(t.path)})`) };
    await click('.toast .toast-action');
    await sleep(800);
    a.undo = { folderBack: (await total()) === t0, counter: await counter(),
      tileBack: await evaluate(`return [...document.querySelectorAll('.tile')].some(x => x.dataset.path === ${JSON.stringify(t.path)})`) };

    // Cull: one Keep and one Trash, applied together — one undo reverts both.
    await evaluate("document.getElementById('dockCullBtn').click(); return 1");
    await sleep(100);
    const tileK = await tileAt(1);
    await tap([tileK.x, tileK.y]); await sleep(140);                                 // one tap: Keep
    const tileT = await tileAt(4);
    await tap([tileT.x, tileT.y]); await sleep(140);
    await tap([tileT.x, tileT.y]); await sleep(140);                                 // two taps: Trash
    const bar = await evaluate("return document.getElementById('gridBar').innerText.replace(/\\n/g, ' | ')");
    const m = /Apply (\d+)/.exec(bar);
    const c0 = await total();
    await clickText('#gridBar .bar-btn', 'Apply');
    await sleep(900);
    a.cull = { bar, folderShrankBy: c0 - await total(), expected: m ? +m[1] : null,
      stillCulling: await evaluate("return document.getElementById('dockCullBtn').classList.contains('cull-on')"),
      toast: await evaluate("return [...document.querySelectorAll('.toast-msg')].map(t => t.textContent).pop()") };
    await click('.toast .toast-action');
    await sleep(900);
    a.cullUndo = { folderBack: (await total()) === c0 };
    await evaluate("document.getElementById('dockCullBtn').click(); return 1");

    // Viewer round trip: keep there, come back to the same place without that tile.
    await drag([200, 700], [200, 300], 150);
    await sleep(700);
    t = await tileAt(1);
    const before = t.y;
    await tap([t.x, t.y]);
    await sleep(1000);
    await evaluate(`const c = document.getElementById('feedContainer');
      const p = [...c.querySelectorAll('.feed-post')].find(p => p.dataset.path === ${JSON.stringify(t.path)});
      p.querySelector('.action-btn.keep').click(); return 1`);
    await sleep(700);
    await evaluate("document.getElementById('backBtn').click(); return 1");
    await sleep(900);
    const next = await tileAt(1);
    a.viewerRoundTrip = { view: await evaluate("return location.hash.slice(2, 6)"),
      keptTileGone: await evaluate(`return ![...document.querySelectorAll('.tile')].some(x => x.dataset.path === ${JSON.stringify(t.path)})`),
      sameSpot: next && Math.abs(next.y - before) < 400 };
    results.actions = a;
  }

  if (SUITE === 'gridlong') {
    // Down, up, down the whole grid: does memory keep climbing, or plateau once every image has
    // been seen (a cache at its budget), and does it come back down while idle?
    const samples = [];
    const pass = async (dir) => {
      for (let i = 0; i < 400; i++) {
        if (dir > 0) await drag([200, 780], [200, 180], 90); else await drag([200, 180], [200, 780], 90);
        await sleep(260);
        const done = await evaluate(`const sc = document.getElementById('gridScroll');
          return ${dir} > 0 ? (document.getElementById('gridEnd').textContent === 'End of folder' && sc.scrollHeight - sc.scrollTop - sc.clientHeight < 50) : sc.scrollTop < 5`);
        if (done) return i + 1;
      }
      return 400;
    };
    samples.push(Object.assign({ at: 'start' }, await metrics()));
    let f = await pass(1); await gc(); samples.push(Object.assign({ at: 'down #1 (' + f + ' flicks)' }, await metrics()));
    f = await pass(-1); await gc(); samples.push(Object.assign({ at: 'up (' + f + ' flicks)' }, await metrics()));
    await sleep(15000); await gc(); samples.push(Object.assign({ at: 'idle 15s at top' }, await metrics()));
    f = await pass(1); await gc(); samples.push(Object.assign({ at: 'down #2 (' + f + ' flicks)' }, await metrics()));
    await evaluate("document.dispatchEvent(new Event('visibilitychange')); return 1");
    await send('Page.navigate', { url: 'about:blank' }); await sleep(3000);
    samples.push(Object.assign({ at: 'page left (about:blank)' }, await metrics()));
    results.gridlong = samples.map(s => ({ at: s.at, nodes: s.nodes, processMB: s.processMB, gpuMB: s.byProcess && s.byProcess['gpu-process'], rendererMB: s.byProcess && s.byProcess.renderer }));
  }

  if (SUITE === 'memory') {
    // Scroll the whole grid with real flicks, sampling memory; then a long run in the viewer.
    const samples = [];
    await gc();
    samples.push(Object.assign({ at: 'grid start', tiles: await evaluate("return document.querySelectorAll('.tile').length") }, await metrics()));
    let atEnd = false, flicks = 0;
    const t0 = Date.now();
    while (!atEnd && flicks < 2000) {
      await drag([200, 780], [200, 180], 90);
      await sleep(260);
      flicks++;
      atEnd = await evaluate(`const sc = document.getElementById('gridScroll');
        return document.getElementById('gridEnd').textContent === 'End of folder' && sc.scrollHeight - sc.scrollTop - sc.clientHeight < 50`);
      if (flicks % 40 === 0) {
        await gc();
        samples.push(Object.assign({ at: 'grid flick ' + flicks, items: await evaluate("return document.getElementById('counter').textContent"),
          tiles: await evaluate("return document.querySelectorAll('.tile').length") }, await metrics()));
      }
    }
    await sleep(1500);
    await gc();
    samples.push(Object.assign({ at: 'grid end (' + flicks + ' flicks, ' + Math.round((Date.now() - t0) / 1000) + 's)',
      tiles: await evaluate("return document.querySelectorAll('.tile').length") }, await metrics()));

    // Is what the grid run left behind reclaimable cache, or held? Ask the browser to shed caches.
    await send('Memory.simulatePressureNotification', { level: 'critical' }).catch(() => {});
    await sleep(3000);
    await gc();
    samples.push(Object.assign({ at: 'grid end, after memory-pressure signal' }, await metrics()));

    // Viewer: open on the first tile and flick forward through posts.
    await evaluate("document.getElementById('gridScroll').scrollTop = 0; return 1");
    await sleep(1000);
    const t = await tileAt(0);
    await tap([t.x, t.y]);
    await sleep(1200);
    for (let i = 1; i <= 300; i++) {
      await drag([200, 760], [200, 260], 70);
      await sleep(i % 25 === 0 ? 1200 : 220);   // mostly rapid flicking, with the odd pause to look
      if (i % 100 === 0) {
        await gc();
        samples.push(Object.assign({ at: 'viewer flick ' + i, posts: await evaluate("return document.querySelectorAll('.feed-post').length"),
          counter: await evaluate("return document.getElementById('counter').textContent") }, await metrics()));
      }
    }
    await send('Memory.simulatePressureNotification', { level: 'critical' }).catch(() => {});
    await sleep(3000);
    await gc();
    samples.push(Object.assign({ at: 'viewer end, after memory-pressure signal', posts: await evaluate("return document.querySelectorAll('.feed-post').length") }, await metrics()));
    results.memory = samples;
  }

  results.errors = errors;
  console.log(JSON.stringify(results, null, 2));
  b.close();
  setTimeout(() => { try { fs.rmSync(b.profile, { recursive: true, force: true }); } catch (e) {} process.exit(0); }, 500);
}

main().catch(e => { console.error(e); process.exit(1); });
