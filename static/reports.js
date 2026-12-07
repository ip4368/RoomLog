'use strict';
/* RoomLog — Reports: how rooms and equipment are used (docs/utilisation-reports.md).
   Uses the helpers in app.js (h, GET, isoDate, toast, …), loaded alongside it. */

const DAY_NAMES = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];
const DAY_SHORT = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];
const FILL_LABELS = ['Under a quarter full', 'A quarter to half full', 'Half to completely full', 'Over capacity'];
const PERIODS = [
  ['w4', 'Last 4 weeks'], ['m3', 'Last 3 months'], ['m12', 'Last 12 months'],
  ['ytd', 'This year'], ['ly', 'Last year'], ['custom', 'Custom'],
];

// ------------------------------------------------------------------ helpers

const svgNS = 'http://www.w3.org/2000/svg';
function svg(tag, attrs, ...children) {
  const el = document.createElementNS(svgNS, tag);
  for (const [k, v] of Object.entries(attrs || {})) if (v !== null && v !== undefined) el.setAttribute(k, v);
  for (const c of children.flat(Infinity)) if (c !== null && c !== undefined && c !== false) el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  return el;
}

/**
 * Replaces an element's children. Unlike the DOM's own replaceChildren, it
 * flattens arrays and skips null/false, as h() does (the DOM would insert
 * "[object HTMLDivElement]" or "null" as text).
 */
function put(el, ...children) {
  el.replaceChildren(...children.flat(Infinity).filter((c) => c !== null && c !== undefined && c !== false));
}

const share = (part, whole) => (whole > 0 ? part / whole : 0);
const pct = (x) => `${Math.round(x * 100)}%`;
function hoursText(min) {
  const h = min / 60;
  if (h === 0) return '0 h';
  return h < 10 ? `${h.toFixed(1).replace(/\.0$/, '')} h` : `${Math.round(h).toLocaleString()} h`;
}
const hourLabel = (hr) => `${pad(hr)}:00`;
const shortDate = (s) => toDate(s).toLocaleDateString(undefined, { day: 'numeric', month: 'short', year: 'numeric' });
const monthLabel = (ym) => new Date(`${ym}-01T00:00`).toLocaleDateString(undefined, { month: 'short', year: '2-digit' });
const plural = (n, one, many = `${one}s`) => `${n.toLocaleString()} ${n === 1 ? one : many}`;

function addDays(d, n) { const x = new Date(d); x.setDate(x.getDate() + n); return x; }
function addMonths(d, n) { const x = new Date(d); x.setMonth(x.getMonth() + n); return x; }

/** The dates a preset covers, ending today. */
function presetRange(key) {
  const today = new Date();
  today.setHours(0, 0, 0, 0);
  switch (key) {
    case 'w4': return [addDays(today, -27), today];
    case 'm3': return [addDays(addMonths(today, -3), 1), today];
    case 'ytd': return [new Date(today.getFullYear(), 0, 1), today];
    case 'ly': return [new Date(today.getFullYear() - 1, 0, 1), new Date(today.getFullYear() - 1, 11, 31)];
    default: return [addDays(addMonths(today, -12), 1), today];
  }
}

/** The same length of time just before. */
function previousRange(from, to) {
  const f = new Date(`${from}T00:00`);
  const t = new Date(`${to}T00:00`);
  const days = Math.round((t - f) / 86400000);
  const prevTo = addDays(f, -1);
  return [isoDate(addDays(prevTo, -days)), isoDate(prevTo)];
}

// One tooltip for every chart: values lead, labels follow (text only).
let vizTip;
function tip(ev, title, rows) {
  if (!vizTip) {
    vizTip = h('div', { class: 'viz-tip', role: 'tooltip' });
    document.body.append(vizTip);
  }
  put(vizTip, 
    h('div', { class: 'viz-tip-title' }, title),
    rows.map(([value, label, swatch]) => h('div', { class: 'viz-tip-row' },
      swatch ? h('span', { class: `viz-key ${swatch}` }) : null,
      h('strong', {}, value), label ? h('span', { class: 'muted' }, ` ${label}`) : null)));
  vizTip.hidden = false;
  const r = ev.target.getBoundingClientRect();
  const x = ev.clientX !== undefined && ev.type.startsWith('pointer') ? ev.clientX : r.left + r.width / 2;
  const y = ev.clientY !== undefined && ev.type.startsWith('pointer') ? ev.clientY : r.top;
  const w = vizTip.offsetWidth;
  vizTip.style.left = `${Math.max(8, Math.min(window.innerWidth - w - 8, x - w / 2))}px`;
  vizTip.style.top = `${Math.max(8, y - vizTip.offsetHeight - 12)}px`;
}
function hideTip() { if (vizTip) vizTip.hidden = true; }
/** Hover and keyboard focus show the same details. */
function withTip(el, title, rows) {
  const show = (ev) => tip(ev, typeof title === 'function' ? title() : title, typeof rows === 'function' ? rows() : rows);
  el.addEventListener('pointermove', show);
  el.addEventListener('focus', show);
  el.addEventListener('pointerleave', hideTip);
  el.addEventListener('blur', hideTip);
  if (!el.hasAttribute('tabindex') && el.tagName !== 'BUTTON') el.setAttribute('tabindex', '0');
  return el;
}

/** Every chart has its numbers as a table too. */
function tableView(headers, rows, label = 'Show as a table') {
  return h('details', { class: 'viz-table' }, h('summary', {}, label),
    h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, headers.map((x, i) => h('th', { class: i ? 'num' : '' }, x)))),
      h('tbody', {}, rows.map((r) => h('tr', {}, r.map((c, i) => h('td', { class: i ? 'num' : '' }, c))))))));
}

function legend(items) {
  return h('div', { class: 'viz-legend' }, items.map(([cls, label]) => h('span', {}, h('span', { class: `viz-swatch ${cls}` }), label)));
}

function statTile(label, value, sub, delta) {
  return h('div', { class: 'stat' },
    h('div', { class: 'stat-label' }, label),
    h('div', { class: 'stat-value' }, value),
    delta ? h('div', { class: `stat-delta ${delta.cls}` }, delta.text) : null,
    sub ? h('div', { class: 'stat-sub muted small' }, sub) : null);
}

function csvCell(v) {
  let s = v === null || v === undefined ? '' : String(v);
  if (/^[=+\-@\t\r]/.test(s)) s = `'${s}`;
  return /[",\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}
function downloadCsv(name, headers, rows) {
  const text = '﻿' + [headers, ...rows].map((r) => r.map(csvCell).join(',')).join('\r\n') + '\r\n';
  const a = h('a', { href: URL.createObjectURL(new Blob([text], { type: 'text/csv' })), download: name });
  document.body.append(a);
  a.click();
  setTimeout(() => { URL.revokeObjectURL(a.href); a.remove(); }, 1000);
}

// ------------------------------------------------------------------- page

async function pageReports() {
  const q = new URLSearchParams(location.search);
  const state = {
    tab: q.get('tab') === 'equipment' ? 'equipment' : 'rooms',
    period: PERIODS.some(([k]) => k === q.get('period')) ? q.get('period') : 'm12',
    from: q.get('from'), to: q.get('to'),
    rooms: q.get('rooms') ? new Set(q.get('rooms').split(',').map(Number)) : null,
    crunch: null,
    node: q.get('item'),
    showAll: false,
  };
  if (state.period !== 'custom' || !state.from || !state.to) {
    const [f, t] = presetRange(state.period);
    [state.from, state.to] = [isoDate(f), isoDate(t)];
  }

  const periodSel = h('select', { 'aria-label': 'Period' }, PERIODS.map(([k, l]) => h('option', { value: k }, l)));
  periodSel.value = state.period;
  const fromIn = h('input', { type: 'date', value: state.from, 'aria-label': 'From' });
  const toIn = h('input', { type: 'date', value: state.to, 'aria-label': 'To' });
  const custom = h('span', { class: 'row tight' }, fromIn, h('span', { class: 'muted' }, 'to'), toIn);
  const tabs = h('div', { class: 'seg', role: 'tablist' });
  const roomChips = h('div', { class: 'chips' });
  const csvMenu = h('details', { class: 'menu' }, h('summary', { class: 'btn' }, 'Download CSV'), h('div', { class: 'menu-items' }));
  const printBtn = h('button', { onclick: () => window.print() }, 'Print / save as PDF');
  const note = h('div');
  const printHead = h('div', { class: 'print-only' });
  const roomsTab = h('div', { class: 'report-tab' });
  const equipTab = h('div', { class: 'report-tab' });
  const body = h('div', { class: 'report-body' }, roomsTab, equipTab);

  render(
    printHead,
    h('div', { class: 'row no-print' }, h('h1', {}, 'Reports'), h('span', { class: 'spacer' }), tabs),
    h('p', { class: 'muted no-print' }, 'How much the rooms and equipment are used, from what was booked. Share it with the printable report or a spreadsheet.'),
    h('div', { class: 'filters no-print' }, periodSel, custom, h('span', { class: 'spacer' }), printBtn, csvMenu),
    h('div', { class: 'no-print' }, roomChips),
    note,
    body,
  );

  let rooms = null;
  let previous = null;
  let equipment = null;

  const syncUrl = () => {
    const p = new URLSearchParams({ tab: state.tab, period: state.period });
    if (state.period === 'custom') { p.set('from', state.from); p.set('to', state.to); }
    if (state.rooms) p.set('rooms', [...state.rooms].join(','));
    if (state.node && state.tab === 'equipment') p.set('item', state.node);
    history.replaceState(null, '', `/admin/reports?${p}`);
  };

  const drawTabs = () => {
    put(tabs, ...[['rooms', 'Rooms'], ['equipment', 'Equipment']].map(([k, l]) => h('button', {
      role: 'tab', 'aria-selected': String(state.tab === k), class: state.tab === k ? 'active' : '',
      onclick: () => { state.tab = k; drawAll(); },
    }, l)));
    roomsTab.hidden = state.tab !== 'rooms';
    equipTab.hidden = state.tab !== 'equipment';
    roomChips.hidden = state.tab !== 'rooms';
    custom.hidden = state.period !== 'custom';
  };

  const defaultRooms = () => new Set(rooms.rooms.filter((r) => (r.bookable && !r.removed) || r.busy_minutes > 0).map((r) => r.id));
  const selected = () => state.rooms || defaultRooms();

  const drawChips = () => {
    if (!rooms) return;
    const sel = selected();
    const toggle = (id) => {
      // From "all", a room on its own; after that, add and remove.
      const next = state.rooms ? new Set(sel) : new Set();
      if (next.has(id)) next.delete(id); else next.add(id);
      state.rooms = next.size ? next : null;
      drawAll();
    };
    put(roomChips, h('span', { class: 'muted small' }, 'Rooms:'),
      h('button', { class: `chip ${state.rooms ? '' : 'on'}`, 'aria-pressed': String(!state.rooms), onclick: () => { state.rooms = null; drawAll(); } }, 'All bookable'),
      ...rooms.rooms.filter((r) => r.open_minutes > 0 || r.busy_minutes > 0 || r.out_of_hours_minutes > 0).map((r) => h('button', {
        class: `chip ${state.rooms && sel.has(r.id) ? 'on' : ''}`, 'aria-pressed': String(!!state.rooms && sel.has(r.id)),
        onclick: () => toggle(r.id),
      }, r.name, r.removed ? ' (removed)' : '')));
  };

  const drawNote = () => {
    const p = (state.tab === 'rooms' ? rooms : equipment)?.period;
    if (!p) return put(note);
    const bits = [];
    if (p.includes_reconstructed) {
      bits.push(h('p', {}, p.recording_since
        ? `RoomLog has kept a record of room use since ${shortDate(p.recording_since)}. Earlier figures are worked out from the schedule as it is now, so events since changed or removed may be missing or shown as they are today.`
        : 'Some figures are worked out from the schedule as it is now.'));
    }
    if (new Date(p.measured_until) < new Date(`${p.to}T23:59`)) {
      bits.push(h('p', {}, `Figures run to ${fmtDT(p.measured_until)}: only what has already happened is counted.`));
    }
    put(note, bits.length ? h('div', { class: 'banner info small' }, bits) : null);
  };

  const drawPrintHead = () => {
    put(printHead, 
      h('h1', {}, `${churchName}: how our rooms and equipment are used`),
      h('p', {}, `${fmtDate(`${state.from}T00:00`)} to ${fmtDate(`${state.to}T00:00`)}`),
      h('p', { class: 'muted small' }, `Prepared ${fmtDate(new Date())} from RoomLog. Figures show what was booked, not who came: a booking that wasn't used counts unless its date was cancelled.`));
  };

  const drawCsvMenu = () => {
    const items = csvMenu.querySelector('.menu-items');
    const close = () => csvMenu.removeAttribute('open');
    put(items, 
      h('button', { onclick: () => { close(); if (rooms) roomsCsv(rooms, state); } }, 'Rooms summary'),
      h('button', { onclick: () => { close(); if (equipment) equipmentCsv(equipment, state); } }, 'Equipment summary'),
      h('a', { href: `/api/reports/usage.csv?from=${state.from}&to=${state.to}`, onclick: close }, 'Every event and booking (one row each)'));
  };

  function drawAll() {
    syncUrl();
    drawTabs();
    drawChips();
    drawNote();
    drawPrintHead();
    drawCsvMenu();
    if (rooms) drawRooms(roomsTab, rooms, previous, selected(), state, (fn) => { fn(); drawAll(); });
    if (equipment) drawEquipment(equipTab, equipment, state, (fn) => { fn(); drawAll(); });
  }

  let loading = 0;
  async function load() {
    const ticket = ++loading;
    body.classList.add('loading');
    const range = `from=${state.from}&to=${state.to}`;
    const [pf, pt] = previousRange(state.from, state.to);
    try {
      const [r, p, e] = await Promise.all([
        GET(`/api/reports/rooms?${range}`),
        GET(`/api/reports/rooms?from=${pf}&to=${pt}`).catch(() => null),
        GET(`/api/reports/equipment?${range}`),
      ]);
      if (ticket !== loading) return;
      [rooms, previous, equipment] = [r, p, e];
      // Rooms picked before that aren't in this period any more.
      if (state.rooms) {
        const ids = new Set(rooms.rooms.map((x) => x.id));
        state.rooms = new Set([...state.rooms].filter((id) => ids.has(id)));
        if (!state.rooms.size) state.rooms = null;
      }
      drawAll();
    } catch (err) {
      toast(err.message, true);
    } finally {
      if (ticket === loading) body.classList.remove('loading');
    }
  }

  periodSel.addEventListener('change', () => {
    state.period = periodSel.value;
    if (state.period !== 'custom') {
      const [f, t] = presetRange(state.period);
      [state.from, state.to] = [isoDate(f), isoDate(t)];
      fromIn.value = state.from;
      toIn.value = state.to;
    }
    drawTabs();
    load();
  });
  const customChanged = () => {
    if (!fromIn.value || !toIn.value) return;
    [state.from, state.to] = [fromIn.value, toIn.value];
    load();
  };
  fromIn.addEventListener('change', customChanged);
  toIn.addEventListener('change', customChanged);

  drawTabs();
  await load();
}

// ------------------------------------------------------------------ rooms

/** The selected rooms added together. */
function combine(data, sel) {
  const rs = data.rooms.filter((r) => sel.has(r.id));
  const sum = (k) => rs.reduce((a, r) => a + r[k], 0);
  const cells = (k) => Array.from({ length: 168 }, (_, i) => rs.reduce((a, r) => a + r[k][i], 0));
  return {
    rooms: rs,
    open: sum('open_minutes'), busy: sum('busy_minutes'), church: sum('church_minutes'), booking: sum('booking_minutes'),
    out: sum('out_of_hours_minutes'), occurrences: sum('occurrences'), cancelled: sum('cancelled'),
    heatBusy: cells('heat_busy'), heatOpen: cells('heat_open'), heatOut: cells('heat_out'),
    months: data.months.map((m, i) => rs.reduce((a, r) => [a[0] + r.months[i][0], a[1] + r.months[i][1]], [0, 0])),
  };
}

function busiest(c) {
  let best = null;
  for (let i = 0; i < 168; i++) {
    // Ignore slots that were hardly ever open.
    if (c.heatOpen[i] < 120) continue;
    const s = share(c.heatBusy[i], c.heatOpen[i]);
    if (!best || s > best.s) best = { i, s };
  }
  return best;
}

function drawRooms(el, data, prev, sel, state, update) {
  const c = combine(data, sel);
  if (!c.rooms.length) {
    put(el, h('p', { class: 'muted' }, 'Pick at least one room.'));
    return;
  }
  const util = share(c.busy, c.open);
  let delta = null;
  if (prev) {
    const pc = combine(prev, new Set([...sel].filter((id) => prev.rooms.some((r) => r.id === id))));
    // Only against a period with something in it: nothing recorded isn't 0%.
    if (pc.open > 0 && pc.busy > 0) {
      const d = Math.round((util - share(pc.busy, pc.open)) * 100);
      delta = { cls: 'neutral', text: d === 0 ? 'Same as the period before' : `${d > 0 ? '▲' : '▼'} ${Math.abs(d)} points on the period before` };
    }
  }
  const top = busiest(c);
  const req = data.requests;
  const [taken, takenMinutes] = c.rooms.reduce(([n, m], r) => {
    const x = req.room_taken_by_room[r.id] || [0, 0];
    return [n + x[0], m + x[1]];
  }, [0, 0]);

  put(el, 
    h('div', { class: 'stats' },
      h('div', { class: 'stat stat-hero' },
        h('div', { class: 'stat-label' }, 'Of opening hours booked'),
        h('div', { class: 'stat-value' }, pct(util)),
        delta ? h('div', { class: `stat-delta ${delta.cls}` }, delta.text) : null,
        h('div', { class: 'stat-sub muted small' }, `${hoursText(c.busy)} of ${hoursText(c.open)} across ${plural(c.rooms.length, 'room')}`)),
      statTile('Busiest time', top ? `${DAY_SHORT[Math.floor(top.i / 24)]} ${hourLabel(top.i % 24)}` : '—',
        top ? `${pct(top.s)} of that hour booked, on average` : 'Nothing booked yet'),
      statTile('Turned away: room taken', taken.toLocaleString(),
        taken ? `${hoursText(takenMinutes)} asked for in rooms already booked` : 'Nobody turned away because the room was taken'),
      statTile('Outside opening hours', hoursText(c.out), c.out ? 'Booked outside the hours set for the room' : 'Everything was within opening hours')),

    heatmapCard(c, data),
    roomBarsCard(data, sel, state, update),
    trendCard(c, data),
    crunchCard(data, state, update),
    fillCard(c),
    requestsCard(req),
    h('p', { class: 'muted small' }, `Opening hours: ${data.church_hours} unless a room has its own (Rooms page). `,
      'Figures show what was booked, not who came: a booking that wasn\'t used counts unless its date was cancelled.'),
  );
}

function heatClass(s) {
  if (s <= 0) return 'heat-0';
  const steps = [0.1, 0.25, 0.4, 0.55, 0.7, 0.85];
  return `heat-${steps.filter((x) => s > x).length + 1}`;
}

/** Days × hours, coloured by how much of the open time was booked. */
function heatmap(cell, hours, { label }) {
  const grid = h('div', { class: 'heatmap', role: 'grid', 'aria-label': label, style: `grid-template-columns: 3rem repeat(${hours.length}, minmax(0, 1fr))` },
    h('div', {}), hours.map((hr) => h('div', { class: 'heat-hour' }, hr % 2 === hours[0] % 2 ? pad(hr) : '')));
  for (let d = 0; d < 7; d++) {
    grid.append(h('div', { class: 'heat-day' }, DAY_SHORT[d]));
    for (const hr of hours) {
      const x = cell(d, hr);
      const box = h('div', { class: `heat-cell ${x.cls}`, role: 'gridcell', 'aria-label': `${DAY_NAMES[d]} ${hourLabel(hr)}: ${x.text}` });
      withTip(box, `${DAY_NAMES[d]} ${hourLabel(hr)}–${hourLabel(hr + 1)}`, x.rows);
      grid.append(box);
    }
  }
  return grid;
}

function heatmapCard(c, data) {
  let lo = 24, hi = -1;
  for (let i = 0; i < 168; i++) {
    if (c.heatOpen[i] > 0 || c.heatOut[i] > 0) { lo = Math.min(lo, i % 24); hi = Math.max(hi, i % 24); }
  }
  if (hi < 0) return h('div', { class: 'card' }, h('h2', {}, 'When rooms are in use'), h('p', { class: 'muted' }, 'These rooms have no opening hours.'));
  const hours = Array.from({ length: hi - lo + 1 }, (_, k) => lo + k);
  const cell = (d, hr) => {
    const i = d * 24 + hr;
    const [b, o, out] = [c.heatBusy[i], c.heatOpen[i], c.heatOut[i]];
    if (o === 0) {
      return out > 0
        ? { cls: 'heat-closed heat-out', text: `closed, but ${hoursText(out)} booked`, rows: [[hoursText(out), 'booked outside opening hours']] }
        : { cls: 'heat-closed', text: 'closed', rows: [['Closed', '']] };
    }
    const s = share(b, o);
    const rows = [[pct(s), 'of open time booked'], [hoursText(b), `of ${hoursText(o)} open`]];
    if (out > 0) rows.push([hoursText(out), 'booked outside opening hours']);
    return { cls: heatClass(s) + (out > 0 ? ' heat-out' : ''), text: `${pct(s)} booked`, rows };
  };
  const rows = DAY_NAMES.map((name, d) => [name, ...hours.map((hr) => {
    const i = d * 24 + hr;
    return c.heatOpen[i] ? pct(share(c.heatBusy[i], c.heatOpen[i])) : (c.heatOut[i] ? 'closed (used)' : 'closed');
  })]);
  return h('div', { class: 'card' },
    h('h2', {}, 'When rooms are in use'),
    h('p', { class: 'muted small' }, `Each square is one hour of the week: how much of the time the selected rooms were open in that hour was booked, over ${plural(data.months.length, 'month')}.`),
    heatmap(cell, hours, { label: 'Share of open time booked, by day and hour' }),
    h('div', { class: 'viz-legend heat-legend' },
      h('span', {}, h('span', { class: 'viz-swatch heat-0' }), 'None'),
      ['1–10%', '10–25%', '25–40%', '40–55%', '55–70%', '70–85%', '85–100%'].map((l, k) => h('span', {}, h('span', { class: `viz-swatch heat-${k + 1}` }), l)),
      h('span', {}, h('span', { class: 'viz-swatch heat-closed' }), 'Closed'),
      h('span', {}, h('span', { class: 'viz-swatch heat-closed heat-out' }), 'Booked outside opening hours')),
    tableView(['Day', ...hours.map(hourLabel)], rows));
}

function roomBarsCard(data, sel, state, update) {
  const list = data.rooms.filter((r) => r.open_minutes > 0 || r.busy_minutes > 0)
    .map((r) => ({ ...r, u: share(r.busy_minutes, r.open_minutes) }))
    .sort((a, b) => b.u - a.u || a.name.localeCompare(b.name));
  const focused = state.rooms && state.rooms.size === 1 ? [...state.rooms][0] : null;
  const rows = list.map((r) => {
    const cw = share(r.church_minutes, r.open_minutes) * 100;
    const bw = share(r.booking_minutes, r.open_minutes) * 100;
    const row = h('button', {
      class: `bar-row ${sel.has(r.id) ? '' : 'dim'}`, type: 'button',
      'aria-label': `${r.name}: ${pct(r.u)} booked. ${focused === r.id ? 'Show all rooms' : 'Show only this room'}`,
      onclick: () => update(() => { state.rooms = focused === r.id ? null : new Set([r.id]); }),
    },
    h('span', { class: 'bar-name' }, r.name, r.removed ? h('span', { class: 'muted small' }, ' (removed)') : null),
    h('span', { class: 'bar-track' },
      cw > 0 ? h('span', { class: 'bar-seg series-1', style: `width:${cw}%` }) : null,
      bw > 0 ? h('span', { class: 'bar-seg series-2', style: `width:${bw}%` }) : null),
    h('span', { class: 'bar-value' }, pct(r.u)));
    return withTip(row, r.name, [
      [pct(r.u), `of ${hoursText(r.open_minutes)} open booked`],
      [hoursText(r.church_minutes), 'church events', 'series-1'],
      [hoursText(r.booking_minutes), 'room bookings', 'series-2'],
      ...(r.out_of_hours_minutes ? [[hoursText(r.out_of_hours_minutes), 'outside opening hours']] : []),
    ]);
  });
  return h('div', { class: 'card' },
    h('h2', {}, 'How busy each room is'),
    h('p', { class: 'muted small' }, 'Share of each room\'s opening hours that was booked. Choose a room to see just that room.'),
    legend([['series-1', 'Church events'], ['series-2', 'Room bookings']]),
    h('div', { class: 'bars' }, rows),
    tableView(['Room', 'Booked', 'Open hours', 'Church events', 'Room bookings', 'Outside opening hours'],
      list.map((r) => [r.name, pct(r.u), hoursText(r.open_minutes), hoursText(r.church_minutes), hoursText(r.booking_minutes), hoursText(r.out_of_hours_minutes)])));
}

function trendCard(c, data) {
  if (data.months.length < 2) return null;
  const vals = c.months.map(([b, o]) => share(b, o));
  const max = Math.max(0.05, ...vals);
  const top = vals.indexOf(Math.max(...vals));
  const cols = data.months.map((m, i) => {
    const label = i === top || i === vals.length - 1 ? pct(vals[i]) : '';
    const col = h('div', { class: 'col' },
      h('div', { class: 'col-plot' }, h('span', { class: 'col-value' }, label),
        h('span', { class: 'col-bar series-1', style: `height:${(vals[i] / max) * 100}%` })),
      h('div', { class: 'col-label' }, data.months.length > 13 && i % 2 ? '' : monthLabel(m)));
    return withTip(col, monthLabel(m), [[pct(vals[i]), 'of open time booked'], [hoursText(c.months[i][0]), `of ${hoursText(c.months[i][1])} open`]]);
  });
  return h('div', { class: 'card' },
    h('h2', {}, 'Month by month'),
    h('p', { class: 'muted small' }, 'Share of opening hours booked in the selected rooms, each month.'),
    h('div', { class: 'columns' }, cols),
    tableView(['Month', 'Booked', 'Booked hours', 'Open hours'], data.months.map((m, i) => [monthLabel(m), pct(vals[i]), hoursText(c.months[i][0]), hoursText(c.months[i][1])])));
}

function crunchCard(data, state, update) {
  const list = data.crunch;
  if (!list.length) return null;
  const pick = list.find((x) => x.min_capacity === state.crunch) || list.find((x) => x.minutes > 0) || list[0];
  const name = (x) => (x.min_capacity ? `Seats ${x.min_capacity}+` : 'Any room');
  const roomNames = (x) => x.rooms.map((id) => data.rooms.find((r) => r.id === id)?.name).filter(Boolean).join(', ');
  const max = Math.max(...pick.heat, 1);
  const hours = [];
  for (let hr = 0; hr < 24; hr++) if ([0, 1, 2, 3, 4, 5, 6].some((d) => pick.heat[d * 24 + hr] > 0)) hours.push(hr);
  return h('div', { class: 'card' },
    h('h2', {}, 'When there was no room free'),
    h('p', { class: 'muted small' }, 'Hours during the church\'s opening hours when every bookable room of at least that size was booked or closed. This is the clearest sign of not having enough space.'),
    h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, 'Rooms that'), h('th', {}, 'Which'), h('th', { class: 'num' }, 'No room free'), h('th', { class: 'num' }, 'On'))),
      h('tbody', {}, list.map((x) => h('tr', {
        class: `clickable ${x === pick ? 'selected' : ''}`, tabindex: '0',
        onclick: () => update(() => { state.crunch = x.min_capacity; }),
        onkeydown: (ev) => { if (ev.key === 'Enter') update(() => { state.crunch = x.min_capacity; }); },
      },
      h('td', {}, name(x)), h('td', { class: 'small muted' }, roomNames(x)),
      h('td', { class: 'num' }, hoursText(x.minutes)), h('td', { class: 'num' }, plural(x.days, 'day'))))))),
    hours.length ? [
      h('h3', {}, `${name(pick)}: when it happened`),
      heatmap((d, hr) => {
        const m = pick.heat[d * 24 + hr];
        return { cls: heatClass(m / max), text: hoursText(m), rows: [[hoursText(m), 'with no room free']] };
      }, hours, { label: `When no room for ${name(pick)} was free` }),
      h('p', { class: 'muted small' }, 'Darker squares: more hours over the period with no room free.'),
    ] : h('p', { class: 'muted small' }, `There was always a room free (${name(pick).toLowerCase()}).`));
}

function fillCard(c) {
  const rs = c.rooms.filter((r) => r.fill.some((n) => n > 0));
  if (!rs.length) return null;
  return h('div', { class: 'card' },
    h('h2', {}, 'Is the room the right size?'),
    h('p', { class: 'muted small' }, 'Room bookings that said how many people were coming, against the room\'s capacity. Many small groups in a big room may mean a smaller room would do, freeing the big one.'),
    legend(FILL_LABELS.map((l, k) => [`fill-${k}`, k === 3 ? `⚠ ${l}` : l])),
    h('div', { class: 'bars' }, rs.map((r) => {
      const n = r.fill.reduce((a, b) => a + b, 0);
      return withTip(h('div', { class: 'bar-row static' },
        h('span', { class: 'bar-name' }, r.name, h('span', { class: 'muted small' }, ` (${r.capacity})`)),
        h('span', { class: 'segbar' }, r.fill.map((v, k) => (v ? h('span', { class: `fill-${k}`, style: `flex:${v}` }) : null))),
        h('span', { class: 'bar-value' }, plural(n, 'booking'))),
      r.name, r.fill.map((v, k) => [v.toLocaleString(), FILL_LABELS[k].toLowerCase(), `fill-${k}`]));
    })),
    tableView(['Room', 'Capacity', ...FILL_LABELS], rs.map((r) => [r.name, r.capacity, ...r.fill])));
}

function requestsCard(req) {
  const total = Object.values(req.by_status).reduce((a, b) => a + b, 0);
  if (!total && !req.waitlist_turned_away) return null;
  const st = (k) => req.by_status[k] || 0;
  const reasons = Object.entries(req.declined_reasons).sort((a, b) => b[1] - a[1]);
  return h('div', { class: 'card' },
    h('h2', {}, 'Booking requests'),
    h('p', { class: 'muted small' }, 'Requests for dates in this period (all rooms), and what happened to them.'),
    h('div', { class: 'stats compact' },
      statTile('Asked for', total.toLocaleString()),
      statTile('Approved', st('approved').toLocaleString()),
      statTile('Declined', st('declined').toLocaleString()),
      statTile('Cancelled', st('cancelled').toLocaleString()),
      st('pending') ? statTile('Waiting', st('pending').toLocaleString()) : null,
      req.waitlist_turned_away ? statTile('Waitlist, never offered', req.waitlist_turned_away.toLocaleString()) : null),
    reasons.length ? h('dl', { class: 'kv' }, reasons.map(([k, n]) => [h('dt', {}, DECLINE_REASONS[k] || k), h('dd', {}, plural(n, 'request'))])) : null);
}

function roomsCsv(data, state) {
  downloadCsv(`rooms-${state.from}-to-${state.to}.csv`,
    ['Room', 'Capacity', 'Opening hours', 'Open hours', 'Booked hours', 'Booked %', 'Church events (hours)', 'Room bookings (hours)',
      'Outside opening hours (hours)', 'Times used', 'Dates cancelled', 'Turned away: room taken (hours asked)', 'Removed'],
    data.rooms.map((r) => [r.name, r.capacity ?? '', r.hours, (r.open_minutes / 60).toFixed(1), (r.busy_minutes / 60).toFixed(1),
      Math.round(share(r.busy_minutes, r.open_minutes) * 100), (r.church_minutes / 60).toFixed(1), (r.booking_minutes / 60).toFixed(1),
      (r.out_of_hours_minutes / 60).toFixed(1), r.occurrences, r.cancelled,
      ((data.requests.room_taken_by_room[r.id] || [0, 0])[1] / 60).toFixed(1), r.removed ? 'yes' : '']));
}

// -------------------------------------------------------------- equipment

function drawEquipment(el, data, state, update) {
  const nodes = data.nodes;
  const active = (n) => n.stock > 0 || n.peak_asked > 0 || n.short_units > 0;
  const list = state.showAll ? nodes : nodes.filter(active);
  const over = nodes.filter((n) => n.days_over > 0);
  // Topmost items over stock (a kind and its models would say the same thing).
  const overTop = over.filter((n) => !over.some((p) => p.key === n.parent));
  const loans = Object.values(data.loans.by_status).reduce((a, b) => a + b, 0);
  const idle = nodes.filter((n) => !n.kind && n.stock > 0 && n.peak_asked === 0);
  const pick = nodes.find((n) => n.key === state.node);

  put(el, 
    h('div', { class: 'stats' },
      h('div', { class: 'stat stat-hero' },
        h('div', { class: 'stat-label' }, 'Asked for more than we own'),
        h('div', { class: 'stat-value' }, overTop.length.toLocaleString()),
        h('div', { class: 'stat-sub muted small' }, overTop.length
          ? overTop.slice(0, 3).map((n) => `${n.name} (${plural(n.days_over, 'day')})`).join(', ') + (overTop.length > 3 ? '…' : '')
          : 'Everything asked for at once was within what we own')),
      statTile('Loan requests', loans.toLocaleString(), data.loans.short_when_asked
        ? `${data.loans.short_when_asked.toLocaleString()} couldn't be met from what was free when asked` : 'All could be met from what was free'),
      statTile('Groups managed with less', data.manage_with_less.toLocaleString(), 'Dates a church group or booking had less than it usually needs'),
      statTile('Not used at all', idle.length.toLocaleString(), 'Models nobody asked for in this period')),

    pick ? detailCard(pick, data, () => update(() => { state.node = null; })) : null,

    h('div', { class: 'card' },
      h('div', { class: 'row' }, h('h2', { style: 'margin:0' }, 'Equipment against what we own'), h('span', { class: 'spacer' }),
        h('label', { class: 'check small no-print' }, h('input', { type: 'checkbox', checked: state.showAll, onchange: (ev) => update(() => { state.showAll = ev.target.checked; }) }), 'Show everything')),
      h('p', { class: 'muted small' }, 'The most wanted at the same time, by church events, room bookings and loans together. "Asked for" is what was requested; "in use" is what groups had and what went out on loan. A kind counts requests for it or anything under it. Choose a row for the detail.'),
      h('div', { class: 'table-wrap' }, h('table', { class: 'equip' },
        h('thead', {}, h('tr', {},
          h('th', {}, 'Item'), h('th', { class: 'num' }, 'Own'), h('th', { class: 'num' }, 'Most in use at once'),
          h('th', { class: 'num' }, 'Most asked for at once'), h('th', { class: 'num' }, 'Days asked beyond what we own'),
          h('th', { class: 'num' }, 'Loans short'), h('th', { class: 'no-print' }, `Each ${data.bucket}`))),
        h('tbody', {}, list.length ? list.map((n) => h('tr', {
          class: `clickable ${n.kind ? 'kind' : ''} ${pick === n ? 'selected' : ''}`, tabindex: '0',
          onclick: () => update(() => { state.node = state.node === n.key ? null : n.key; }),
          onkeydown: (ev) => { if (ev.key === 'Enter') update(() => { state.node = state.node === n.key ? null : n.key; }); },
        },
        h('td', { style: `padding-left:${0.5 + n.depth * 1.1}rem` }, n.name),
        h('td', { class: 'num' }, n.stock),
        h('td', { class: 'num' }, n.peak_used),
        h('td', { class: 'num' }, n.peak_asked > n.stock ? h('strong', {}, n.peak_asked) : n.peak_asked),
        h('td', { class: 'num' }, n.days_over ? h('span', { class: 'flag' }, '⚠ ', n.days_over) : '—'),
        h('td', { class: 'num' }, n.short_units ? `${n.short_units} on ${plural(n.short_loans, 'loan')}` : '—'),
        h('td', { class: 'no-print' }, sparkline(n))))
          : h('tr', {}, h('td', { colspan: 7, class: 'muted' }, 'Nothing was asked for in this period.')))))),

    idle.length ? h('div', { class: 'card' },
      h('h2', {}, 'Not asked for in this period'),
      h('p', { class: 'muted small' }, 'Models nobody needed for a church event, booking or loan. Worth a look before buying more, or as things to sell or give away.'),
      h('div', {}, idle.map((n) => h('span', { class: 'pill' }, `${n.name} × ${n.stock}`)))) : null,
    h('p', { class: 'muted small' }, 'Compared with what the stock list says we own today.'),
  );
}

function sparkline(n) {
  const w = 96, ht = 24;
  const max = Math.max(1, n.stock, ...n.asked);
  const x = (i) => (n.asked.length > 1 ? (i / (n.asked.length - 1)) * (w - 4) + 2 : w / 2);
  const y = (v) => ht - 2 - (v / max) * (ht - 4);
  const line = n.asked.map((v, i) => `${i ? 'L' : 'M'}${x(i).toFixed(1)},${y(v).toFixed(1)}`).join('');
  return svg('svg', { class: 'spark', viewBox: `0 0 ${w} ${ht}`, width: w, height: ht, 'aria-hidden': 'true' },
    n.stock > 0 ? svg('line', { class: 'spark-stock', x1: 0, x2: w, y1: y(n.stock), y2: y(n.stock) }) : null,
    svg('path', { class: 'spark-line', d: line }));
}

function bucketLabel(data, i) {
  const d = new Date(`${data.buckets[i]}T00:00`);
  return data.bucket === 'month'
    ? d.toLocaleDateString(undefined, { month: 'short', year: '2-digit' })
    : d.toLocaleDateString(undefined, { day: 'numeric', month: 'short' });
}

/** Most asked for and most in use at once, each week or month, against stock. */
function detailCard(n, data, close) {
  const W = 720, H = 240, L = 36, R = 92, T = 12, B = 28;
  const count = data.buckets.length;
  const max = Math.max(1, n.stock, ...n.asked, ...n.used);
  const niceMax = max <= 5 ? max : Math.ceil(max / 5) * 5;
  const x = (i) => L + (count > 1 ? (i / (count - 1)) * (W - L - R) : (W - L - R) / 2);
  const y = (v) => T + (1 - v / niceMax) * (H - T - B);
  const path = (vals) => vals.map((v, i) => `${i ? 'L' : 'M'}${x(i).toFixed(1)},${y(v).toFixed(1)}`).join('');
  const ticks = [...new Set([0, Math.round(niceMax / 2), niceMax])];
  const labelEvery = Math.ceil(count / 8);
  const g = svg('svg', { class: 'linechart', viewBox: `0 0 ${W} ${H}`, role: 'img',
    'aria-label': `${n.name}: most asked for and most in use at once each ${data.bucket}, against ${n.stock} owned` },
  ticks.map((t) => [svg('line', { class: 'grid', x1: L, x2: W - R, y1: y(t), y2: y(t) }),
    svg('text', { class: 'axis', x: L - 6, y: y(t) + 4, 'text-anchor': 'end' }, t)]),
  data.buckets.map((_, i) => (i % labelEvery === 0 ? svg('text', { class: 'axis', x: x(i), y: H - 8, 'text-anchor': 'middle' }, bucketLabel(data, i)) : null)),
  n.stock > 0 ? [svg('line', { class: 'stock-rule', x1: L, x2: W - R, y1: y(n.stock), y2: y(n.stock) }),
    svg('text', { class: 'end-label', x: W - R + 6, y: y(n.stock) + 4 }, `Own ${n.stock}`)] : null,
  svg('path', { class: 'line series-2', d: path(n.asked) }),
  svg('path', { class: 'line series-1', d: path(n.used) }),
  svg('circle', { class: 'end-dot series-2', cx: x(count - 1), cy: y(n.asked[count - 1]), r: 4 }),
  svg('circle', { class: 'end-dot series-1', cx: x(count - 1), cy: y(n.used[count - 1]), r: 4 }));
  // Crosshair: the nearest week or month, with every series.
  const cross = svg('line', { class: 'crosshair', y1: T, y2: H - B, visibility: 'hidden' });
  const hit = svg('rect', { x: L, y: T, width: W - L - R, height: H - T - B, fill: 'transparent', tabindex: '0' });
  g.append(cross, hit);
  const at = (ev) => {
    const r = g.getBoundingClientRect();
    const px = ((ev.clientX - r.left) / r.width) * W;
    return Math.max(0, Math.min(count - 1, Math.round(count > 1 ? ((px - L) / (W - L - R)) * (count - 1) : 0)));
  };
  const show = (ev, i) => {
    cross.setAttribute('x1', x(i)); cross.setAttribute('x2', x(i)); cross.setAttribute('visibility', 'visible');
    tip(ev, `${data.bucket === 'week' ? 'Week of ' : ''}${bucketLabel(data, i)}`,
      [[n.asked[i], 'most asked for at once', 'series-2'], [n.used[i], 'most in use at once', 'series-1'], [n.stock, 'owned']]);
  };
  hit.addEventListener('pointermove', (ev) => show(ev, at(ev)));
  hit.addEventListener('focus', (ev) => show(ev, count - 1));
  hit.addEventListener('pointerleave', () => { cross.setAttribute('visibility', 'hidden'); hideTip(); });
  hit.addEventListener('blur', () => { cross.setAttribute('visibility', 'hidden'); hideTip(); });

  const facts = [
    n.days_over ? `More was asked for at once than we own on ${plural(n.days_over, 'day')}.` : 'What was asked for at once never went over what we own.',
    n.short_units ? `Loans were short of ${plural(n.short_units, 'unit')} when asked for (${plural(n.short_loans, 'request')}); ${n.unresolvable_units ? `${n.unresolvable_units} of them couldn't have been found even if every group gave theirs up` : 'groups could have been asked to manage with less'}.` : null,
    n.less_occurrences ? `Groups managed with less on ${plural(n.less_occurrences, 'date')} (${plural(n.less_units, 'unit')} fewer than usual).` : null,
  ].filter(Boolean);
  return h('div', { class: 'card' },
    h('div', { class: 'row' }, h('h2', { style: 'margin:0' }, n.name), h('span', { class: 'spacer' }), h('button', { class: 'small no-print', onclick: close }, 'Close')),
    h('p', { class: 'muted small' }, `The most wanted at the same time each ${data.bucket}, against the ${n.stock} we own.`),
    legend([['series-2 line-key', 'Most asked for at once'], ['series-1 line-key', 'Most in use at once']]),
    g,
    h('ul', {}, facts.map((f) => h('li', {}, f))),
    tableView([data.bucket === 'week' ? 'Week of' : 'Month', 'Most asked for at once', 'Most in use at once', 'Own'],
      data.buckets.map((_, i) => [bucketLabel(data, i), n.asked[i], n.used[i], n.stock])));
}

function equipmentCsv(data, state) {
  downloadCsv(`equipment-${state.from}-to-${state.to}.csv`,
    ['Item', 'Kind or model', 'Level', 'Own', 'Most in use at once', 'Most asked for at once', 'Days asked beyond what we own',
      'Units short on loans', 'Loans short', 'Dates managed with less', 'Units fewer than usual'],
    data.nodes.map((n) => [n.name, n.kind ? 'kind' : 'model', n.depth, n.stock, n.peak_used, n.peak_asked, n.days_over,
      n.short_units, n.short_loans, n.less_occurrences, n.less_units]));
}
