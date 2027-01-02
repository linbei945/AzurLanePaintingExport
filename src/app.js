/* 碧蓝航线立绘导出器 v2.0.2 — 前端逻辑（纯 JS，无构建步骤）
 * 行为与原版 PySide6 main.py 一一对应，数据/计算全部在 Rust 后端完成。
 */
'use strict';

const $ = (id) => document.getElementById(id);
const el = (tag, cls) => { const e = document.createElement(tag); if (cls) e.className = cls; return e; };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---------------------------------------------------------------- tauri bridge
const TAURI = window.__TAURI__ || null;
async function invoke(cmd, args) {
  if (!TAURI || !TAURI.core) throw new Error('Tauri bridge unavailable');
  return await TAURI.core.invoke(cmd, args || {});
}
async function listenEvent(name, cb) {
  if (!TAURI || !TAURI.event) return;
  try { await TAURI.event.listen(name, cb); } catch (e) { /* ignore */ }
}

const APP_NAME = '碧蓝航线立绘导出器';
const APP_VERSION = '2.0.2';
const STATUS_QUEUED = '排队中';
const STATUS_DONE = '已完成';
const STATUS_FAIL = '失败';
const STATUS_SKIP = '已存在';

// ---------------------------------------------------------------- state
const S = {
  root: '',
  outDir: '',
  names: [],
  rowEls: new Map(),        // name -> {row, nameCell, faceCell, cbx}  (rendered window only)
  visible: [],              // names passing the current filter (virtual list source)
  vWindow: { start: -1, end: -1 },
  hasBundle: new Map(),     // name -> bool
  checked: new Set(),
  facesAvailable: new Map(),// name -> 0/1
  faceNamesCache: new Map(),// name -> string[]
  faceCounts: new Map(),    // name -> number
  statusInfo: new Map(),    // name -> {text, extra}
  selectedName: null,
  showHx: false,
  onlyChecked: false,
  previewToken: 0,
  previewTimer: null,
  currentPainting: null,
  currentFace: null,
  faceNames: [],
  faceData: new Map(),      // face name -> {png, rect}
  faceEls: new Map(),       // face name -> {item, cbx}
  faceChecked: new Set(),
  faceChoice: new Map(),    // painting -> Set<string>
  faceDefault: null,        // Set<string> | null
  faceOffsets: new Map(),   // painting -> [dx, dy]
  faceSelName: null,
  // counting
  countGen: 0,
  genCounter: 0,
  countTotal: 0,
  countDone: 0,
  countingVisible: false,
  // export
  running: false,
  exportGen: 0,
  totalJobs: 0,
  doneJobs: 0,
  okJobs: 0,
  failedJobs: 0,
  skippedJobs: 0,
  startedAt: 0,
  // log
  logHistory: [],
  chk: { parts: false, crop: false, skip: true, overlay: false },
};

// ---------------------------------------------------------------- helpers
function pad2(n) { return String(n).padStart(2, '0'); }
function nowStamp() { const d = new Date(); return `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`; }
function nowSec() { return Date.now() / 1000; }

function formatDuration(seconds) {
  let s = Math.trunc(Math.max(0, seconds));
  if (s < 60) return `${s} 秒`;
  let m = Math.floor(s / 60); s = s % 60;
  if (m < 60) return `${m} 分 ${s} 秒`;
  const h = Math.floor(m / 60); m = m % 60;
  return `${h} 时 ${m} 分`;
}
function fmtPct(factor) {
  const v = factor * 100;
  const fl = Math.floor(v);
  let r;
  if (v - fl === 0.5) r = (fl % 2 === 0) ? fl : fl + 1; else r = Math.round(v);
  return `${r}%`;
}
function joinPath(a, b) {
  if (!a) return b;
  return a.replace(/[\\/]+$/, '') + '/' + b;
}
async function pathIsDir(p) {
  try { return await invoke('path_is_dir', { path: p }); } catch (e) { return false; }
}
function cloneSet(s) { return new Set(s ? s : []); }

// skin name helpers (mirror alpe-core source.rs)
const SKIN_VARIANT_TOKENS = ['_shophx', '_buildhx', '_n_hx', '_hx', '_n'];
function splitSkinName(name) {
  const low = name.toLowerCase();
  let end = low.length;
  for (;;) {
    let matched = false;
    for (const tok of SKIN_VARIANT_TOKENS) {
      if (end > tok.length && low.slice(0, end).endsWith(tok)) { end -= tok.length; matched = true; break; }
    }
    if (!matched) break;
  }
  return [name.slice(0, end), low.slice(end)];
}
function isHxName(name) {
  const v = splitSkinName(name)[1];
  return v !== '' && v !== '_n';
}

// ---------------------------------------------------------------- logging
function statusLine(text, countMsg = false) {
  if (!countMsg) S.countingVisible = false;
  const box = $('lblLog');
  box.value = text;
  box.scrollLeft = box.scrollWidth;
  box.title = S.logHistory.slice(-12).join('\n') || text;
}
function logLine(text) {
  S.countingVisible = false;
  const line = `[${nowStamp()}] ${text}`;
  S.logHistory.push(line);
  if (S.logHistory.length > 3000) S.logHistory.splice(0, S.logHistory.length - 2000);
  statusLine(line);
}

// ---------------------------------------------------------------- settings
let saveTimer = null;
function scheduleSaveSettings() {
  if (saveTimer) clearTimeout(saveTimer);
  saveTimer = setTimeout(() => { saveTimer = null; saveSettingsNow(); }, 150);
}
function settingsObject() {
  return {
    root: S.root,
    out: S.outDir,
    level: spLevel.value,
    workers: spWorkers.value,
    parts: S.chk.parts,
    crop: S.chk.crop,
    skip: S.chk.skip,
    overlay: S.chk.overlay,
    scale_mode: cbScale.index,
    level_zero_default: true,
  };
}
async function saveSettingsNow() {
  try { await invoke('save_settings', { data: settingsObject() }); } catch (e) { /* ignore */ }
}

// ---------------------------------------------------------------- small controls
function setCheckbox(wrap, on) {
  wrap.querySelector('.cbx').classList.toggle('checked', !!on);
}

function createCombo(dom, items, onChange) {
  dom.innerHTML = '';
  const txt = el('span', 'combo-text'); txt.textContent = items[0];
  const arrow = el('span', 'combo-arrow');
  dom.append(txt, arrow);
  const combo = { el: dom, items, index: 0, txt, onChange, popup: null };
  dom.addEventListener('mousedown', (e) => { e.preventDefault(); dom.focus(); comboPopup(combo); });
  dom.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowRight') {
      e.preventDefault(); comboSet(combo, Math.min(items.length - 1, combo.index + 1), true);
    } else if (e.key === 'ArrowUp' || e.key === 'ArrowLeft') {
      e.preventDefault(); comboSet(combo, Math.max(0, combo.index - 1), true);
    } else if (e.key === 'Enter' || e.key === ' ' || e.key === 'F4') {
      e.preventDefault(); comboPopup(combo);
    } else if (e.key === 'Escape') {
      comboClose();
    } else if (e.key.length === 1) {
      const ch = e.key.toLowerCase();
      for (let k = 1; k <= items.length; k++) {
        const idx = (combo.index + k) % items.length;
        if (items[idx].toLowerCase().startsWith(ch)) { comboSet(combo, idx, true); break; }
      }
    }
  });
  return combo;
}
function comboSet(combo, idx, fire) {
  idx = Math.max(0, Math.min(combo.items.length - 1, idx));
  const changed = idx !== combo.index;
  combo.index = idx;
  combo.txt.textContent = combo.items[idx];
  if (changed && fire && combo.onChange) combo.onChange(idx);
}
let openComboObj = null;
function comboClose() {
  if (openComboObj && openComboObj.popup) {
    openComboObj.popup.remove();
    openComboObj.popup = null;
  }
  openComboObj = null;
}
function comboPopup(combo) {
  if (openComboObj === combo && combo.popup) { comboClose(); return; }
  comboClose();
  const pop = el('div', 'combo-list');
  combo.items.forEach((label, i) => {
    const it = el('div', 'combo-item' + (i === combo.index ? ' sel' : ''));
    it.textContent = label;
    it.addEventListener('mousedown', (e) => {
      e.preventDefault(); e.stopPropagation();
      comboSet(combo, i, true);
      comboClose();
    });
    it.addEventListener('mousemove', () => {
      for (const c of pop.children) c.classList.toggle('hover', c === it);
    });
    pop.appendChild(it);
  });
  document.body.appendChild(pop);
  const r = combo.el.getBoundingClientRect();
  pop.style.left = `${Math.round(r.left)}px`;
  pop.style.top = `${Math.round(r.bottom)}px`;
  pop.style.minWidth = `${Math.round(r.width)}px`;
  combo.popup = pop;
  openComboObj = combo;
}

function createSpin(dom, opts) {
  dom.innerHTML = '';
  const input = el('input');
  input.type = 'text'; input.spellcheck = false; input.autocomplete = 'off';
  input.value = String(opts.value);
  const btns = el('div', 'spin-btns');
  const up = el('div', 'spin-btn up');
  const down = el('div', 'spin-btn down');
  btns.append(up, down);
  dom.append(input, btns);
  const spin = { el: dom, input, value: opts.value, min: opts.min, max: opts.max, step: opts.step || 1, onChange: opts.onChange };
  const syncBtns = () => {
    up.classList.toggle('dis', spin.value >= spin.max);
    down.classList.toggle('dis', spin.value <= spin.min);
    up.classList.toggle('dis', spin.value >= spin.max);
    down.classList.toggle('dis', spin.value <= spin.min);
  };
  spin.setValue = (v) => {
    v = Math.trunc(Number(v));
    if (!Number.isFinite(v)) v = spin.value;
    v = Math.min(spin.max, Math.max(spin.min, v));
    spin.value = v; input.value = String(v); syncBtns();
  };
  spin.commit = (raw) => {
    let v = Math.trunc(Number(String(raw).trim()));
    if (!Number.isFinite(v)) v = spin.value;
    v = Math.min(spin.max, Math.max(spin.min, v));
    const changed = v !== spin.value;
    spin.value = v; input.value = String(v); syncBtns();
    if (changed && spin.onChange) spin.onChange(v);
  };
  syncBtns();
  up.addEventListener('mousedown', (e) => { e.preventDefault(); spin.commit(spin.value + spin.step); });
  down.addEventListener('mousedown', (e) => { e.preventDefault(); spin.commit(spin.value - spin.step); });
  input.addEventListener('change', () => spin.commit(input.value));
  input.addEventListener('blur', () => { if (input.value !== String(spin.value)) spin.commit(input.value); });
  input.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowUp') { e.preventDefault(); spin.commit(spin.value + spin.step); }
    else if (e.key === 'ArrowDown') { e.preventDefault(); spin.commit(spin.value - spin.step); }
    else if (e.key === 'Enter') { spin.commit(input.value); input.select(); }
  });
  return spin;
}

// ---------------------------------------------------------------- preview view
const PV = { scale: 1, tx: 0, ty: 0, autoFit: true, fitting: false, imgW: 0, imgH: 0, has: false, fitTimer: null };
let pvEl, pvContent, pvBase, pvFace, pvPlaceholder;

function pvViewport() { return { vw: pvEl.clientWidth, vh: pvEl.clientHeight }; }
function pvApply() { pvContent.style.transform = `translate(${PV.tx}px, ${PV.ty}px) scale(${PV.scale})`; }
function pvEmitZoom() { $('lblZoom').textContent = fmtPct(PV.scale); }
function pvClamp() {
  const { vw, vh } = pvViewport();
  const w = PV.imgW * PV.scale, h = PV.imgH * PV.scale;
  if (w <= vw) PV.tx = (vw - w) / 2; else PV.tx = Math.min(0, Math.max(vw - w, PV.tx));
  if (h <= vh) PV.ty = (vh - h) / 2; else PV.ty = Math.min(0, Math.max(vh - h, PV.ty));
}
function pvFit() {
  if (!PV.has) return;
  PV.fitting = true;
  PV.autoFit = true;
  const { vw, vh } = pvViewport();
  const aw = Math.max(1, vw - 4), ah = Math.max(1, vh - 4);
  let s = Math.min(aw / PV.imgW, ah / PV.imgH);
  if (!Number.isFinite(s) || s <= 0) s = 1;
  PV.scale = s;
  PV.tx = (vw - PV.imgW * s) / 2;
  PV.ty = (vh - PV.imgH * s) / 2;
  pvApply(); pvEmitZoom();
  PV.fitting = false;
}
function pvZoomReset() {
  if (!PV.has) return;
  PV.autoFit = false;
  PV.scale = 1;
  const { vw, vh } = pvViewport();
  PV.tx = PV.imgW <= vw ? (vw - PV.imgW) / 2 : 0;
  PV.ty = PV.imgH <= vh ? (vh - PV.imgH) / 2 : 0;
  pvApply(); pvEmitZoom();
}
function pvZoomBy(factor, anchor) {
  if (!PV.has) return;
  const target = PV.scale * factor;
  if (target < 0.02 || target > 16) return;
  PV.autoFit = false;
  const { vw, vh } = pvViewport();
  const ax = anchor ? anchor.x : vw / 2;
  const ay = anchor ? anchor.y : vh / 2;
  PV.tx = ax - (ax - PV.tx) * factor;
  PV.ty = ay - (ay - PV.ty) * factor;
  PV.scale = target;
  pvClamp(); pvApply(); pvEmitZoom();
}
function pvSetImage(w, h, baseSrc, keepView) {
  const sameSize = PV.has && PV.imgW === w && PV.imgH === h;
  PV.imgW = w; PV.imgH = h; PV.has = true;
  pvBase.style.width = `${w}px`; pvBase.style.height = `${h}px`;
  pvBase.src = baseSrc;
  pvBase.style.display = 'block';
  pvFace.style.display = 'none';
  pvContent.classList.remove('hidden');
  pvPlaceholder.classList.add('hidden');
  if (!(keepView && sameSize)) {
    pvFit();
    if (PV.fitTimer) clearTimeout(PV.fitTimer);
    PV.fitTimer = setTimeout(() => { PV.fitTimer = null; if (PV.has && PV.autoFit) pvFit(); }, 60);
  }
}
function pvClear() {
  PV.has = false;
  pvBase.removeAttribute('src');
  pvFace.removeAttribute('src');
  pvFace.style.display = 'none';
  pvContent.classList.add('hidden');
  pvPlaceholder.classList.remove('hidden');
  PV.autoFit = true;
  pvEmitZoom();
}

// ---------------------------------------------------------------- face strip
function faceText(count, hasBundle) {
  if (count === null || count === undefined) return hasBundle ? '…' : '—';
  return count > 0 ? String(count) : '—';
}

function selectionFor(painting, names) {
  const nameSet = new Set(names);
  const intersect = (src) => new Set([...src].filter((n) => nameSet.has(n)));
  if (painting && S.faceChoice.has(painting)) return intersect(S.faceChoice.get(painting));
  if (S.faceDefault !== null) return intersect(S.faceDefault);
  return new Set(names.slice(0, 1));
}
function checkedFaces() { return new Set(S.faceChecked); }

function updateFaceHint() {
  const total = S.faceNames.length;
  if (!total) return;
  const checked = S.faceChecked.size;
  const cur = S.currentPainting;
  const isDefault = !(cur && S.faceChoice.has(cur)) && S.faceDefault === null;
  const scope = (S.faceDefault !== null && S.faceChoice.size === 0) ? '（已应用到全部立绘）' : '';
  const note = isDefault ? ' · 默认勾 0（底图）' : '';
  $('lblFaceHint').textContent = `已选 ${checked}/${total} 项${note} · 单击预览${scope}`;
}

function selectFaceItem(name) {
  if (S.faceSelName && S.faceEls.has(S.faceSelName)) S.faceEls.get(S.faceSelName).item.classList.remove('sel');
  S.faceSelName = name;
  const f = S.faceEls.get(name);
  if (f) f.item.classList.add('sel');
}

function renderFacePreview(faceName) {
  if (!PV.has) return;
  S.currentFace = faceName;
  const data = (faceName !== null && faceName !== undefined) ? S.faceData.get(faceName) : null;
  if (data && data.png) {
    const [x, y] = data.rect;
    const off = S.faceOffsets.get(S.currentPainting) || [0, 0];
    pvFace.src = data.png;
    pvFace.style.left = `${x + off[0]}px`;
    pvFace.style.top = `${y - off[1]}px`;
    pvFace.style.display = 'block';
  } else {
    pvFace.style.display = 'none';
  }
}

function populateFaces(painting, faces, baseThumb, faceRect) {
  const list = $('faceList');
  list.innerHTML = '';
  S.faceData = new Map();
  S.faceNames = [];
  S.faceEls = new Map();
  S.faceChecked = new Set();
  S.faceSelName = null;
  S.currentFace = null;

  const addItem = (name, thumbB64, tip) => {
    const item = el('div', 'fitem');
    const cbx = el('span', 'cbx');
    const img = el('img', 'ficon'); img.draggable = false; img.src = thumbB64; img.alt = '';
    const tint = el('span', 'ftint');
    tint.style.webkitMaskImage = `url("${thumbB64}")`;
    tint.style.maskImage = `url("${thumbB64}")`;
    const lab = el('span', 'flabel'); lab.textContent = name;
    item.append(cbx, img, tint, lab);
    item.title = tip;
    item.addEventListener('click', (e) => {
      selectFaceItem(name);
      if (e.target === cbx) {
        const on = !S.faceChecked.has(name);
        if (on) S.faceChecked.add(name); else S.faceChecked.delete(name);
        cbx.classList.toggle('checked', on);
        if (S.currentPainting) S.faceChoice.set(S.currentPainting, checkedFaces());
        updateFaceHint();
      }
      renderFacePreview(name);
    });
    list.appendChild(item);
    S.faceEls.set(name, { item, cbx });
  };

  if (faceRect && baseThumb) {
    S.faceNames.push('0');
    S.faceData.set('0', { png: null, rect: faceRect });
    addItem('0', `data:image/png;base64,${baseThumb}`, '无表情底图（单击预览，勾选则导出底图）');
  }
  for (const face of faces) {
    S.faceNames.push(face.name);
    S.faceData.set(face.name, { png: `data:image/png;base64,${face.png}`, rect: face.rect });
    addItem(face.name, `data:image/png;base64,${face.thumb}`, `表情 ${face.name}（单击预览，勾选决定是否导出）`);
  }

  const chosen = selectionFor(painting, S.faceNames);
  for (const name of S.faceNames) {
    if (chosen.has(name)) {
      S.faceChecked.add(name);
      const f = S.faceEls.get(name);
      if (f) f.cbx.classList.add('checked');
    }
  }

  const off = S.faceOffsets.get(painting) || [0, 0];
  spOffX.setValue(off[0]); spOffY.setValue(off[1]);

  $('faceBox').classList.toggle('hidden', !(faces && faces.length));
  updateFaceHint();
}

function onFaceOffsetChanged() {
  const name = S.currentPainting;
  if (!name) return;
  S.faceOffsets.set(name, [spOffX.value, spOffY.value]);
  let face = S.currentFace;
  if (face === null || face === undefined) {
    const checked = [...S.faceChecked].sort();
    face = checked.length ? checked[0] : (S.faceNames.length ? S.faceNames[0] : null);
  }
  if (face !== null && face !== undefined) renderFacePreview(face);
}
function setAllFaces(value) {
  for (const name of S.faceNames) {
    const f = S.faceEls.get(name); if (!f) continue;
    if (value) { S.faceChecked.add(name); f.cbx.classList.add('checked'); }
    else { S.faceChecked.delete(name); f.cbx.classList.remove('checked'); }
  }
  if (S.currentPainting) S.faceChoice.set(S.currentPainting, checkedFaces());
  updateFaceHint();
}
function facesApplyAll() {
  if (!S.faceNames.length) return;
  S.faceDefault = checkedFaces();
  S.faceChoice.clear();
  updateFaceHint();
  const names = [...S.faceDefault].sort((a, b) => (a.length - b.length) || (a < b ? -1 : a > b ? 1 : 0));
  logLine(`已把表情选择应用到全部立绘：${names.length ? names.join(', ') : '（不导出表情）'}`);
}

// ---------------------------------------------------------------- list / rows
function refreshFaceCell(name) {
  const info = S.rowEls.get(name); if (!info) return;
  const hb = !!S.hasBundle.get(name);
  const count = S.faceCounts.has(name) ? S.faceCounts.get(name) : null;
  info.faceCell.textContent = faceText(count, hb);
  info.faceCell.style.color = count ? '#2f6fed' : (count === null ? '' : '#8a93a8');
}

function makeRow(name) {
  const row = el('div', 'trow');
  const nameCell = el('div', 'tname');
  const cbx = el('span', 'cbx');
  const nm = el('span', 'nm'); nm.textContent = name;
  nameCell.append(cbx, nm);
  const faceCell = el('div', 'tface');
  row.append(nameCell, faceCell);
  row.addEventListener('mousedown', (e) => {
    selectRow(name);
    if (e.target === cbx) {
      e.preventDefault();
      toggleRowChecked(name, !S.checked.has(name));
    }
  });
  const info = { row, nameCell, faceCell, cbx };
  S.rowEls.set(name, info);
  return info;
}

function selectRow(name) {
  if (S.selectedName === name) return;
  if (S.selectedName !== null) {
    const prev = S.rowEls.get(S.selectedName);
    if (prev) prev.row.classList.remove('sel');
  }
  S.selectedName = name;
  const info = S.rowEls.get(name);
  if (info) info.row.classList.add('sel');
  schedulePreview();
}

function toggleRowChecked(name, on) {
  if (on) S.checked.add(name); else S.checked.delete(name);
  const info = S.rowEls.get(name);
  if (info) info.cbx.classList.toggle('checked', S.checked.has(name));
  updateCount();
  if (S.onlyChecked) setTimeout(applyFilter, 0);
}

// 列表筛选是否收窄了导出范围：搜索框 / 下拉筛选（cbFilter）/ 隐藏和谐版任一生效即为“筛选生效”。
// 注意：“只看已勾选”仅影响显示，不参与收窄。
function filterScopeActive() {
  return !!$('edSearch').value.trim()
    || (!!cbFilter && cbFilter.index !== 0)
    || !S.showHx;
}
function filterScopeDesc() {
  const parts = [];
  if ($('edSearch').value.trim()) parts.push('搜索');
  if (cbFilter && cbFilter.index !== 0) parts.push(`下拉筛选「${cbFilter.items[cbFilter.index]}」`);
  if (!S.showHx) parts.push('隐藏和谐版');
  return parts.join(' + ') || '筛选';
}

function updateCount() {
  const total = S.checked.size;
  $('btnOnlyChecked').title = `只看已经勾选的立绘（${total} 个），再点一次恢复全部`;
  if (filterScopeActive()) {
    // 筛选生效：同时显示筛选范围内已选与全局已选，避免误以为范围外勾选已被清掉
    const list = visibleNames(true);
    const sel = list.filter((n) => S.checked.has(n)).length;
    $('lblCount').textContent = `列表已选 ${sel}/${list.length} 项 · 全局已选 ${total}/${S.names.length} 项`;
  } else {
    $('lblCount').textContent = `已选 ${total}/${S.names.length} 项`;
  }
  $('lblCount').title = $('lblCount').textContent;
}

function visibleNames(ignoreOnlyChecked = false) {
  const text = $('edSearch').value.trim().toLowerCase();
  const mode = cbFilter.index;
  const out = [];
  for (const name of S.names) {
    if (!S.showHx && isHxName(name)) continue;
    if (S.onlyChecked && !ignoreOnlyChecked && !S.checked.has(name)) continue;
    if (text && !name.toLowerCase().includes(text)) continue;
    if (mode === 1 && !S.facesAvailable.get(name)) continue;
    if (mode === 2 && !name.endsWith('_rw')) continue;
    if (mode === 3 && !name.endsWith('_n')) continue;
    if (mode === 4 && /_(bj|jz|tx)\d*$/.test(name)) continue;
    out.push(name);
  }
  return out;
}

// ---------------------------------------------------------------- virtual rows
// Only rows near the viewport exist; state is kept in S and re-applied on rebuild.
const ROW_H = 30;          // .trow height (border-box), see styles.css
const ROW_OVERSCAN = 6;

function applyStatusStyle(name, info) {
  const st = S.statusInfo.get(name);
  if (!st) return;
  const colorMap = {
    [STATUS_DONE]: '#1f9d55',
    [STATUS_FAIL]: '#c0392b',
    [STATUS_SKIP]: '#8a93a8',
    [STATUS_QUEUED]: '#8a93a8',
  };
  info.nameCell.style.color = colorMap[st.text] || '#1f2430';
  let tip = `${name}\n${st.text}` + (st.extra ? ` · ${st.extra}` : '');
  if (st.text === STATUS_FAIL) tip += '\n（详细原因见底部日志）';
  info.nameCell.title = tip;
}

function applyRowState(name, info) {
  if (name === S.selectedName) info.row.classList.add('sel');
  if (S.checked.has(name)) info.cbx.classList.add('checked');
  refreshFaceCell(name);
  applyStatusStyle(name, info);
}

function renderWindow(force) {
  const host = $('tbody');
  const vis = S.visible;
  const total = vis.length;
  const scrollTop = host.scrollTop;
  const height = host.clientHeight || 400;
  const start = Math.max(0, Math.min(total, Math.floor(scrollTop / ROW_H) - ROW_OVERSCAN));
  const end = Math.max(start, Math.min(total, Math.ceil((scrollTop + height) / ROW_H) + ROW_OVERSCAN));
  if (!force && start === S.vWindow.start && end === S.vWindow.end && host.firstElementChild) return;
  S.vWindow.start = start;
  S.vWindow.end = end;
  S.rowEls.clear();
  host.textContent = '';
  if (!total) return;
  const spacer = el('div', 'vspacer');
  spacer.style.position = 'relative';
  spacer.style.height = `${total * ROW_H}px`;
  const frag = document.createDocumentFragment();
  for (let i = start; i < end; i++) {
    const name = vis[i];
    const info = makeRow(name);
    info.row.style.position = 'absolute';
    info.row.style.left = '0';
    info.row.style.right = '0';
    info.row.style.top = `${i * ROW_H}px`;
    info.row.style.height = `${ROW_H}px`;
    applyRowState(name, info);
    frag.appendChild(info.row);
  }
  spacer.appendChild(frag);
  host.appendChild(spacer);
}

function onListScroll() {
  renderWindow(false);
}

function applyFilter() {
  S.visible = visibleNames();
  S.vWindow.start = -1;
  S.vWindow.end = -1;
  const host = $('tbody');
  if (host.scrollTop !== 0) host.scrollTop = 0;
  renderWindow(true);
  updateCount();
}

function setAllChecked(value) {
  for (const name of visibleNames(true)) {
    if (value) S.checked.add(name); else S.checked.delete(name);
    const info = S.rowEls.get(name);
    if (info) info.cbx.classList.toggle('checked', value);
  }
  updateCount();
  if (S.onlyChecked) applyFilter();
}
function invertChecked() {
  for (const name of visibleNames(true)) {
    const on = !S.checked.has(name);
    if (on) S.checked.add(name); else S.checked.delete(name);
    const info = S.rowEls.get(name);
    if (info) info.cbx.classList.toggle('checked', on);
  }
  updateCount();
  if (S.onlyChecked) applyFilter();
}
function onOnlyCheckedToggle() {
  S.onlyChecked = !S.onlyChecked;
  $('btnOnlyChecked').classList.toggle('active', S.onlyChecked);
  applyFilter();
  if (S.onlyChecked) logLine(`只显示已勾选的立绘（${S.checked.size} 个）`);
}
function toggleShowHx() {
  S.showHx = !S.showHx;
  $('btnShowHx').textContent = S.showHx ? '隐藏和谐版本' : '显示和谐版本';
  applyFilter();
  const hidden = S.names.filter(isHxName).length;
  if (S.showHx) logLine(`已显示和谐版本皮肤（${hidden} 个）`);
  else logLine(`已隐藏和谐版本皮肤（${hidden} 个）`);
}

function clearTableState() {
  S.names = [];
  S.rowEls.clear();
  S.visible = [];
  S.vWindow = { start: -1, end: -1 };
  S.checked.clear();
  S.statusInfo.clear();
  S.facesAvailable.clear();
  S.hasBundle.clear();
  S.selectedName = null;
  $('tbody').innerHTML = '';
}

async function reloadList() {
  clearTableState();
  if (!S.root) return;
  let data;
  try {
    data = await invoke('load_paintings', { root: S.root });
  } catch (e) {
    logLine(`[错误] 读取列表失败: ${e}`);
    return;
  }
  const names = data.names || [];
  const hasB = data.hasBundle || [];
  const pending = [];
  for (let i = 0; i < names.length; i++) {
    const name = names[i];
    const hb = !!hasB[i];
    S.hasBundle.set(name, hb);
    S.facesAvailable.set(name, hb ? 1 : 0);
    if (!hb) { S.faceNamesCache.set(name, []); S.faceCounts.set(name, 0); }
    const count = S.faceCounts.has(name) ? S.faceCounts.get(name) : null;
    if (count === null && hb) pending.push(name);
  }
  S.names = names;
  $('lblCount').textContent = `${names.length} 项`;
  applyFilter();
  logLine(`已载入 ${names.length} 个立绘素材（${joinPath(S.root, 'painting')}）`);
  startFaceCounting(pending);
}

// ---------------------------------------------------------------- face counting
let faceCacheSaveTimer = null;
async function saveFaceCache() {
  if (!S.root || !S.faceNamesCache.size) return;
  const faces = {};
  for (const [name, names] of S.faceNamesCache) faces[name] = names;
  try { await invoke('save_face_cache', { root: S.root, faces }); } catch (e) { /* ignore */ }
}
function scheduleFaceCacheSave() {
  if (faceCacheSaveTimer) clearTimeout(faceCacheSaveTimer);
  faceCacheSaveTimer = setTimeout(() => { faceCacheSaveTimer = null; saveFaceCache(); }, 800);
}

async function loadFaceCache() {
  if (!S.root) return;
  let faces = {};
  try { faces = (await invoke('load_face_cache', { root: S.root })) || {}; } catch (e) { return; }
  for (const [name, list] of Object.entries(faces)) {
    if (!Array.isArray(list)) continue;
    const arr = list.map((x) => String(x));
    S.faceNamesCache.set(name, arr);
    S.faceCounts.set(name, arr.length);
  }
}

function stopCounting() {
  S.countGen = 0;
  invoke('stop_face_counting').catch(() => {});
}

async function startFaceCounting(names) {
  stopCounting();
  if (!names || !names.length) return;
  S.countTotal = names.length;
  S.countDone = 0;
  S.countingVisible = true;
  const gen = ++S.genCounter;
  S.countGen = gen;
  statusLine(`正在统计差分表情数量（0/${S.countTotal}）…`, true);
  try {
    await invoke('start_face_counting', { gen, root: S.root, names });
  } catch (e) { /* ignore */ }
}

function onFaceCounts(p) {
  if (!S.countGen || p.gen !== S.countGen) return;
  S.countDone = p.done;
  for (const [name, rawNames] of (p.batch || [])) {
    const names = Array.isArray(rawNames) ? rawNames.map((x) => String(x)) : [];
    S.faceNamesCache.set(name, names);
    const count = names.length;
    S.faceCounts.set(name, count);
    S.facesAvailable.set(name, count ? 1 : 0);
    const info = S.rowEls.get(name);
    if (!info) continue;
    info.faceCell.textContent = faceText(count, !!S.hasBundle.get(name));
    info.faceCell.style.color = count ? '#2f6fed' : '#8a93a8';
  }
  if (S.countTotal && !S.running && S.countingVisible) {
    statusLine(`正在统计差分表情数量（${S.countDone}/${S.countTotal}）…`, true);
  }
}
function onFaceCountsDone(p) {
  if (!S.countGen || p.gen !== S.countGen) return;
  S.countGen = 0;
  let withFaces = 0;
  for (const list of S.faceNamesCache.values()) if (list && list.length) withFaces++;
  saveFaceCache();
  logLine(`差分表情数量统计完成：${withFaces} 个立绘带表情`);
}

// ---------------------------------------------------------------- root / out paths
// Root = any folder containing a painting/ subfolder (folder name is free;
// a parent folder holding such a folder is accepted too).
async function resolveRoot(path) {
  path = String(path || '');
  if (!path) return '';
  if (await pathIsDir(joinPath(path, 'painting'))) return path;
  const inner = joinPath(path, 'AssetBundles');
  if (await pathIsDir(joinPath(inner, 'painting'))) return inner;
  return '';
}
async function setRoot(path, reloadListFlag) {
  path = String(path || '');
  const resolved = await resolveRoot(path);
  const changed = resolved !== S.root;
  if (path && !resolved) {
    logLine(`[警告] ${path} 下没有 painting 文件夹，请确认选择的是素材根目录（包含 painting、paintingface、dependencies 的文件夹；文件夹名称不限）`);
    $('sourceInfo').textContent = '目录无效';
    S.root = '';
    $('edRoot').value = path;
    stopCounting();
    await reloadList();
    scheduleSaveSettings();
    return;
  }
  path = resolved;
  $('edRoot').value = path;
  S.root = path;
  if (!path) {
    stopCounting();
    await reloadList();
    scheduleSaveSettings();
    return;
  }
  let count = 0;
  try { count = (await invoke('load_paintings', { root: path })).names.length; } catch (e) { count = 0; }
  $('sourceInfo').textContent = `${count} 个立绘资源`;
  if (changed) {
    S.faceCounts.clear();
    stopCounting();
    await loadFaceCache();
    invoke('reset_caches').catch(() => {});
  }
  if (reloadListFlag && (changed || S.names.length === 0)) await reloadList();
  scheduleSaveSettings();
}

function setOut(path, save = true) {
  S.outDir = String(path || '');
  $('edOut').value = S.outDir;
  if (save) scheduleSaveSettings();
}

async function openOutDir() {
  if (S.outDir && await pathIsDir(S.outDir)) {
    try { await invoke('open_path', { path: S.outDir }); } catch (e) { /* ignore */ }
  } else {
    await msgBox('info', '提示', '导出目录尚不存在');
  }
}

async function chooseRoot() {
  let path = null;
  try {
    path = await invoke('choose_folder', { title: '选择 AssetBundles 文件夹', defaultPath: S.root || null });
  } catch (e) { path = null; }
  if (path) await setRoot(path, true);
}
async function chooseOut() {
  let path = null;
  try {
    path = await invoke('choose_folder', { title: '选择导出目录', defaultPath: S.outDir || null });
  } catch (e) { path = null; }
  if (path) setOut(path);
}

// ---------------------------------------------------------------- preview
function schedulePreview() {
  if (S.previewTimer) clearTimeout(S.previewTimer);
  S.previewTimer = setTimeout(() => { S.previewTimer = null; startPreview(); }, 100);
}

async function startPreview() {
  const name = S.selectedName;
  if (!name || !S.root) return;
  const token = ++S.previewToken;
  $('lblPreviewInfo').textContent = '正在解析…';
  // reset preview state
  S.faceData = new Map();
  S.faceNames = [];
  S.faceEls = new Map();
  S.faceChecked = new Set();
  S.faceSelName = null;
  $('faceList').innerHTML = '';
  $('faceBox').classList.add('hidden');
  pvClear();
  let res;
  try {
    res = await invoke('preview', {
      req: { root: S.root, name, native: cbScale.index === 0, overlay: S.chk.overlay },
    });
  } catch (e) {
    if (token !== S.previewToken) return;
    const err = String((e && e.message) ? e.message : e);
    $('lblPreviewInfo').textContent = '预览失败';
    $('lblDetail').textContent = err;
    $('lblDetail').title = '';
    logLine(`[预览失败] ${name}: ${err}`);
    return;
  }
  if (token !== S.previewToken) return;

  S.currentPainting = res.name;
  $('lblPreviewInfo').textContent = `${res.width} × ${res.height}`;
  pvSetImage(res.width, res.height, `data:image/png;base64,${res.png}`, false);

  const faces = res.faces || [];
  populateFaces(res.name, faces, res.base_thumb, res.face_rect);
  if (S.faceNames.length) {
    selectFaceItem(S.faceNames[0]);
    if (S.faceEls.has(S.faceNames[0])) S.faceEls.get(S.faceNames[0]).item.classList.add('sel');
  }
  renderFacePreview(S.faceNames.length ? '0' : null);

  const parts = res.parts || [];
  const shown = parts.slice(0, 6).join('、') + (parts.length > 6 ? '…' : '');
  $('lblDetail').textContent = `合成层 ${parts.length} 个：${shown} · 差分表情 ${faces.length} 个`;
  $('lblDetail').title = parts.join('、');
}

// ---------------------------------------------------------------- export
async function checkSkip(name, requested, available, parts) {
  try {
    return await invoke('check_skip', {
      req: { out_dir: S.outDir, name, requested, available, parts },
    });
  } catch (e) {
    return null;
  }
}

function setStatus(name, text, extra = '') {
  S.statusInfo.set(name, { text, extra });
  const info = S.rowEls.get(name);
  if (!info) return;
  applyStatusStyle(name, info);
}

function setProgress(pct) {
  pct = Math.max(0, Math.min(100, pct | 0));
  $('progressChunk').style.width = `${pct}%`;
  $('progressText').textContent = `${pct}%`;
}

function updateProgressUI() {
  const pct = !S.totalJobs ? 0 : Math.trunc(S.doneJobs * 100 / S.totalJobs);
  setProgress(pct);
  const elapsed = nowSec() - S.startedAt;
  const speed = elapsed > 0 ? S.doneJobs / elapsed : 0;
  const eta = speed > 0 ? (S.totalJobs - S.doneJobs) / speed : 0;
  statusLine(
    `${S.doneJobs}/${S.totalJobs} · 成功 ${S.okJobs} · 失败 ${S.failedJobs} · ` +
    `${speed.toFixed(2)} 项/秒 · 剩余 ${formatDuration(eta)}`
  );
}

function finishExport() {
  S.running = false;
  $('btnStart').disabled = false;
  $('btnStop').disabled = true;
  setProgress(100);
  const elapsed = nowSec() - S.startedAt;
  statusLine(
    `完成 ${S.doneJobs}/${S.totalJobs} 项 · 成功 ${S.okJobs} · 失败 ${S.failedJobs} · ` +
    `用时 ${formatDuration(elapsed)}`
  );
  logLine(
    `导出结束：成功 ${S.okJobs}，失败 ${S.failedJobs}，跳过 ${S.skippedJobs}，` +
    `用时 ${formatDuration(elapsed)}`
  );
}

function pyFloatStr(x) {
  if (Number.isInteger(x)) return x.toFixed(1);
  return String(x);
}

async function startExport() {
  if (S.running) return;
  if (!S.root) { await msgBox('warn', '提示', '请先选择 AssetBundles 根目录'); return; }
  if (!S.outDir) { await msgBox('warn', '提示', '请先选择导出目录'); return; }
  // 导出范围：搜索 / 下拉筛选 / 隐藏和谐版任一生效时，仅导出当前筛选列表内的角色
  // （列表内已勾选优先；列表内没勾选则回退到筛选列表内的选中角色）；
  // 全部未筛选时导出全部已勾选角色（没勾选则导出选中角色）
  let names;
  if (filterScopeActive()) {
    const list = visibleNames(true);
    const listSet = new Set(list);
    const checkedInList = list.filter((n) => S.checked.has(n));
    const hiddenChecked = S.names.filter((n) => S.checked.has(n) && !listSet.has(n)).length;
    const desc = filterScopeDesc();
    if (checkedInList.length) {
      names = checkedInList;
      logLine(`${desc}：仅导出当前列表内 ${names.length} 个已勾选角色（列表外已选 ${hiddenChecked} 个不导出）`);
    } else if (S.selectedName && listSet.has(S.selectedName)) {
      names = [S.selectedName];
      logLine(`${desc}：列表内无勾选，仅导出当前选中角色 ${S.selectedName}（列表外已选 ${hiddenChecked} 个不导出）`);
    } else {
      await msgBox('info', '提示',
        `当前筛选列表内没有勾选角色（列表外已选 ${hiddenChecked} 个不会导出），请先在当前列表勾选，或清空搜索/筛选后再导出。`);
      return;
    }
  } else {
    names = S.names.filter((n) => S.checked.has(n));
    if (!names.length) {
      const cur = S.selectedName;
      if (!cur) {
        await msgBox('info', '提示',
          '请先勾选要导出的立绘，或在左侧列表里选中一个立绘（选中即可直接导出它）。');
        return;
      }
      names = [cur];
      logLine(`未勾选任何立绘，直接导出当前选中的：${cur}`);
    }
  }

  S.running = true;
  S.failedJobs = 0; S.okJobs = 0; S.skippedJobs = 0; S.doneJobs = 0;
  S.totalJobs = names.length;
  S.startedAt = nowSec();
  setProgress(0);
  $('btnStart').disabled = true;
  $('btnStop').disabled = false;
  logLine(`开始导出 ${names.length} 项到 ${S.outDir}`);
  if (S.faceDefault !== null) {
    const picked = [...S.faceDefault].sort().join('、') || '（无）';
    logLine(`差分表情筛选已应用到全部立绘：${picked}`);
  }
  const custom = names.filter((n) => S.faceChoice.has(n)).length;
  if (custom) logLine(`${custom} 个立绘使用单独的表情勾选`);

  const jobs = [];
  for (const name of names) {
    const chosen = S.faceChoice.has(name) ? S.faceChoice.get(name) : S.faceDefault;
    let requested = chosen !== null && chosen !== undefined ? [...chosen].sort() : ['0'];
    if (!requested.length) requested = ['0'];
    const available = S.faceNamesCache.has(name) ? S.faceNamesCache.get(name) : null;
    if (S.chk.skip) {
      const resp = await checkSkip(name, requested, available, S.chk.parts);
      if (resp && resp.done) {
        setStatus(name, STATUS_SKIP, (resp.expected && resp.expected.length) ? '—' : '无匹配表情');
        S.doneJobs++; S.skippedJobs++;
        continue;
      }
    }
    jobs.push({
      name,
      face_names: requested,
      face_offset: S.faceOffsets.get(name) || [0, 0],
      overwrite: !S.chk.skip,
    });
    setStatus(name, STATUS_QUEUED, '');
  }
  updateProgressUI();
  if (!jobs.length) { finishExport(); return; }

  const gen = ++S.genCounter;
  S.exportGen = gen;
  try {
    await invoke('start_export', {
      gen,
      run: {
        root: S.root,
        out_dir: S.outDir,
        parts: S.chk.parts,
        crop: S.chk.crop,
        level: spLevel.value,
        native: cbScale.index === 0,
        overlay: S.chk.overlay,
        workers: spWorkers.value,
        jobs,
      },
    });
  } catch (e) {
    if (S.running && S.exportGen === gen) {
      logLine(`[错误] 无法启动导出: ${e}`);
      S.running = false;
      $('btnStart').disabled = false;
      $('btnStop').disabled = true;
    }
  }
}

function stopExport() {
  S.exportGen = 0;
  invoke('stop_export').catch(() => {});
  if (S.running) {
    S.running = false;
    $('btnStart').disabled = false;
    $('btnStop').disabled = true;
    logLine('已停止导出');
  }
}

// ---------------------------------------------------------------- dialogs
let dlgResolve = null;
function closeDialog() {
  const layer = $('layers');
  layer.innerHTML = '';
  const r = dlgResolve; dlgResolve = null;
  if (r) r();
}
function dialogKeyHandler(e) {
  if (!dlgResolve) return;
  if (e.key === 'Escape') { e.preventDefault(); closeDialog(); }
  else if (e.key === 'Enter') { e.preventDefault(); closeDialog(); }
}

async function msgBox(kind, title, text) {
  return await new Promise((resolve) => {
    dlgResolve = resolve;
    const layer = $('layers');
    layer.innerHTML = '';
    const back = el('div', 'dlg-backdrop');
    back.addEventListener('mousedown', (e) => e.stopPropagation());
    const dlg = el('div', 'dlg');
    const tb = el('div', 'dlg-titlebar');
    const tt = el('div', 'dlg-title'); tt.textContent = title;
    const x = el('button', 'dlg-x'); x.textContent = '✕'; x.addEventListener('click', closeDialog);
    tb.append(tt, x);
    const body = el('div', 'dlg-body');
    if (kind === 'info' || kind === 'warn') {
      const ic = el('div', `dlg-icon ${kind === 'warn' ? 'warn' : 'info'}`);
      ic.textContent = kind === 'warn' ? '!' : 'i';
      body.appendChild(ic);
    }
    const txt = el('div', 'dlg-text');
    if (kind === 'about') {
      txt.innerHTML = `<b>${APP_NAME}</b> v${APP_VERSION}<br><br>` +
        '把原本需要三个软件的操作合并为一步：<br>' +
        '· AssetStudioMod（解析 AssetBundle / Mesh / Texture2D）<br>' +
        '· AzurLanePaintingExtract（网格还原为图片）<br>' +
        '· AzurLanePaintingAnalysis-Kt（布局合成与差分表情）<br><br>' +
        '三者均为 MIT 许可的开源项目，本项目基于其算法重新实现。';
      txt.style.maxWidth = '430px';
    } else {
      txt.textContent = text;
      txt.style.maxWidth = (kind === 'help') ? '620px' : '420px';
    }
    body.appendChild(txt);
    const foot = el('div', 'dlg-foot');
    const ok = el('button', 'btn'); ok.textContent = 'OK';
    ok.addEventListener('click', closeDialog);
    if (kind === 'about' || kind === 'help') {
      const ok2 = el('button', 'btn'); ok2.textContent = 'OK';
      // QMessageBox uses "OK" for information/about boxes
      ok.remove(); ok2.addEventListener('click', closeDialog); foot.appendChild(ok2);
    } else {
      foot.appendChild(ok);
    }
    dlg.append(tb, body, foot);
    layer.append(back, dlg);
    setTimeout(() => { try { foot.querySelector('.btn').focus(); } catch (e) {} }, 0);
  });
}

function helpText() {
  return [
    '1. 素材根目录选择碧蓝航线的 AssetBundles 文件夹（包含 painting、paintingface、dependencies，以及 ui\\commonui_atlas；文件夹名称不限，改名后仍可用）。',
    '2. 导出目录选择保存位置。',
    '3. 在左侧列表中勾选要导出的立绘（可用搜索/筛选快速定位，例如只看 _rw）。',
    '4. 右侧“差分表情”里会列出该立绘的全部表情：',
    '   · 0 号是无表情底图，默认勾选；勾 1/2/3 才会导出对应表情；',
    '   · 单击某个表情，上方预览立即合成；预览支持滚轮缩放、拖动平移；',
    '   · 勾选哪些，导出时就只导出哪些（不勾选则只出无表情的立绘）；',
    '   · “应用到全部”可把当前勾选套用到所有立绘（例如只导出 3 号表情）；',
    '   · 表情位置不对时，用下方的横向/纵向偏移微调（正数向右/向上），可点箭头或直接输入。',
    '5. 点击“开始导出”：勾选几项就输出几张完整立绘，统一放在“导出目录\\立绘名\\”下。',
    '   没有勾选任何立绘时，会直接导出你当前预览的那一个。',
    '6. 工具条“已勾选”可以只看已勾选的立绘，方便导出前核对清单。',
    '',
    '提示：',
    '· “游戏布局”按游戏内 UI 坐标输出（默认）；“原始纹理”按素材原生尺寸输出。',
    '· PNG 压缩默认 0（不压缩、保存最快），需要小体积可调到 6～9。',
    '· 首次导出请先小批量验证；失败项会在日志中给出原因。',
    '· 勾选“跳过已存在的文件”可断点续跑：只跳过已存在的单个文件，缺哪个补哪个。',
  ].join('\n');
}

function showHelpDialog() {
  return new Promise((resolve) => {
    dlgResolve = resolve;
    const layer = $('layers');
    layer.innerHTML = '';
    const back = el('div', 'dlg-backdrop');
    const dlg = el('div', 'dlg');
    const tb = el('div', 'dlg-titlebar');
    const tt = el('div', 'dlg-title'); tt.textContent = '使用说明';
    const x = el('button', 'dlg-x'); x.textContent = '✕'; x.addEventListener('click', closeDialog);
    tb.append(tt, x);
    const body = el('div', 'dlg-body');
    const txt = el('div', 'dlg-text');
    txt.textContent = helpText();
    txt.style.maxWidth = '600px';
    body.appendChild(txt);
    const foot = el('div', 'dlg-foot');
    const ok = el('button', 'btn'); ok.textContent = 'OK';
    ok.addEventListener('click', closeDialog);
    foot.appendChild(ok);
    dlg.append(tb, body, foot);
    layer.append(back, dlg);
    setTimeout(() => { try { ok.focus(); } catch (e) {} }, 0);
  });
}

function showLogDialog() {
  return new Promise((resolve) => {
    dlgResolve = resolve;
    const layer = $('layers');
    layer.innerHTML = '';
    const back = el('div', 'dlg-backdrop');
    const win = el('div', 'dlg-window');
    const tb = el('div', 'win-titlebar');
    const tt = el('div', 'dlg-title'); tt.textContent = '运行日志';
    const x = el('button', 'dlg-x'); x.textContent = '✕'; x.addEventListener('click', closeDialog);
    tb.append(tt, x);
    const body = el('div', 'win-body');
    const view = el('textarea', 'log-view');
    view.readOnly = true; view.spellcheck = false;
    view.value = S.logHistory.join('\n');
    const row = el('div', 'win-btns');
    const copy = el('button', 'btn'); copy.textContent = '复制全部';
    copy.addEventListener('click', async () => {
      const text = S.logHistory.join('\n');
      try {
        if (navigator.clipboard && navigator.clipboard.writeText) await navigator.clipboard.writeText(text);
        else throw new Error('no clipboard');
      } catch (e) {
        view.focus(); view.select();
        try { document.execCommand('copy'); } catch (e2) { /* ignore */ }
        view.setSelectionRange(view.value.length, view.value.length);
      }
    });
    const close = el('button', 'btn'); close.textContent = '关闭';
    close.addEventListener('click', closeDialog);
    row.append(copy, close);
    body.append(view, row);
    win.append(tb, body);
    layer.append(back, win);
    view.scrollTop = view.scrollHeight;
  });
}

// ---------------------------------------------------------------- menu bar
let openMenuEl = null;
function closeMenu() {
  if (openMenuEl) { openMenuEl.popup.remove(); openMenuEl.item.classList.remove('open'); openMenuEl = null; }
  document.querySelectorAll('#layers .menu-popup').forEach((p) => p.remove());
}
function openMenu(itemEl, entries) {
  if (openMenuEl && openMenuEl.item === itemEl) { closeMenu(); return; }
  closeMenu();
  const pop = el('div', 'menu-popup');
  for (const entry of entries) {
    if (entry === '-') { pop.appendChild(el('div', 'menu-sep')); continue; }
    const it = el('div', 'menu-entry');
    it.textContent = entry.label;
    it.addEventListener('mousedown', (e) => {
      e.preventDefault(); e.stopPropagation();
      closeMenu();
      entry.action();
    });
    pop.appendChild(it);
  }
  document.getElementById('layers').appendChild(pop);
  const r = itemEl.getBoundingClientRect();
  pop.style.left = `${Math.round(r.left)}px`;
  pop.style.top = `${Math.round(r.bottom - 3)}px`;
  itemEl.classList.add('open');
  openMenuEl = { item: itemEl, popup: pop };
}
async function quitApp() {
  await saveSettingsNow();
  try { await saveFaceCache(); } catch (e) { /* ignore */ }
  try { await invoke('quit_app'); } catch (e) { window.close(); }
}

// ---------------------------------------------------------------- init
let cbFilter, cbScale, spLevel, spWorkers, spOffX, spOffY;

function defaultWorkers() {
  const cpu = navigator.hardwareConcurrency || 4;
  return Math.max(2, Math.min(4, Math.floor(cpu / 2)));
}

function setupControls() {
  pvEl = $('preview'); pvContent = $('previewContent'); pvBase = $('imgBase'); pvFace = $('imgFace');
  pvPlaceholder = $('previewPlaceholder');

  cbFilter = createCombo($('cbFilter'), ['全部', '仅含差分表情', '仅 _rw', '仅 _n', '排除背景部件'], () => { applyFilter(); scheduleSaveSettings(); });
  cbScale = createCombo($('cbScale'), ['原始纹理', '游戏布局'], () => scheduleSaveSettings());
  comboSet(cbScale, 1, false);

  spLevel = createSpin($('spLevel'), { min: 0, max: 9, value: 0, onChange: () => scheduleSaveSettings() });
  spWorkers = createSpin($('spWorkers'), { min: 1, max: 32, value: defaultWorkers(), onChange: () => scheduleSaveSettings() });
  spOffX = createSpin($('spOffX'), { min: -999, max: 999, value: 0, onChange: () => onFaceOffsetChanged() });
  spOffY = createSpin($('spOffY'), { min: -999, max: 999, value: 0, onChange: () => onFaceOffsetChanged() });
}

function bindEvents() {
  // checkboxes in options
  const chkWraps = [
    ['chkWrapParts', 'parts'],
    ['chkWrapCrop', 'crop'],
    ['chkWrapSkip', 'skip'],
    ['chkWrapOverlay', 'overlay'],
  ];
  for (const [id, key] of chkWraps) {
    const wrap = $(id);
    setCheckbox(wrap, S.chk[key]);
    wrap.addEventListener('click', () => {
      S.chk[key] = !S.chk[key];
      setCheckbox(wrap, S.chk[key]);
      scheduleSaveSettings();
      if (key === 'overlay' && S.selectedName) schedulePreview();
    });
  }

  // paths
  $('edRoot').addEventListener('change', () => { setRoot($('edRoot').value.trim(), true); });
  $('edOut').addEventListener('change', () => { setOut($('edOut').value.trim(), false); });
  $('btnRoot').addEventListener('click', chooseRoot);
  $('btnOut').addEventListener('click', chooseOut);
  $('btnOpen').addEventListener('click', openOutDir);

  // list toolbar
  $('btnAll').addEventListener('click', () => setAllChecked(true));
  $('btnNone').addEventListener('click', () => setAllChecked(false));
  $('btnInv').addEventListener('click', invertChecked);
  $('btnOnlyChecked').addEventListener('click', onOnlyCheckedToggle);
  $('btnShowHx').addEventListener('click', toggleShowHx);

  // search
  const edSearch = $('edSearch');
  edSearch.addEventListener('input', () => { $('btnClear').classList.toggle('show', !!edSearch.value); applyFilter(); });
  $('btnClear').addEventListener('click', () => {
    edSearch.value = '';
    $('btnClear').classList.remove('show');
    applyFilter();
  });

  // options controls save
  // (combos/spins are created in setupControls)

  // preview buttons
  $('btnZoomOut').addEventListener('click', () => pvZoomBy(1 / 1.25));
  $('btnZoomIn').addEventListener('click', () => pvZoomBy(1.25));
  $('btnZoom11').addEventListener('click', pvZoomReset);
  $('btnFit').addEventListener('click', pvFit);

  // preview interactions
  pvEl.addEventListener('wheel', (e) => {
    if (!PV.has) return;
    e.preventDefault();
    const dy = e.deltaY;
    if (!dy) return;
    const delta = (Math.abs(dy) >= 80 && Math.abs(dy) <= 130) ? Math.sign(dy) * 120 : dy;
    const rect = pvEl.getBoundingClientRect();
    const anchor = { x: e.clientX - rect.left - 1, y: e.clientY - rect.top - 1 };
    pvZoomBy(Math.pow(1.0018, -delta), anchor);
  }, { passive: false });
  let panState = null;
  pvEl.addEventListener('mousedown', (e) => {
    if (e.button !== 0 || !PV.has) return;
    e.preventDefault();
    panState = { x: e.clientX, y: e.clientY, tx: PV.tx, ty: PV.ty };
    pvEl.classList.add('dragging');
  });
  window.addEventListener('mousemove', (e) => {
    if (panState) {
      PV.tx = panState.tx + (e.clientX - panState.x);
      PV.ty = panState.ty + (e.clientY - panState.y);
      pvClamp(); pvApply();
    }
    handleSplitMove(e);
  });
  window.addEventListener('mouseup', () => {
    if (panState) { panState = null; pvEl.classList.remove('dragging'); }
    handleSplitUp();
  });
  pvEl.addEventListener('dblclick', () => {
    if (!PV.has) return;
    if (PV.scale >= 0.99) pvFit(); else pvZoomReset();
  });
  if (window.ResizeObserver) {
    const ro = new ResizeObserver(() => {
      if (PV.fitting || !PV.has || !PV.autoFit) return;
      if (PV.fitTimer) clearTimeout(PV.fitTimer);
      PV.fitTimer = setTimeout(() => { PV.fitTimer = null; if (PV.has && PV.autoFit) pvFit(); }, 60);
    });
    ro.observe(pvEl);
  }

  // faces strip buttons
  $('btnFacesAll').addEventListener('click', () => setAllFaces(true));
  $('btnFacesNone').addEventListener('click', () => setAllFaces(false));
  $('btnFacesApply').addEventListener('click', facesApplyAll);
  $('btnOffReset').addEventListener('click', () => {
    spOffX.commit(0);
    spOffY.commit(0);
  });

  // footer
  $('btnStart').addEventListener('click', startExport);
  $('btnStop').addEventListener('click', stopExport);
  // virtual list scrolling
  $('tbody').addEventListener('scroll', onListScroll);

  // menus
  const fileEntries = [
    { label: '打开导出目录', action: openOutDir },
    '-',
    { label: '退出', action: quitApp },
  ];
  const helpEntries = [
    { label: '查看日志', action: () => showLogDialog() },
    '-',
    { label: '使用说明', action: () => showHelpDialog() },
    { label: '关于', action: () => msgBox('about', '关于', '') },
  ];
  $('menuFile').addEventListener('mousedown', (e) => { e.preventDefault(); openMenu($('menuFile'), fileEntries); });
  $('menuHelp').addEventListener('mousedown', (e) => { e.preventDefault(); openMenu($('menuHelp'), helpEntries); });
  $('menuFile').addEventListener('mouseenter', () => { if (openMenuEl && openMenuEl.item !== $('menuFile')) openMenu($('menuFile'), fileEntries); });
  $('menuHelp').addEventListener('mouseenter', () => { if (openMenuEl && openMenuEl.item !== $('menuHelp')) openMenu($('menuHelp'), helpEntries); });
  document.addEventListener('mousedown', (e) => {
    if (openMenuEl && !e.target.closest('.menu-popup') && !e.target.closest('.menu-item')) closeMenu();
    if (openComboObj && !e.target.closest('.combo-list') && !e.target.closest('.combo')) comboClose();
  }, true);
  document.addEventListener('keydown', dialogKeyHandler);

  // splitter drag
  $('splitHandle').addEventListener('mousedown', (e) => {
    if (e.button !== 0) return;
    e.preventDefault();
    splitState = { x: e.clientX, w: $('leftCard').getBoundingClientRect().width };
  });
}

let splitState = null;
function handleSplitMove(e) {
  if (!splitState) return;
  const sp = $('splitter');
  const total = sp.clientWidth;
  let w = splitState.w + (e.clientX - splitState.x);
  w = Math.max(428, Math.min(total - 420 - 6, w));
  const lc = $('leftCard');
  lc.style.flex = `0 0 ${w}px`;
  lc.style.width = `${w}px`;
}
function handleSplitUp() {
  if (splitState) { splitState = null; document.body.style.cursor = ''; }
}

function bindBackendEvents() {
  listenEvent('face-counts', (ev) => onFaceCounts(ev.payload));
  listenEvent('face-counts-done', (ev) => onFaceCountsDone(ev.payload));
  listenEvent('export-progress', (ev) => {
    const p = ev.payload;
    if (!S.running || !S.exportGen || p.gen !== S.exportGen) return;
    if (p.ok && !p.count) {
      setStatus(p.name, STATUS_SKIP, p.skipped ? `已存在 ${p.skipped}` : '无匹配表情');
      S.skippedJobs++;
    } else if (p.ok) {
      setStatus(p.name, STATUS_DONE, `${pyFloatStr(p.seconds)}s`);
      S.okJobs++;
    } else {
      setStatus(p.name, STATUS_FAIL, '');
      S.failedJobs++;
      logLine(`[失败] ${p.name}: ${p.error}`);
    }
    S.doneJobs++;
    updateProgressUI();
  });
  listenEvent('export-finished', (ev) => {
    const p = ev.payload;
    if (!S.running || !S.exportGen || p.gen !== S.exportGen) return;
    S.exportGen = 0;
    finishExport();
  });

  // drag & drop folders
  try {
    if (TAURI && TAURI.webview && TAURI.webview.getCurrentWebview) {
      TAURI.webview.getCurrentWebview().onDragDropEvent((event) => {
        if (!event || !event.payload || event.payload.type !== 'drop') return;
        (async () => {
          for (const path of (event.payload.paths || [])) {
            if (!(await pathIsDir(path))) continue;
            let p = path;
            const inner = joinPath(path, 'AssetBundles');
            if (await pathIsDir(joinPath(inner, 'painting'))) p = inner;
            if (await pathIsDir(joinPath(p, 'painting'))) {
              await setRoot(p, true);
              logLine(`从拖放载入素材目录：${p}`);
              break;
            }
          }
        })();
      });
    }
  } catch (e) { /* ignore */ }
}

async function restoreSettings() {
  let st = {};
  try { st = (await invoke('load_settings')) || {}; } catch (e) { st = {}; }
  let root = typeof st.root === 'string' ? st.root : '';
  const out = typeof st.out === 'string' ? st.out : '';
  if (root && !(await pathIsDir(joinPath(root, 'painting')))) root = '';
  $('edRoot').value = root;
  $('edOut').value = out;

  if (!st.level_zero_default) {
    st.level = 0;
    st.level_zero_default = true;
    try { await invoke('save_settings', { data: Object.assign({}, st, { root, out }) }); } catch (e) { /* ignore */ }
  }
  spLevel.setValue(Number.isFinite(+st.level) ? +st.level : 0);
  spWorkers.setValue(Number.isFinite(+st.workers) ? +st.workers : defaultWorkers());
  S.chk.parts = !!st.parts;
  S.chk.crop = !!st.crop;
  S.chk.skip = st.skip === undefined || st.skip === null ? true : !!st.skip;
  S.chk.overlay = !!st.overlay;
  setCheckbox($('chkWrapParts'), S.chk.parts);
  setCheckbox($('chkWrapCrop'), S.chk.crop);
  setCheckbox($('chkWrapSkip'), S.chk.skip);
  setCheckbox($('chkWrapOverlay'), S.chk.overlay);
  let idx = st.scale_mode === undefined || st.scale_mode === null ? 1 : Math.trunc(Number(st.scale_mode));
  if (!Number.isFinite(idx) || idx < 0 || idx > 1) idx = 1;
  comboSet(cbScale, idx, false);

  if (root) await setRoot(root, true);
  if (out) setOut(out, false);
  if (!root) logLine('欢迎使用：请先选择素材根目录（AssetBundles）和导出目录');
}

async function init() {
  setupControls();
  bindEvents();
  bindBackendEvents();
  await restoreSettings();
  const er = $('edRoot');
  if (er) er.focus();
}

if (document.readyState === 'loading') {
  window.addEventListener('DOMContentLoaded', () => { init(); });
} else {
  init();
}
