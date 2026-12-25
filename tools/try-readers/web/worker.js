// Fetches the byte ranges the readers ask for and answers with decoded blocks.
let reader = null, source = null, gen = 0, queue = [], running = false, stats = null, ready, facts = null, current = null;
const send = (m, move) => postMessage({ gen, stats: stats && { ...stats }, ...m }, move || []);
const GAP = 16384;

async function range(at, len) {
  stats.requests++; stats.bytes += len;
  if (source.file) return new Uint8Array(await source.file.slice(at, at + len).arrayBuffer());
  if (source.parts) {
    // A sample file's first bytes may be in the page itself; its pieces follow them.
    const out = new Uint8Array(len), skip = source.head.length;
    if (at < skip) out.set(source.head.subarray(at, Math.min(skip, at + len)));
    if (at + len <= skip) return out;
    const from = Math.max(at, skip) - skip, to = at + len - skip;
    await Promise.all(Array.from({ length: Math.floor((to - 1) / source.block) - Math.floor(from / source.block) + 1 }, async (_, k) => {
      const i = Math.floor(from / source.block) + k, piece = await part(i), start = i * source.block;
      const a = Math.max(from, start), b = Math.min(to, start + piece.length); out.set(piece.subarray(a - start, b - start), a + skip - at);
    }));
    return out;
  }
  const r = await fetch(source.url, { headers: { Range: `bytes=${at}-${at + len - 1}` } });
  if (r.status !== 206) throw new Error(r.ok ? 'That server ignores range requests, so the file can\'t be read in place.' : `The server answered ${r.status} for that address.`);
  if (!source.length) { const total = r.headers.get('Content-Range')?.split('/')[1]; if (total > 0) source.length = +total; }
  return new Uint8Array(await r.arrayBuffer());
}
const parts = new Map();
function part(i) {
  const key = source.parts + i; let p = parts.get(key);
  if (!p) { p = fetch(source.parts + String(i).padStart(3, '0') + '.bin').then(async r => { if (!r.ok) throw new Error(`A piece of the sample file didn't load (${r.status}).`); return new Uint8Array(await r.arrayBuffer()); }); parts.set(key, p); p.catch(() => parts.delete(key)); if (parts.size > 12) parts.delete(parts.keys().next().value); }
  return p;
}
async function length() {
  if (source.file) return source.file.size;
  if (source.length) return source.length;
  // Content-Range isn't readable on every bucket, so ask with HEAD too.
  let r; try { r = await fetch(source.url, { method: 'HEAD' }); } catch { r = null; }
  const n = r?.ok ? +r.headers.get('Content-Length') : 0; return n || 0;
}
async function get(need) {
  need = need.map(([a, n]) => [a, a + n]).sort((p, q) => p[0] - q[0]);
  const runs = []; for (const [a, b] of need) { const l = runs.at(-1); if (l && a <= l[1] + GAP) l[1] = Math.max(l[1], b); else runs.push([a, b]); }
  let at = 0; await Promise.all(Array.from({ length: Math.min(6, runs.length) }, async () => { while (at < runs.length) { const [a, b] = runs[at++]; reader.put(a, await range(a, b - a)); } }));
}
async function until(call) {
  for (let i = 0; i < 2000; i++) { const r = JSON.parse(call()); if (!r.need) return r; await get(r.need); if (i % 4 === 3) send({ t: 'progress' }); }
  throw new Error('The file needs too many small reads.');
}
async function open(m) {
  gen = m.gen; source = m.source; queue = []; stats = { bytes: 0, requests: 0 };
  let n; try { n = await length(); } catch { n = 0; }
  reader?.free(); reader = new wasm_bindgen.Reader(n);
  try { const info = facts = await until(() => reader.open()); if (m.gen === gen) { info.length = source.length || n; send({ t: 'opened', info }); } }
  catch (e) { throw source.url && e instanceof TypeError ? new Error('The browser blocked that address. On claude.ai pages can\'t fetch other sites: use the downloaded copy of this page. In the copy, the server must allow web pages (CORS).') : e; }
}
async function block(a) {
  await until(() => reader.jp2_need(a.x, a.y, a.w, a.h, a.r));
  const t = performance.now(), b = reader.jp2_block(a.x, a.y, a.w, a.h, a.r), ms = performance.now() - t, rgba = b.rgba();
  send({ t: 'block', key: a.key, w: b.width, h: b.height, rgba: rgba.buffer, hash: b.hash, ms }, [rgba.buffer]); b.free();
}
async function slice(m) {
  await until(() => reader.nc_need(m.name, m.at));
  const t = performance.now(), s = reader.nc_slice(m.name, m.at), ms = performance.now() - t, values = s.values();
  const lat = s.lat(), lon = s.lon();
  send({ t: 'slice', name: m.name, at: m.at, w: s.width, h: s.height, values, lat: lat.length ? lat : null, lon: lon.length ? lon : null, lo: s.lo, hi: s.hi, flip: s.flip, label: s.label, hash: s.hash, ms }, [values.buffer]); s.free();
}
async function run() {
  if (running) return; running = true;
  try { while (queue.length) { const m = queue.shift(); try { await ready; if (m.t === 'open') await open(m); else if (m.gen !== gen) continue; else if (m.t === 'slice') await slice(m); else { current = m.key; try { await block(m); } finally { current = null; } } } catch (e) { queue = queue.filter(q => q.t === 'open'); send({ t: 'error', text: String(e?.message || e) }); } } } finally { running = false; }
}
onmessage = ({ data: m }) => {
  if (m.t === 'init') { ready = wasm_bindgen({ module_or_path: m.wasm }); return; }
  if (m.t === 'open') queue = [m];
  else if (m.t === 'blocks') queue = queue.filter(q => q.t !== 'block').concat(m.ask.filter(a => a.key !== current).map(a => ({ ...a, t: 'block', gen: m.gen })));
  else queue.push(m);
  run();
};
