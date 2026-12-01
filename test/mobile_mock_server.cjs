// Throwaway mock of the Rust mobile server, to debug mobile_index.html in a desktop browser.
//
// It fakes a folder big enough to page through (MOCK_TOTAL entries, 140 by default, backed by
// whatever real images are in screenshots/ or MOCK_IMG_DIR), and can grow on demand so the live
// feed and pull-to-refresh have something to find: GET /mock/add?n=3 appends 3 images and pushes
// them to every SSE subscriber. PORT (4399) and MOCK_HTML (another copy of the page, e.g. the
// committed one, to compare against) come from the environment too.
const http = require('http');
const fs = require('fs');
const path = require('path');

const ROOT = path.resolve(__dirname, '..');
const HTML = process.env.MOCK_HTML || path.join(ROOT, 'crates', 'mobile-core', 'src', 'mobile_index.html');
const IMG_DIR = process.env.MOCK_IMG_DIR ? path.resolve(process.env.MOCK_IMG_DIR) : path.join(ROOT, 'screenshots');
const MOCK_TOTAL = parseInt(process.env.MOCK_TOTAL || '140', 10);   // enough to need several pages
const NSFW_EVERY = 7;            // every Nth entry is "NSFW", to exercise SFW mode
const BASE_MTIME = Date.parse('2026-08-01T00:00:00Z');

// Typical SDXL output sizes, so the grid gets a realistic mix of tile shapes. The files served
// are screenshots of other sizes; the grid lays out by these numbers either way.
const DIMS = [[832, 1216], [1152, 896], [1024, 1024], [768, 1344], [832, 1216], [1216, 832]];
const real = fs.readdirSync(IMG_DIR).filter(f => /\.(png|jpe?g|webp)$/i.test(f));
let count = MOCK_TOTAL;          // grows via /mock/add
const subscribers = new Set();

/** Entry i of the fake folder. The real file it is served from is encoded in the name. */
function entry(i) {
  const name = 'mock_' + String(i).padStart(5, '0') + '__' + real[i % real.length];
  const [w, h] = DIMS[i % DIMS.length];
  return { path: path.join(IMG_DIR, name), name: name, mtime: BASE_MTIME + i * 60000, w: w, h: h };
}

function isNsfw(i) { return i % NSFW_EVERY === 0; }

// Keep/Trash move the file out of the folder, so the listing really does shrink and every later
// index really does shift — the condition offset-based paging used to fall apart under.
const classified = new Set();

/** The whole ordering, SFW filter applied — same contract as list_folder_images in Rust. */
function listing(sort, sfw) {
  const all = [];
  let hiddenNsfw = 0;
  for (let i = 0; i < count; i++) {
    if (classified.has(i)) continue;
    if (sfw && isNsfw(i)) { hiddenNsfw++; continue; }
    all.push(entry(i));
  }
  // Descending is ascending read backwards, as in list_folder_images.
  if (sort === 'mtime' || sort === 'mtime_desc') all.sort((a, b) => a.mtime - b.mtime);
  else all.sort((a, b) => a.name < b.name ? -1 : a.name > b.name ? 1 : 0);
  if (sort === 'mtime_desc' || sort === 'name_desc') all.reverse();
  return { all: all, hiddenNsfw: hiddenNsfw };
}

/** The mock's index for a path, so actions can remove the right entry. */
function indexOfPath(p) {
  const m = /mock_(\d{5})__/.exec(String(p || ''));
  return m ? parseInt(m[1], 10) : -1;
}

function send(res, code, type, body) {
  res.writeHead(code, { 'Content-Type': type, 'Access-Control-Allow-Origin': '*' });
  res.end(body);
}

const server = http.createServer((req, res) => {
  const u = new URL(req.url, 'http://localhost');
  const q = u.searchParams;

  if (u.pathname === '/') return send(res, 200, 'text/html', fs.readFileSync(HTML));

  if (u.pathname === '/api/state')
    return send(res, 200, 'application/json', JSON.stringify({
      authorizedFolders: [IMG_DIR], recentFolders: []
    }));

  if (u.pathname === '/api/subfolders') return send(res, 200, 'application/json', '[]');

  if (u.pathname === '/api/images') {
    const truthy = v => v === '1' || v === 'true';
    const { all, hiddenNsfw } = listing(q.get('sort'), truthy(q.get('sfw')));
    const total = all.length;
    const limit = Math.min(parseInt(q.get('limit') || '60', 10), 500);
    const find = v => {
      if (!v) return null;
      const i = all.findIndex(e => e.path.replace(/\\/g, '/') === v.replace(/\\/g, '/'));
      return i < 0 ? null : i;
    };
    const locateIndex = find(q.get('locate'));
    const afterIndex = find(q.get('after'));
    const beforeIndex = find(q.get('before'));
    let offset, end;
    if (truthy(q.get('tail'))) { offset = Math.max(0, total - limit); end = total; }
    else if (locateIndex != null) { offset = Math.max(0, locateIndex - 2); end = Math.min(offset + limit, total); }
    else if (afterIndex != null) { offset = Math.min(afterIndex + 1, total); end = Math.min(offset + limit, total); }
    else if (beforeIndex != null) { end = beforeIndex; offset = Math.max(0, end - limit); }
    else { offset = Math.min(parseInt(q.get('offset') || '0', 10), total); end = Math.min(offset + limit, total); }
    const askedAnchor = !!(q.get('after') || q.get('before'));
    return send(res, 200, 'application/json', JSON.stringify({
      total: total,
      offset: offset,
      images: all.slice(offset, end),
      locateIndex: locateIndex,
      hasMore: end < total,
      anchorFound: !askedAnchor || afterIndex != null || beforeIndex != null,
      hiddenNsfw: hiddenNsfw,
      hiddenUnknown: 0
    }));
  }

  // No resizing here: the real endpoint serves a 384px JPEG, the mock just proves the grid asks
  // for /api/thumb rather than /api/image.
  if (u.pathname === '/api/image' || u.pathname === '/api/thumb') {
    const p = q.get('path') || '';
    const m = /__([^\\/]+)$/.exec(p);
    const file = m ? m[1] : path.basename(p);
    try { return send(res, 200, 'image/png', fs.readFileSync(path.join(IMG_DIR, file))); }
    catch (e) { return send(res, 500, 'text/plain', 'read fail'); }
  }

  if (u.pathname === '/api/feed') {
    res.writeHead(200, {
      'Content-Type': 'text/event-stream',
      'Cache-Control': 'no-cache',
      'Connection': 'keep-alive',
      'Access-Control-Allow-Origin': '*'
    });
    const sub = { res: res, sfw: q.get('sfw') === '1' };
    subscribers.add(sub);
    req.on('close', () => subscribers.delete(sub));
    return;
  }

  // Test hook: grow the folder and announce it, the way a ComfyUI run would.
  if (u.pathname === '/mock/add') {
    const n = Math.max(1, parseInt(q.get('n') || '1', 10));
    const added = [];
    for (let k = 0; k < n; k++) {
      const i = count++;
      added.push({ i: i, e: entry(i) });
    }
    added.forEach(({ i, e }) => {
      subscribers.forEach(sub => {
        if (sub.sfw && isNsfw(i)) return;   // the Rust side judges before streaming; so do we
        sub.res.write('event: new-image\ndata: ' + JSON.stringify(e) + '\n\n');
      });
    });
    return send(res, 200, 'application/json', JSON.stringify({ count: count, added: n }));
  }

  if (u.pathname === '/api/action' && req.method === 'POST') {
    let b = '';
    req.on('data', c => b += c);
    req.on('end', () => {
      let body = {};
      try { body = JSON.parse(b); } catch (e) {}
      const apply = p => {
        const i = indexOfPath(p);
        if (i < 0) return false;
        if (body.action === 'keep' || body.action === 'trash') classified.add(i);
        else if (body.action === 'undo') classified.delete(i);
        return true;
      };
      if (Array.isArray(body.paths)) {
        const out = { done: [], failed: [] };
        body.paths.forEach(p => apply(p) ? out.done.push(p) : out.failed.push({ path: p, error: 'unknown path' }));
        console.log('batch', body.action, out.done.length, '(folder now', count - classified.size, 'images)');
        return send(res, 200, 'application/json', JSON.stringify(out));
      }
      const i = indexOfPath(body.path);
      apply(body.path);
      console.log('action', body.action, i, '(folder now', count - classified.size, 'images)');
      send(res, 200, 'text/plain', 'ok');
    });
    return;
  }
  send(res, 404, 'text/plain', 'nope');
});
const PORT = parseInt(process.env.PORT || '4399', 10);
server.listen(PORT, () => console.log('mock mobile server on http://localhost:' + PORT + ' (grow: /mock/add?n=3)'));
