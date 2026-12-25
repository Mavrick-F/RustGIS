// The try-it page: a map view drawn from blocks that a worker decodes with RustGIS's own readers.
{
const $ = id => document.getElementById(id);
const canvas = $('map'), ctx = canvas.getContext('2d');
const BLOCK = 512, KEEP = 160;
let info = null, view = { s: 1, x: 0, y: 0 }, blocks = new Map(), wanted = new Set(), gen = 0, refs = null, sheet = null, step = 0;
let stats = { bytes: 0, requests: 0, same: 0, differ: 0, ms: 0, pixels: 0 }, busy = 0, variable = null, playing = 0, failed = false;

const workerCode = document.getElementById('glue').textContent + '\n' + document.getElementById('worker').textContent;
const worker = new Worker(URL.createObjectURL(new Blob([workerCode], { type: 'text/javascript' })));
const wasm = Uint8Array.from(atob(document.getElementById('wasm').textContent.trim()), c => c.charCodeAt(0));
worker.postMessage({ t: 'init', wasm });
worker.onerror = e => say('The reader stopped: ' + e.message, true);

const size = n => n >= 1e6 ? (n / 1e6).toFixed(n >= 1e7 ? 1 : 2) + ' MB' : n >= 1e3 ? Math.round(n / 1e3) + ' KB' : n + ' bytes';
const say = (text, bad) => { $('status').textContent = text; $('status').classList.toggle('bad', !!bad); };

function open(source, label, reference) {
  gen++; info = null; failed = false; blocks.clear(); wanted.clear(); refs = reference || null; sheet = null; step = 0; stop();
  stats = { bytes: 0, requests: 0, same: 0, differ: 0, ms: 0, pixels: 0 };
  $('name').textContent = label; $('variables').hidden = true; $('steps').hidden = true; $('hover').textContent = ''; heard.clear(); warn([]);
  say('Reading the header…'); count();
  worker.postMessage({ t: 'open', gen, source });
}

worker.onmessage = ({ data: m }) => {
  if (m.gen !== undefined && m.gen !== gen) return;
  if (m.stats) { stats.bytes = m.stats.bytes; stats.requests = m.stats.requests; }
  if (m.t === 'progress' && !stats.pixels) say(`Finding the image’s tiles… ${stats.requests} reads`);
  if (m.t === 'opened') { info = m.info; opened(); }
  if (m.notes) warn(m.notes.split('\n'));
  if (m.t === 'block') {
    wanted.delete(m.key); stats.ms += m.ms; stats.pixels += m.w * m.h;
    const c = new OffscreenCanvas(m.w, m.h); c.getContext('2d').putImageData(new ImageData(new Uint8ClampedArray(m.rgba), m.w, m.h), 0, 0);
    blocks.set(m.key, { c, used: performance.now() }); compare(refs?.blocks?.[m.key], m.hash);
    if (blocks.size > KEEP) for (const [k] of [...blocks].sort((a, b) => a[1].used - b[1].used).slice(0, 30)) blocks.delete(k);
    draw();
  }
  if (m.t === 'slice') {
    busy = 0; stats.ms += m.ms; stats.pixels += m.w * m.h; sheet = m; paint();
    compare(refs?.variable === m.name ? refs.steps?.[m.at] : null, m.hash);
    say(''); draw(); if (m.at !== step) ask(); else if (playing) setTimeout(next, 120);
  }
  if (m.t === 'error') { busy = 0; failed = true; stop(); say(m.text, true); }
  count();
};

function compare(want, got) { if (want) stats[want === got ? 'same' : 'differ']++; }

function count() {
  const total = info?.length || 0;
  $('read').textContent = size(stats.bytes); $('of').textContent = total ? 'of ' + size(total) : 'of the file';
  $('bar').style.width = total ? Math.min(100, Math.max(.4, stats.bytes / total * 100)) + '%' : 0;
  $('requests').textContent = stats.requests; $('speed').textContent = stats.ms ? Math.round(stats.pixels / stats.ms / 1000 * 10) / 10 + ' Mpx/s' : '–';
  const n = stats.same + stats.differ, by = info?.kind === 'nc' ? 'ncdump' : 'OpenJPEG', what = info?.kind === 'nc' ? 'time steps' : 'blocks';
  $('match').textContent = !info ? '–' : refs ? (stats.differ ? `${stats.differ} of ${n} ${what} differ` : n ? `${n} of ${n}` : '–') : 'no answer key';
  $('matchnote').textContent = !info ? '' : refs ? `${what} identical to ${by}, checked here as they are drawn` : `Only the two sample files carry answers to compare with`;
  $('match').classList.toggle('bad', stats.differ > 0);
}

const heard = new Set();
function warn(list) { for (const n of list) if (n) heard.add(n); const all = [...heard]; $('notes').textContent = all.length ? 'The reader warns: ' + all.slice(0, 4).join('. ') + (all.length > 4 ? `. And ${all.length - 4} more.` : '') : ''; }

function opened() {
  say(''); warn(info.notes || []);
  if (info.kind === 'jp2') {
    $('facts').textContent = `${info.width} × ${info.height} px, ${info.components} band${info.components > 1 ? 's' : ''}, ${info.precision}-bit, ${info.levels + 1} resolutions`;
    fit(info.width, info.height); draw(); return;
  }
  const select = $('variable'); select.replaceChildren();
  if (!info.variables.length) return say('This file opened, but it holds no gridded variable to draw.', true);
  for (const v of info.variables) { const o = new Option(`${v.name} (${v.shape.join(' × ')})`, v.name); select.add(o); }
  const best = info.variables.reduce((a, b) => b.shape.reduce((x, y) => x * y, 1) > a.shape.reduce((x, y) => x * y, 1) ? b : a);
  select.value = refs?.variable || best.name; $('variables').hidden = false; pick();
}

function pick() {
  variable = info.variables.find(v => v.name === $('variable').value); sheet = null; step = 0;
  const lead = variable.shape.slice(0, -2), n = lead.reduce((a, b) => a * b, 1);
  $('steps').hidden = n < 2; $('step').max = n - 1; $('step').value = 0;
  const [h, w] = variable.shape.slice(-2); $('facts').textContent = `${w} × ${h} cells${n > 1 ? `, ${n} steps` : ''}, ${variable.type}${variable.long_name ? ', ' + variable.long_name : ''}`;
  fit(w, h); ask();
}
function ask() { if (busy || !variable) return; busy = 1; say('Reading…'); worker.postMessage({ t: 'slice', gen, name: variable.name, at: step }); }
function next() { if (!playing) return; step = (step + 1) % (+$('step').max + 1); $('step').value = step; ask(); }
function stop() { playing = 0; $('play').textContent = 'Play'; }

const RAMP = [[36,52,110],[52,110,168],[120,178,200],[214,226,212],[246,214,140],[226,140,72],[172,54,44],[96,16,40]];
function paint() {
  const { values: v, w, h, lo, hi, flip } = sheet, im = new ImageData(w, h);
  for (let r = 0; r < h; r++) for (let c = 0; c < w; c++) {
    const x = v[(flip ? h - 1 - r : r) * w + c], o = (r * w + c) * 4; if (!Number.isFinite(x)) continue;
    const t = Math.max(0, Math.min(.9999, (x - lo) / (hi - lo || 1))) * (RAMP.length - 1), i = Math.floor(t), f = t - i;
    for (let k = 0; k < 3; k++) im.data[o + k] = RAMP[i][k] + (RAMP[i + 1][k] - RAMP[i][k]) * f; im.data[o + 3] = 255;
  }
  sheet.c = new OffscreenCanvas(w, h); sheet.c.getContext('2d').putImageData(im, 0, 0);
  $('when').textContent = sheet.label; const f = x => +x.toPrecision(4); $('lo').textContent = f(lo); $('hi').textContent = `${f(hi)} ${variable.units || ''}`;
}

const dims = () => info?.kind === 'jp2' ? [info.width, info.height] : variable ? [variable.shape.at(-1), variable.shape.at(-2)] : [1, 1];
function fit(w, h) { const W = canvas.clientWidth, H = canvas.clientHeight; view.s = info.kind === 'jp2' ? Math.max(W / w, H / h) : Math.min(W / w, H / h); view.x = w / 2; view.y = h / 2; }

let queued = 0;
function draw() { if (!queued) queued = requestAnimationFrame(render); }
function render() {
  queued = 0; const d = devicePixelRatio || 1, W = canvas.clientWidth, H = canvas.clientHeight;
  if (canvas.width !== Math.round(W * d) || canvas.height !== Math.round(H * d)) { canvas.width = Math.round(W * d); canvas.height = Math.round(H * d); }
  ctx.setTransform(d, 0, 0, d, 0, 0); ctx.clearRect(0, 0, W, H); if (!info) return;
  const X = x => (x - view.x) * view.s + W / 2, Y = y => (y - view.y) * view.s + H / 2; ctx.imageSmoothingEnabled = view.s < 2;
  if (info.kind === 'nc') { if (sheet?.c) ctx.drawImage(sheet.c, X(0), Y(0), sheet.w * view.s, sheet.h * view.s); return; }
  const dd = d; const r0 = (() => { let r = 0; while (r < info.levels && view.s * dd * 2 ** (r + 1) <= 1.01) r++; return r; })();
  const now = performance.now(), ask = [];
  for (let r = info.levels; r >= r0; r--) {
    const span = BLOCK * 2 ** r, x0 = Math.max(0, Math.floor((view.x - W / 2 / view.s) / span)), x1 = Math.min(Math.ceil(info.width / span) - 1, Math.floor((view.x + W / 2 / view.s) / span));
    const y0 = Math.max(0, Math.floor((view.y - H / 2 / view.s) / span)), y1 = Math.min(Math.ceil(info.height / span) - 1, Math.floor((view.y + H / 2 / view.s) / span));
    for (let by = y0; by <= y1; by++) for (let bx = x0; bx <= x1; bx++) {
      const key = `${r}/${bx}/${by}`, b = blocks.get(key), a = Math.min(info.width, (bx + 1) * span), e = Math.min(info.height, (by + 1) * span);
      if (b) { b.used = now; ctx.drawImage(b.c, X(bx * span), Y(by * span), (a - bx * span) * view.s + .5, (e - by * span) * view.s + .5); }
      else if (r === r0) ask.push({ key, r, x: bx * span, y: by * span, w: a - bx * span, h: e - by * span, far: Math.hypot(bx * span + span / 2 - view.x, by * span + span / 2 - view.y) });
    }
  }
  // Many files keep no list of their tiles, which are then found from the top down: draw them in that order at first.
  ask.sort((p, q) => blocks.size < 9 ? p.y - q.y || p.x - q.x : p.far - q.far); wanted = new Set(ask.map(a => a.key)); if (failed) return; worker.postMessage({ t: 'blocks', gen, ask }); say(ask.length ? 'Decoding…' : '');
}

function zoom(f, px, py) { if (!info) return; const W = canvas.clientWidth, H = canvas.clientHeight, [w, h] = dims(), least = Math.min(W / w, H / h) * .8;
  const s = Math.min(24, Math.max(least, view.s * f)); view.x += (px - W / 2) * (1 / view.s - 1 / s); view.y += (py - H / 2) * (1 / view.s - 1 / s); view.s = s; clamp(); draw(); }
function clamp() { const [w, h] = dims(); view.x = Math.min(w, Math.max(0, view.x)); view.y = Math.min(h, Math.max(0, view.y)); }
const at = e => { const b = canvas.getBoundingClientRect(); return [e.clientX - b.left, e.clientY - b.top]; };
canvas.addEventListener('wheel', e => { e.preventDefault(); zoom(Math.exp(-e.deltaY * (e.ctrlKey ? .01 : .0018)), ...at(e)); }, { passive: false });
const fingers = new Map();
canvas.addEventListener('pointerdown', e => { canvas.setPointerCapture(e.pointerId); fingers.set(e.pointerId, at(e)); });
canvas.addEventListener('pointermove', e => { const p = at(e); hover(p); const was = fingers.get(e.pointerId); if (!was || !info) return;
  if (fingers.size === 2) { const o = [...fingers].find(([id]) => id !== e.pointerId)[1], a = Math.hypot(was[0] - o[0], was[1] - o[1]), b = Math.hypot(p[0] - o[0], p[1] - o[1]); if (a > 5) zoom(b / a, (p[0] + o[0]) / 2, (p[1] + o[1]) / 2); }
  else { view.x -= (p[0] - was[0]) / view.s; view.y -= (p[1] - was[1]) / view.s; clamp(); draw(); } fingers.set(e.pointerId, p); });
for (const t of ['pointerup', 'pointercancel']) canvas.addEventListener(t, e => fingers.delete(e.pointerId));
canvas.addEventListener('keydown', e => { const m = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] }[e.key]; if (m) { view.x += m[0] * 80 / view.s; view.y += m[1] * 80 / view.s; clamp(); draw(); e.preventDefault(); } if (e.key === '+' || e.key === '=') mid(1.6); if (e.key === '-') mid(1 / 1.6); });
const mid = f => zoom(f, canvas.clientWidth / 2, canvas.clientHeight / 2);
function hover([px, py]) { if (!info) return; const x = Math.floor(view.x + (px - canvas.clientWidth / 2) / view.s), y = Math.floor(view.y + (py - canvas.clientHeight / 2) / view.s), [w, h] = dims();
  if (x < 0 || y < 0 || x >= w || y >= h) { $('hover').textContent = ''; return; }
  if (info.kind === 'jp2') $('hover').textContent = `column ${x}, row ${y}`;
  else if (sheet) { const row = sheet.flip ? h - 1 - y : y, v = sheet.values[row * w + x]; $('hover').textContent = `${Number.isFinite(v) ? +v.toPrecision(6) + ' ' + (variable.units || '') : 'no data'}${sheet.lat ? ` at ${+sheet.lat[row].toFixed(2)}°, ${+sheet.lon[x].toFixed(2)}°` : ''}`; } }

$('in').onclick = () => mid(1.8); $('out').onclick = () => mid(1 / 1.8); $('whole').onclick = () => { if (info) { fit(...dims()); draw(); } };
$('variable').onchange = pick; $('step').oninput = () => { stop(); step = +$('step').value; ask(); };
$('play').onclick = () => { if (playing) return stop(); playing = 1; $('play').textContent = 'Pause'; next(); };
$('file').onchange = e => { const f = e.target.files[0]; if (f) open({ file: f }, f.name); };
addEventListener('dragover', e => e.preventDefault()); addEventListener('drop', e => { e.preventDefault(); const f = e.dataTransfer.files[0]; if (f) open({ file: f }, f.name); });
$('address').addEventListener('submit', e => { e.preventDefault(); const u = $('url').value.trim(); if (!/^https:\/\//.test(u)) return say('Paste a full address that starts with https://', true); open({ url: u }, u.split('/').slice(-3).join('/')); });
const samples = JSON.parse(document.getElementById('samples').textContent), served = document.body.dataset.mode === 'page';
for (const s of samples) $(s.button).onclick = async () => { let ref = null; try { ref = s.refs; } catch {} open(served ? { parts: new URL(s.parts, document.baseURI).href, block: s.block, length: s.length, head: Uint8Array.from(atob(s.head.split(',')[1] || ''), c => c.charCodeAt(0)) } : { url: s.url }, s.label, ref); };
new ResizeObserver(draw).observe(canvas);
$(samples[0].button).click();
}
