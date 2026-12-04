'use strict';
/*
 * RoomLog calendar: day, week, room, month and list views of the rooms.
 *
 * Staff (/admin/calendar) see church events, approved bookings, pending
 * requests where they would go (flagged when they clash), cancelled dates and
 * equipment loans. The public (/rooms) see busy times only, as before.
 * Dragging across free time (or tapping it) offers to book it.
 *
 * Loaded before app.js and uses its helpers (h, GET, navigate, ...) at call
 * time. Top-level names start with `cal` or `nv` so they can't collide.
 */

// Times are church-local wall-clock strings ("2026-11-29T10:00:00"). They are
// handled as "naive" milliseconds via Date.UTC, so the browser's own time zone
// and daylight-saving changes never shift anything.
const CAL_MIN = 60000;
const CAL_HOUR = 60 * CAL_MIN;
const CAL_DAY = 24 * CAL_HOUR;
/** Pixels per hour in the time grids: at least this, more if the window has room. */
const CAL_PX = 40;
/** Room colours (.rc0 … in style.css). */
const CAL_COLOURS = 10;

function nv(s) {
  const [d, t = '00:00'] = String(s).split('T');
  const [y, mo, da] = d.split('-').map(Number);
  const [hh, mm] = t.split(':').map(Number);
  return Date.UTC(y, mo - 1, da, hh || 0, mm || 0);
}
const nvNow = () => {
  const d = new Date();
  return Date.UTC(d.getFullYear(), d.getMonth(), d.getDate(), d.getHours(), d.getMinutes());
};
const nvDate = (ms) => new Date(ms).toISOString().slice(0, 10);
const nvLocal = (ms) => new Date(ms).toISOString().slice(0, 16);
const nvTime = (ms) => new Date(ms).toISOString().slice(11, 16);
const nvMidnight = (ms) => ms - (ms % CAL_DAY);
const nvFmt = (ms, opts) => new Date(ms).toLocaleDateString(undefined, { timeZone: 'UTC', ...opts });
const nvShortDay = (ms) => nvFmt(ms, { weekday: 'short', day: 'numeric', month: 'short' });
const nvLongDay = (ms) => nvFmt(ms, { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' });
/** Monday = 0 … Sunday = 6. */
const nvWeekday = (ms) => (new Date(ms).getUTCDay() + 6) % 7;
const nvMonday = (ms) => nvMidnight(ms) - nvWeekday(ms) * CAL_DAY;
const nvAddMonths = (ms, n) => {
  const d = new Date(ms);
  return Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + n, 1);
};

/** "Sun 30 Nov, 09:00–12:00", or across days "Fri 5 Dec 18:00 → Sun 7 Dec 14:00". */
function nvRange(s, e, withDay = true) {
  const day = nvMidnight(s);
  if (e - day <= CAL_DAY) {
    const end = e - day === CAL_DAY ? '24:00' : nvTime(e);
    return `${withDay ? `${nvShortDay(s)}, ` : ''}${nvTime(s)}–${end}`;
  }
  return `${nvShortDay(s)} ${nvTime(s)} → ${nvShortDay(e)} ${nvTime(e)}`;
}

// ------------------------------------------------------------- views & state

// [view, label, keyboard shortcut]
const CAL_VIEWS = [['day', 'Day', 'd'], ['week', 'Week', 'w'], ['room', 'Room', 'r'], ['month', 'Month', 'm'], ['agenda', 'List', 'l']];

/** The days a view shows: { from (ms), days, month? }. */
function calRange(view, date) {
  const d = nv(date);
  if (view === 'day') return { from: d, days: 1 };
  if (view === 'week' || view === 'room') return { from: nvMonday(d), days: 7 };
  if (view === 'month') {
    const first = nvAddMonths(d, 0);
    return { from: nvMonday(first), days: 42, month: new Date(first).getUTCMonth() };
  }
  return { from: d, days: 7 };
}

/** The date one step back (dir = -1) or forward (1) from `date` in this view. */
function calStep(view, date, dir) {
  if (view === 'day') return nvDate(nv(date) + dir * CAL_DAY);
  if (view === 'month') return nvDate(nvAddMonths(nv(date), dir));
  return nvDate(nv(date) + dir * 7 * CAL_DAY);
}

function calTitle(view, date, range) {
  if (view === 'day') return nvFmt(range.from, { weekday: 'short', day: 'numeric', month: 'short', year: 'numeric' });
  if (view === 'month') return nvFmt(nvAddMonths(nv(date), 0), { month: 'long', year: 'numeric' });
  const last = range.from + (range.days - 1) * CAL_DAY;
  const sameMonth = new Date(range.from).getUTCMonth() === new Date(last).getUTCMonth();
  const first = nvFmt(range.from, sameMonth ? { day: 'numeric' } : { day: 'numeric', month: 'short' });
  return `${first} – ${nvFmt(last, { day: 'numeric', month: 'short', year: 'numeric' })}`;
}

const calPrefsKey = (staff) => `roomlog.calendar.${staff ? 'staff' : 'public'}`;

/** Saved per device: last view, hidden rooms and (staff) what to overlay. */
function calPrefs(staff) {
  const defaults = { pending: true, cancelled: true, loans: true };
  try {
    return { ...defaults, ...JSON.parse(localStorage.getItem(calPrefsKey(staff)) || '{}') };
  } catch (_) {
    return defaults;
  }
}

function calSavePrefs(staff, prefs) {
  try { localStorage.setItem(calPrefsKey(staff), JSON.stringify(prefs)); } catch (_) { /* private mode */ }
}

/**
 * Gives each room a colour class (r.rc) and each item its room's. Bookable
 * rooms come first, in id order, so a room has the same colour on the public
 * calendar (bookable rooms only) as on the staff one.
 */
function calColourRooms(rooms, items) {
  const order = [...rooms].sort((a, b) => (b.bookable - a.bookable) || a.id - b.id);
  order.forEach((r, i) => { r.rc = `rc${i % CAL_COLOURS}`; });
  const byId = new Map(rooms.map((r) => [r.id, r.rc]));
  for (const it of items) it.rc = byId.get(it.room_id) || '';
}

/** A coloured dot for a room. */
const calDot = (room) => h('span', { class: `dot ${room ? room.rc : ''}`, 'aria-hidden': 'true' });

// Redraws the calendar when the window changes size enough to matter.
let calRedraw = null;
let calSize = [window.innerWidth, window.innerHeight];
let calResizeTimer = 0;
window.addEventListener('resize', () => {
  clearTimeout(calResizeTimer);
  calResizeTimer = setTimeout(() => {
    if (!calRedraw || !document.querySelector('.cal-page')) return;
    const [w, ht] = calSize;
    // A phone's address bar sliding in and out only needs a refit.
    if (w === window.innerWidth && Math.abs(ht - window.innerHeight) < 120) return calFit();
    calSize = [window.innerWidth, window.innerHeight];
    calRedraw();
  }, 200);
});

/**
 * Height `el` can have without the page scrolling (as if scrolled to the top):
 * the window below its top, less what comes after it (padding, borders).
 */
function calRoomBelow(el) {
  const r = el.getBoundingClientRect();
  const main = document.querySelector('main');
  const after = main ? Math.max(0, main.getBoundingClientRect().bottom - r.bottom) : 14;
  return Math.floor(window.innerHeight - (r.top + window.scrollY) - after) - 1;
}

/**
 * Sizes the shown view to the window once it's on screen: the hours of a time
 * grid stretch to fill the height, and week and month grids fill it too.
 * Sizing can move things above (a scrollbar appearing narrows the page and the
 * toolbar can wrap), so it measures again until the view stays put.
 */
function calFit() {
  const view = document.querySelector('.cal-page .tg, .cal-page .cal-week, .cal-page .cal-month');
  for (let tries = 0; view && tries < 3; tries++) {
    const top = view.getBoundingClientRect().top;
    calFitOnce();
    if (Math.abs(view.getBoundingClientRect().top - top) < 1) break;
  }
}

function calFitOnce() {
  const grid = document.querySelector('.cal-page .tg');
  if (grid) {
    const wrap = grid.parentElement;
    // Everything but the hours: the column headings, and the frame's borders and any scrollbar.
    const fixed = grid.offsetHeight - grid.querySelector('.tg-gutter').offsetHeight + wrap.offsetHeight - wrap.clientHeight;
    const hour = Math.max(CAL_PX, Math.min(96, Math.floor((calRoomBelow(wrap) - fixed) / +grid.dataset.hours)));
    grid.style.setProperty('--hour', `${hour}px`);
  }
  // A table's height works as a minimum (min-height doesn't apply to tables).
  const fill = (el, prop) => { el.style[prop] = window.innerWidth > 640 ? `${Math.max(0, calRoomBelow(el))}px` : ''; };
  for (const el of document.querySelectorAll('.cal-page .cal-week')) fill(el, 'height');
  for (const el of document.querySelectorAll('.cal-page .cal-month')) fill(el, 'minHeight');
}

/** Rough room for entries per cell before calFit has run: the window less the toolbar and filters. */
const calSpare = () => window.innerHeight - 235;

/**
 * Rooms, items and loans for `days` days from `from` (YYYY-MM-DD).
 * Item types: event (church event), booking (approved room booking),
 * pending (request awaiting a decision) and busy (public: taken).
 */
async function calLoad(staff, from, days) {
  if (staff) {
    const d = await GET(`/api/calendar?from=${from}&days=${days}`);
    return {
      now: nv(d.now),
      rooms: d.rooms,
      items: [
        ...d.events.map((x) => ({ ...x, type: x.booking_id ? 'booking' : 'event', s: nv(x.start), e: nv(x.end) })),
        ...d.pending.map((x) => ({ ...x, type: 'pending', s: nv(x.start), e: nv(x.end) })),
      ],
      loans: d.loans.map((l) => ({ ...l, s: nv(l.pickup_at), e: nv(l.return_at) })),
    };
  }
  const [rooms, a] = await Promise.all([GET('/api/public/rooms'), GET(`/api/public/availability?from=${from}&days=${days}`)]);
  return {
    now: a.now ? nv(a.now) : nvNow(),
    rooms: rooms.map((r) => ({ ...r, bookable: true })),
    items: a.busy.map((x) => ({ ...x, type: 'busy', s: nv(x.start), e: nv(x.end) })),
    loans: [],
  };
}

// --------------------------------------------- popover and selection bar

let calPop = null;
let calBar = null;
let calSelEl = null;

/** Close the details popover and clear any time selection. */
function calCleanup() {
  for (const el of [calPop, calBar, calSelEl]) if (el) el.remove();
  calPop = calBar = calSelEl = null;
}

function calOpenPopover(anchor, content) {
  if (calPop) calPop.remove();
  const pop = h('div', { class: 'cal-pop', role: 'dialog' },
    h('button', { class: 'small cal-pop-x', 'aria-label': 'Close', onclick: () => { pop.remove(); calPop = null; } }, '✕'),
    content);
  document.body.append(pop);
  const r = anchor.getBoundingClientRect();
  const left = Math.max(8, Math.min(window.innerWidth - pop.offsetWidth - 8, r.left));
  let top = r.bottom + 6;
  if (top + pop.offsetHeight > window.innerHeight - 8) top = Math.max(8, r.top - pop.offsetHeight - 6);
  pop.style.left = `${left}px`;
  pop.style.top = `${top}px`;
  calPop = pop;
  const first = pop.querySelector('a, button:not(.cal-pop-x)');
  if (first) first.focus({ preventScroll: true });
}

document.addEventListener('pointerdown', (e) => {
  if (calPop && !calPop.contains(e.target) && !e.target.closest('[data-cal-item]')) {
    calPop.remove();
    calPop = null;
  }
});
window.addEventListener('popstate', calCleanup);

document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && (calPop || calBar)) return calCleanup();
  const page = document.querySelector('.cal-page');
  if (!page || e.metaKey || e.ctrlKey || e.altKey || document.querySelector('dialog[open]')) return;
  if (e.target.closest && e.target.closest('input, select, textarea, [contenteditable]')) return;
  const key = { ArrowLeft: 'prev', ArrowRight: 'next', t: 'today' }[e.key]
    || (CAL_VIEWS.find(([, , k]) => k === e.key) || [])[0];
  const btn = key && page.querySelector(`[data-cal-key="${key}"]`);
  if (btn) {
    e.preventDefault();
    btn.click();
  }
});

// ------------------------------------------------------------- subscribe

/** Calendar feed URL (src/ical.rs): every bookable room, or one. */
function calFeedPath(roomId) {
  return roomId ? `/rooms/${roomId}/calendar.ics` : '/calendar.ics';
}

/** "Subscribe": add the room calendar to Google, Apple, Outlook or any app that takes an iCal link. */
function calSubscribe(rooms, current) {
  const pick = h('select', { 'aria-label': 'Which rooms' },
    h('option', { value: '' }, 'All rooms'),
    rooms.map((r) => h('option', { value: r.id }, r.name)));
  pick.value = current ? String(current.id) : '';
  const links = h('div');
  const draw = () => {
    const https = `${location.origin}${calFeedPath(+pick.value)}`;
    const webcal = https.replace(/^https?:/, 'webcal:');
    const name = pick.value ? rooms.find((r) => String(r.id) === pick.value).name : 'Rooms';
    const linkIn = h('input', { value: https, readonly: true, 'aria-label': 'Calendar link', onfocus: (e) => e.target.select() });
    links.replaceChildren(
      h('div', { class: 'row', style: 'margin:1rem 0' },
        h('a', { class: 'btn primary', href: `https://calendar.google.com/calendar/r?cid=${encodeURIComponent(webcal)}`, target: '_blank', rel: 'noopener' }, 'Google Calendar'),
        h('a', { class: 'btn', href: webcal }, 'Apple Calendar or Outlook'),
        h('a', { class: 'btn', href: `https://outlook.live.com/calendar/0/addfromweb?url=${encodeURIComponent(https)}&name=${encodeURIComponent(name)}`, target: '_blank', rel: 'noopener' }, 'Outlook.com')),
      field('Or copy the link into any calendar app (look for "subscribe" or "add from URL")', linkIn),
      h('div', { class: 'row' }, h('button', { class: 'small', onclick: () => copyText(https) }, 'Copy link')));
  };
  pick.addEventListener('change', draw);
  draw();
  const dlg = h('dialog', {},
    h('h2', { style: 'margin-top:0' }, 'Subscribe to this calendar'),
    h('p', {}, 'Add these bookings to your own calendar. It updates itself when bookings change.'),
    field('Rooms', pick),
    links,
    h('p', { class: 'muted small' },
      'Calendar apps check for changes every few hours, and Google Calendar can take up to a day. ',
      'Before booking, check this page: it is always up to date.'),
    h('div', { class: 'row', style: 'margin-top:1rem' }, h('button', { onclick: () => dlg.close() }, 'Close')));
  dlg.addEventListener('close', () => dlg.remove());
  document.body.append(dlg);
  dlg.showModal();
}

// ------------------------------------------------------------------- page

/** The calendar page. staff: the console version, with requests and loans. */
async function pageCalendar(staff) {
  calCleanup();
  const base = staff ? '/admin/calendar' : '/rooms';
  const params = new URLSearchParams(location.search);
  const prefs = calPrefs(staff);
  const isDate = (s) => /^\d{4}-\d{2}-\d{2}$/.test(s || '');
  // Older /rooms links used ?from= and ?room=.
  const date = [params.get('date'), params.get('from')].find(isDate) || nvDate(nvNow());
  let view = params.get('view');
  if (!CAL_VIEWS.some(([v]) => v === view)) {
    view = params.get('room') ? 'room'
      : prefs.view || (window.matchMedia('(max-width: 700px)').matches ? 'agenda' : 'week');
  }
  if (prefs.view !== view) {
    prefs.view = view;
    calSavePrefs(staff, prefs);
  }
  const range = calRange(view, date);
  const data = await calLoad(staff, nvDate(range.from), range.days);
  const rooms = data.rooms;
  calColourRooms(rooms, data.items);
  const roomById = new Map(rooms.map((r) => [r.id, r]));
  // Store rooms and offices start hidden on the staff calendar.
  const hidden = new Set(prefs.hidden || (staff ? rooms.filter((r) => !r.bookable).map((r) => r.id) : []));
  const saveHidden = () => { prefs.hidden = [...hidden]; calSavePrefs(staff, prefs); };
  const roomParam = +params.get('room');
  const room = roomById.get(roomParam) || rooms.find((r) => !hidden.has(r.id)) || rooms[0];

  const go = (changes) => {
    const p = { view, date, room: room && room.id, ...changes };
    navigate(`${base}?view=${p.view}&date=${p.date}${p.view === 'room' && p.room ? `&room=${p.room}` : ''}`);
  };
  const ctx = {
    staff, data, view, date, range, roomById, go,
    canBook: staff ? hasRole('bookings') : true,
    reload: () => route(),
  };

  const dateIn = h('input', { type: 'date', value: date, 'aria-label': 'Go to date', onchange: () => dateIn.value && go({ date: dateIn.value }) });
  const finder = rooms.length ? calFind(ctx) : null;
  const findBtn = finder ? h('button', {
    'aria-expanded': 'false', title: 'Free slots of a given length across rooms',
    onclick: () => {
      finder.hidden = !finder.hidden;
      findBtn.setAttribute('aria-expanded', String(!finder.hidden));
      findBtn.classList.toggle('active', !finder.hidden);
      if (!finder.hidden) finder.querySelector('select').focus();
    },
  }, 'Find a free time') : null;
  const toolbar = h('div', { class: 'cal-toolbar' },
    // Staff already see "Calendar" highlighted in the menu.
    h('h1', { class: staff ? 'sr-only' : '' }, staff ? 'Calendar' : 'Room availability'),
    h('div', { class: 'row no-print' },
      h('button', { 'data-cal-key': 'today', title: 'Today (T)', onclick: () => go({ date: nvDate(data.now) }) }, 'Today'),
      h('button', { class: 'cal-arrow', 'data-cal-key': 'prev', title: 'Previous (←)', 'aria-label': 'Previous', onclick: () => go({ date: calStep(view, date, -1) }) }, '‹'),
      h('button', { class: 'cal-arrow', 'data-cal-key': 'next', title: 'Next (→)', 'aria-label': 'Next', onclick: () => go({ date: calStep(view, date, 1) }) }, '›'),
      dateIn),
    h('h2', { class: 'cal-title' }, view === 'room' && room ? [calDot(room), `${room.name} · `] : '', calTitle(view, date, range)),
    h('span', { class: 'spacer' }),
    h('div', { class: 'seg no-print', role: 'tablist' }, CAL_VIEWS.map(([v, label, key]) =>
      h('button', { class: v === view ? 'active' : '', role: 'tab', 'aria-selected': String(v === view), 'data-cal-key': v, title: `${label} (${key.toUpperCase()})`, onclick: () => go({ view: v }) }, label))),
    h('div', { class: 'row no-print' }, findBtn,
      staff ? h('a', { class: 'btn', href: '/admin/schedule', 'data-link': true }, 'Schedule') : null,
      staff && ctx.canBook ? h('a', { class: 'btn primary', href: '/admin/bookings/new', 'data-link': true }, '+ New booking') : null,
      staff || !rooms.length ? null : h('button', { title: 'Add this calendar to Google, Apple or Outlook', onclick: () => calSubscribe(rooms, view === 'room' ? room : null) }, 'Subscribe'),
      staff ? null : h('a', { class: 'btn primary', href: '/book', 'data-link': true }, 'Book a room')));

  const filters = h('div', { class: 'cal-filters no-print' });
  const body = h('div', { class: 'cal-body' });
  const draw = () => {
    calCleanup();
    const shownRooms = rooms.filter((r) => !hidden.has(r.id));
    const keep = (it) => (it.type !== 'pending' || prefs.pending) && (!it.cancelled || prefs.cancelled);
    ctx.items = data.items.filter(keep);
    ctx.rooms = shownRooms;
    ctx.shownItems = ctx.items.filter((it) => !hidden.has(it.room_id));
    ctx.loans = staff && prefs.loans ? data.loans : [];
    filters.replaceChildren(...calFilters(ctx, { rooms, hidden, prefs, room, draw, saveHidden }));
    let content;
    if (!rooms.length) {
      content = h('p', { class: 'muted' }, staff ? 'Add some rooms first.' : 'No rooms are available to book online.');
    } else if (view === 'room') {
      content = calRoomView(ctx, room);
    } else if (!shownRooms.length) {
      content = h('p', { class: 'muted' }, 'All rooms are hidden. Choose some rooms above.');
    } else {
      content = { day: calDayView, week: calWeekView, month: calMonthView, agenda: calAgendaView }[view](ctx);
    }
    body.replaceChildren(...[content].flat().filter(Boolean));
    requestAnimationFrame(calFit);
  };
  draw();
  calRedraw = draw;

  render(h('div', { class: 'cal-page' }, toolbar, filters, finder, body));
}

// ---------------------------------------------------------------- filters

function calFilters(ctx, { rooms, hidden, prefs, room, draw, saveHidden }) {
  const top = [];
  if (ctx.view === 'room') {
    const sel = h('select', { 'aria-label': 'Room', onchange: () => ctx.go({ room: +sel.value }) },
      rooms.map((r) => h('option', { value: r.id }, r.name + (r.capacity ? ` (up to ${r.capacity})` : ''))));
    if (room) sel.value = room.id;
    top.push(h('strong', { class: 'small' }, 'Room'), sel,
      room && room.public_notes ? h('span', { class: 'muted small' }, room.public_notes) : null);
  } else if (rooms.length > 1) {
    const toggle = (id) => { if (hidden.has(id)) hidden.delete(id); else hidden.add(id); saveHidden(); draw(); };
    const only = (id) => { hidden.clear(); rooms.forEach((r) => r.id !== id && hidden.add(r.id)); saveHidden(); draw(); };
    const hiddenCount = ctx.items.filter((it) => hidden.has(it.room_id)).length;
    top.push(
      rooms.map((r) => h('button', {
        class: `chip ${r.rc}${hidden.has(r.id) ? '' : ' on'}`, 'aria-pressed': String(!hidden.has(r.id)),
        title: 'Click to show or hide. Double-click to show only this room.',
        onclick: () => toggle(r.id), ondblclick: () => only(r.id),
      }, calDot(r), r.name)),
      hidden.size ? h('button', { class: 'small', onclick: () => { hidden.clear(); saveHidden(); draw(); } }, 'Show all') : null,
      hiddenCount ? h('span', { class: 'muted small' }, `${hiddenCount} more in hidden rooms`) : null);
  }

  if (ctx.staff) {
    const box = (key, label) => h('label', { class: 'check small' },
      h('input', { type: 'checkbox', checked: prefs[key], onchange: (e) => { prefs[key] = e.target.checked; calSavePrefs(true, prefs); draw(); } }), label);
    const pend = ctx.data.items.filter((it) => it.type === 'pending' && !hidden.has(it.room_id));
    const ids = new Set(pend.map((p) => p.booking_id));
    const clashing = new Set(pend.filter((p) => p.clash).map((p) => p.booking_id));
    top.push(h('span', { class: 'spacer' }),
      ids.size ? h('a', { class: 'small', href: '/admin/bookings?status=pending', 'data-link': true },
        `${ids.size} pending request${ids.size > 1 ? 's' : ''} in view`,
        clashing.size ? h('span', { class: 'cal-warn' }, ` · ${clashing.size} clash${clashing.size > 1 ? 'es' : ''}`) : null) : null,
      h('span', { class: 'cal-shows' }, box('pending', 'Requests'), box('cancelled', 'Cancelled'), box('loans', 'Loans')));
  }

  const swatch = (cls, label) => h('span', { class: 'legend' }, h('span', { class: `sw ${cls}` }), label);
  const hint = ctx.canBook ? 'Drag across free time (or tap it) to book it.' : '';
  const legend = ctx.staff
    ? [h('span', {}, 'Colours show the room.'), swatch('t-event', 'Church event'), swatch('t-booking', 'Room booking'),
      swatch('t-pending', 'Request'), swatch('t-pending clash', 'Clashes'), swatch('t-event cancelled', 'Cancelled'),
      h('span', { class: 'spacer' }), h('span', {}, 'Click an entry for details. ', hint)]
    : [h('span', {}, 'Coloured times are taken; colours show the room.'), h('span', {}, hint),
      h('span', {}, 'Requests waiting for a decision are not shown, so a free time could still be requested by someone else.')];
  return [top.length ? h('div', { class: 'row cal-rooms' }, top) : null, h('div', { class: 'row cal-legend small muted' }, legend)];
}

// ----------------------------------------------------------- shared bits

/** Items overlapping `day`, cut to that day. */
function calClip(items, day) {
  const end = day + CAL_DAY;
  return items
    .filter((it) => it.s < end && it.e > day)
    .map((it) => ({ it, day, s: Math.max(it.s, day), e: Math.min(it.e, end), before: it.s < day, after: it.e > end }))
    .sort((a, b) => a.s - b.s || b.e - a.e);
}

/** The hours to draw: 08:00–22:00, widened to fit everything shown. */
function calHours(pieces) {
  let h0 = 8;
  let h1 = 22;
  for (const p of pieces) {
    h0 = Math.min(h0, Math.floor((p.s - p.day) / CAL_HOUR));
    h1 = Math.max(h1, Math.ceil((p.e - p.day) / CAL_HOUR));
  }
  return [Math.max(0, h0), Math.min(24, h1)];
}

/** Side-by-side lanes for overlapping pieces: sets p.lane and p.lanes. */
function calLanes(pieces) {
  let cluster = [];
  let clusterEnd = -Infinity;
  const flush = () => {
    const ends = [];
    for (const p of cluster) {
      let i = ends.findIndex((end) => end <= p.s);
      if (i < 0) i = ends.push(0) - 1;
      ends[i] = p.e;
      p.lane = i;
    }
    for (const p of cluster) p.lanes = ends.length;
  };
  for (const p of pieces) {
    if (p.s >= clusterEnd) {
      flush();
      cluster = [];
    }
    cluster.push(p);
    clusterEnd = Math.max(clusterEnd === -Infinity ? p.e : clusterEnd, p.e);
  }
  flush();
}

const calItemClass = (it) => `${it.rc || ''} t-${it.type}${it.cancelled ? ' cancelled' : ''}${it.clash ? ' clash' : ''}`;

/** A short second line for an entry. */
function calSub(it) {
  if (it.type === 'pending') return `Request · ${it.organiser}${it.competing ? ' · competing' : ''}`;
  if (it.cancelled) return `Cancelled${it.cancel_note ? `: ${it.cancel_note}` : ''}`;
  if (it.type === 'booking') return 'Room booking';
  return it.group || '';
}

/** Details of an entry, with what staff can do about it. */
function calDetails(ctx, it, anchor) {
  const room = ctx.roomById.get(it.room_id);
  const label = { event: 'Church event', booking: 'Room booking', pending: 'Booking request · waiting for a decision', busy: 'Taken' }[it.type];
  const actions = [];
  const link = (text, href, primary) => h('a', { class: `btn small${primary ? ' primary' : ''}`, href, 'data-link': true, onclick: calCleanup }, text);
  if (ctx.staff) {
    if (it.type === 'pending') actions.push(link('Review request', `/admin/bookings/${it.booking_id}`, true));
    if (it.type === 'booking') actions.push(link('Open booking', `/admin/bookings/${it.booking_id}`, true));
    if (it.type === 'event') actions.push(link('Church events', '/admin/events'));
    if (it.type === 'event' || it.type === 'booking') {
      const btn = h('button', { class: 'small' }, it.cancelled ? 'Restore this date' : 'Cancel this date');
      btn.addEventListener('click', busy(btn, async () => {
        if (it.cancelled) {
          await DEL(`/api/overrides/${it.cancel_override_id}`);
          toast('Date restored');
        } else {
          const note = prompt(`Cancel "${it.title}" on ${nvShortDay(it.s)}? Reason (optional), e.g. "School holidays"`);
          if (note === null) return;
          await POST('/api/overrides', { event_id: it.event_id, occurrence_start: it.start, type_id: null, note });
          toast('Date cancelled');
        }
        calCleanup();
        ctx.reload();
      }));
      actions.push(btn);
    }
  }
  if (ctx.view !== 'day') {
    actions.push(h('button', { class: 'small', onclick: () => { calCleanup(); ctx.go({ view: 'day', date: nvDate(it.s) }); } }, 'Day view'));
  }
  calOpenPopover(anchor, [
    h('div', { class: `cal-pop-type ${calItemClass(it)}` }, label),
    h('h3', {}, it.title),
    h('div', {}, nvRange(it.s, it.e)),
    h('div', { class: 'muted' }, calDot(room), room ? room.name : `Room #${it.room_id}`),
    it.group ? h('div', { class: 'small' }, `Group: ${it.group}`) : null,
    it.type === 'pending' ? h('div', { class: 'small' }, `From ${it.organiser}${it.repeats ? ' · one date of a repeating request' : ''}`) : null,
    it.cancelled ? h('div', { class: 'banner warn' }, 'Cancelled for this date', it.cancel_note ? h('p', {}, it.cancel_note) : null) : null,
    it.clash ? h('div', { class: 'banner bad' }, 'Clashes with something already booked in this room.') : null,
    it.competing ? h('div', { class: 'banner info' }, 'Another pending request wants this room at this time. Whichever is approved first gets it.') : null,
    actions.length ? h('div', { class: 'row', style: 'margin-top:0.6rem' }, actions) : null,
  ]);
}

/** An entry as a clickable chip (week, month and list views). */
function calChip(ctx, p, cls, text) {
  const el = h('button', {
    type: 'button', class: `${cls} ${calItemClass(p.it)}`, 'data-cal-item': true,
    title: `${p.it.title} · ${nvRange(p.it.s, p.it.e)} · ${(ctx.roomById.get(p.it.room_id) || {}).name || ''}`,
    onclick: (e) => { e.stopPropagation(); calDetails(ctx, p.it, el); },
  }, text);
  return el;
}

/** Loans out on `day`, described from that day's point of view. */
function calLoansOn(ctx, day) {
  const end = day + CAL_DAY;
  return ctx.loans.filter((l) => l.s < end && l.e > day).map((l) => {
    const starts = l.s >= day;
    const ends = l.e <= end;
    const what = starts && ends ? `Out ${nvTime(l.s)}–${nvTime(l.e)}` : starts ? `Pick-up ${nvTime(l.s)}` : ends ? `Due back ${nvTime(l.e)}` : 'Out all day';
    const overdue = l.status === 'collected' && l.e < ctx.data.now;
    return { l, what, overdue };
  });
}

function calLoanChip(x) {
  const name = x.l.event_name || x.l.organiser_name;
  return h('a', {
    class: `cal-loan${x.overdue ? ' overdue' : ''}${x.l.status === 'pending' ? ' pending' : ''}`,
    href: `/admin/loans/${x.l.id}`, 'data-link': true,
    title: `Equipment loan (${x.l.status}): ${name}, ${nvRange(x.l.s, x.l.e)}`,
  }, `${x.what} · ${name}${x.l.status === 'pending' ? ' (request)' : ''}${x.overdue ? ' · overdue' : ''}`);
}

// ------------------------------------------------------------- time grids

/**
 * Columns of time, top to bottom: rooms side by side (day view) or the days
 * of one room's week. columns: [{ key, label, sub, day, room, items, onHead }].
 */
function calTimeGrid(ctx, columns) {
  for (const c of columns) {
    c.pieces = calClip(c.items, c.day);
    calLanes(c.pieces);
  }
  const [h0, h1] = calHours(columns.flatMap((c) => c.pieces));
  // Everything is placed in hours (--hour pixels each), so calFit can stretch
  // the grid to the window after it's drawn.
  const px = Math.max(CAL_PX, Math.min(96, Math.floor((calSpare() - 50) / (h1 - h0))));
  const at = (hours) => `calc(var(--hour) * ${+hours.toFixed(4)})`;
  const y = (ms, day) => (ms - day) / CAL_HOUR - h0;
  const now = ctx.data.now;

  const grid = h('div', { class: 'tg', 'data-hours': h1 - h0, style: `grid-template-columns:3.2rem repeat(${columns.length}, minmax(8.5rem, 1fr));--hour:${px}px` });
  grid.append(h('div', { class: 'tg-corner' }));
  for (const c of columns) {
    const today = c.day === nvMidnight(now);
    grid.append(h('div', { class: 'tg-head' + (today ? ' today' : '') + (c.headClass ? ` ${c.headClass}` : '') },
      c.onHead ? h('button', { class: 'linkish', onclick: c.onHead, title: c.headTitle }, c.label) : h('strong', {}, c.label),
      c.sub ? h('div', { class: 'muted small' }, c.sub) : null));
  }
  grid.append(h('div', { class: 'tg-gutter', style: `height:${at(h1 - h0)}` },
    [...Array(h1 - h0)].map((_, i) => h('span', { class: i ? '' : 'first', style: `top:${at(i)}` }, `${pad(h0 + i)}:00`))));
  for (const c of columns) {
    const col = h('div', { class: 'tg-col' + (c.day + CAL_DAY <= nvMidnight(now) ? ' past' : ''), style: `height:${at(h1 - h0)}` });
    for (const p of c.pieces) {
      const top = y(p.s, c.day);
      const tall = (y(p.e, c.day) - top) * px;
      const it = p.it;
      const start = p.before ? `${nvFmt(it.s, { weekday: 'short' })} ${nvTime(it.s)}` : nvTime(it.s);
      const end = p.after ? `${nvFmt(it.e, { weekday: 'short' })} ${nvTime(it.e)}` : (p.e - c.day === CAL_DAY ? '24:00' : nvTime(it.e));
      // A group often has the event's name; don't say it twice.
      const sub = ctx.staff && calSub(it) !== it.title ? calSub(it) : '';
      const el = h('button', {
        type: 'button', 'data-cal-item': true,
        class: `cal-item ${calItemClass(it)}${tall < 34 ? ' short' : ''}`,
        style: `top:${at(top)};height:max(16px, ${at(y(p.e, c.day) - top)});left:calc(${(p.lane / p.lanes) * 100}% + 2px);width:calc(${100 / p.lanes}% - 4px)`,
        title: `${it.title} · ${nvRange(it.s, it.e)}${sub ? ` · ${sub}` : ''}`,
        onclick: (e) => { e.stopPropagation(); calDetails(ctx, it, el); },
      },
      h('span', { class: 'ci-title' }, it.clash ? '⚠ ' : '', it.title),
      h('span', { class: 'ci-time' }, `${start}–${end}`),
      sub && tall >= 50 ? h('span', { class: 'ci-sub' }, sub) : null);
      col.append(el);
    }
    if (now >= c.day && now < c.day + CAL_DAY && now >= c.day + h0 * CAL_HOUR && now <= c.day + h1 * CAL_HOUR) {
      col.append(h('div', { class: 'tg-now', style: `top:${at(y(now, c.day))}`, title: `Now ${nvTime(now)}` }));
    }
    calEnableSelect(ctx, col, c, h0, h1);
    grid.append(col);
  }
  return h('div', { class: 'tg-wrap' }, grid);
}

/** Drag (or click) on free time in a column to choose a time to book. */
function calEnableSelect(ctx, col, c, h0, h1) {
  if (!ctx.canBook || !c.room || !c.room.bookable) return;
  col.classList.add('selectable');
  const step = 15 * CAL_MIN;
  const lo = c.day + h0 * CAL_HOUR;
  const hi = c.day + h1 * CAL_HOUR;
  col.addEventListener('pointerdown', (ev) => {
    if (ev.button !== 0 || ev.target.closest('[data-cal-item]')) return;
    if (ev.pointerType === 'mouse') ev.preventDefault();
    const rect = col.getBoundingClientRect();
    // Measured: the hour height is fitted to the window, and page zoom scales it.
    const perHour = rect.height / (h1 - h0);
    const at = (clientY) => lo + (Math.max(0, Math.min(rect.height, clientY - rect.top)) / perHour) * CAL_HOUR;
    const snap = (ms, up) => (up ? Math.ceil : Math.floor)(ms / step) * step;
    const a = at(ev.clientY);
    let b = a;
    let moved = false;
    const span = () => {
      if (!moved) {
        const s = Math.min(snap(a), hi - step);
        return [s, Math.min(s + CAL_HOUR, hi)];
      }
      return [snap(Math.min(a, b)), Math.max(snap(Math.max(a, b), true), snap(Math.min(a, b)) + step)];
    };
    const sel = h('div', { class: 'tg-sel' });
    const paint = () => {
      const [s, e] = span();
      sel.style.top = `calc(var(--hour) * ${(s - lo) / CAL_HOUR})`;
      sel.style.height = `calc(var(--hour) * ${(e - s) / CAL_HOUR})`;
      sel.textContent = `${nvTime(s)}–${e - c.day === CAL_DAY ? '24:00' : nvTime(e)}`;
    };
    if (calSelEl) calSelEl.remove();
    calSelEl = sel;
    col.append(sel);
    paint();
    try { col.setPointerCapture(ev.pointerId); } catch (_) { /* already released */ }
    const move = (e) => {
      b = at(e.clientY);
      if (Math.abs(b - a) >= 10 * CAL_MIN) moved = true;
      paint();
    };
    const done = () => {
      col.removeEventListener('pointermove', move);
      col.removeEventListener('pointerup', up);
      col.removeEventListener('pointercancel', cancel);
    };
    const up = () => { done(); calSelected(ctx, c, ...span()); };
    const cancel = () => { done(); sel.remove(); };
    col.addEventListener('pointermove', move);
    col.addEventListener('pointerup', up);
    col.addEventListener('pointercancel', cancel);
  });
}

/** Offer to book the chosen time, warning about what it overlaps. */
function calSelected(ctx, c, s, e) {
  if (calBar) calBar.remove();
  if (!ctx.staff && s < ctx.data.now) {
    if (calSelEl) calSelEl.remove();
    calSelEl = null;
    return toast('Please choose a time in the future', true);
  }
  const overlaps = c.items.filter((it) => !it.cancelled && it.s < e && it.e > s);
  const taken = overlaps.filter((it) => it.type !== 'pending');
  const asked = overlaps.filter((it) => it.type === 'pending');
  const href = `${ctx.staff ? '/admin/bookings/new' : '/book'}?room=${c.room.id}&start=${nvLocal(s)}&end=${nvLocal(e)}`;
  calBar = h('div', { class: 'cal-selbar no-print', role: 'status' },
    h('div', { class: 'cal-selbar-text' },
      h('strong', {}, c.room.name), ` · ${nvRange(s, e)}`,
      taken.length ? h('div', { class: 'small cal-warn' }, `⚠ Overlaps ${taken.map((t) => t.title).join(', ')}`) : null,
      asked.length ? h('div', { class: 'small muted' }, `Also requested: ${asked.map((t) => t.title).join(', ')}`) : null),
    h('a', { class: 'btn primary', href, 'data-link': true, onclick: calCleanup }, 'Book this time'),
    h('button', { 'aria-label': 'Clear selection', onclick: calCleanup }, '✕'));
  document.body.append(calBar);
}

// ------------------------------------------------------------------ views

/** Day: rooms side by side, so staff see what's on where at a glance. */
function calDayView(ctx) {
  const day = ctx.range.from;
  const loans = calLoansOn(ctx, day);
  const columns = ctx.rooms.map((r) => ({
    label: r.name, sub: r.capacity ? `up to ${r.capacity}` : '', day, room: r, headClass: `room-head ${r.rc}`,
    items: ctx.items.filter((it) => it.room_id === r.id),
    onHead: () => ctx.go({ view: 'room', room: r.id }), headTitle: `${r.name}: the whole week`,
  }));
  return [
    loans.length ? h('div', { class: 'cal-loans row' }, h('strong', { class: 'small' }, 'Equipment loans'), loans.map(calLoanChip)) : null,
    calTimeGrid(ctx, columns),
  ];
}

/** Room: one room's week, a day per column (the classic calendar week). */
function calRoomView(ctx, room) {
  if (!room) return h('p', { class: 'muted' }, 'Choose a room.');
  const items = ctx.items.filter((it) => it.room_id === room.id);
  const columns = [...Array(7)].map((_, i) => {
    const day = ctx.range.from + i * CAL_DAY;
    return {
      label: nvFmt(day, { weekday: 'short' }), sub: nvFmt(day, { day: 'numeric', month: 'short' }), day, room, items,
      onHead: () => ctx.go({ view: 'day', date: nvDate(day) }), headTitle: 'All rooms on this day',
    };
  });
  return calTimeGrid(ctx, columns);
}

/** A thin bar of the day's busy times, for the week view. */
function calMiniBar(pieces, day, h0, h1) {
  const pct = (ms) => ((((ms - day) / CAL_HOUR) - h0) / (h1 - h0)) * 100;
  return h('div', { class: 'mini', 'aria-hidden': 'true' },
    [12, 18].filter((t) => t > h0 && t < h1).map((t) => h('i', { style: `left:${((t - h0) / (h1 - h0)) * 100}%` })),
    pieces.map((p) => {
      const l = Math.max(0, pct(p.s));
      const r = Math.min(100, pct(p.e));
      return h('span', { class: calItemClass(p.it), style: `left:${l}%;width:${Math.max(1.2, r - l)}%` });
    }));
}

/** Week: rooms down the side, days across, to compare rooms and spot gaps. */
function calWeekView(ctx) {
  const days = [...Array(7)].map((_, i) => ctx.range.from + i * CAL_DAY);
  const today = nvMidnight(ctx.data.now);
  const cells = new Map();
  for (const r of ctx.rooms) {
    const mine = ctx.items.filter((it) => it.room_id === r.id);
    for (const d of days) cells.set(`${r.id}:${d}`, calClip(mine, d));
  }
  const [h0, h1] = calHours([...cells.values()].flat());
  const MAX = Math.max(3, Math.min(12, Math.floor(((calSpare() - 55) / Math.max(1, ctx.rooms.length) - 26) / 22)));
  const dayHead = (d) => h('th', { class: d === today ? 'today' : '' },
    h('button', { class: 'linkish', title: 'All rooms on this day', onclick: () => ctx.go({ view: 'day', date: nvDate(d) }) },
      nvFmt(d, { weekday: 'short' }), h('div', { class: 'small muted' }, nvFmt(d, { day: 'numeric', month: 'short' }))));
  return h('div', { class: 'card table-wrap cal-week-wrap' }, h('table', { class: 'cal-week' },
    h('thead', {}, h('tr', {}, h('th', {}, ''), days.map(dayHead))),
    h('tbody', {},
      ctx.rooms.map((r) => h('tr', {},
        h('th', { scope: 'row', class: `room-th ${r.rc}` },
          h('button', { class: 'linkish', title: `${r.name}: the week hour by hour`, onclick: () => ctx.go({ view: 'room', room: r.id }) }, r.name),
          r.capacity ? h('div', { class: 'small muted' }, `up to ${r.capacity}`) : null),
        days.map((d) => {
          const pieces = cells.get(`${r.id}:${d}`);
          const live = pieces.filter((p) => !p.it.cancelled);
          return h('td', {
            class: 'wk-cell' + (d === today ? ' today' : '') + (d < today ? ' past' : ''),
            title: 'Open this day', onclick: () => ctx.go({ view: 'day', date: nvDate(d) }),
          },
          calMiniBar(pieces, d, h0, h1),
          // "+1 more" would take the same space as the entry itself.
          pieces.slice(0, pieces.length === MAX + 1 ? MAX + 1 : MAX).map((p) => calChip(ctx, p, 'wk-chip', [h('span', { class: 'wk-time' }, p.before ? '…' : nvTime(p.s)), ' ', p.it.title])),
          pieces.length > MAX + 1 ? h('div', { class: 'small muted' }, `+${pieces.length - MAX} more`) : null,
          live.length ? null : h('div', { class: 'small muted' }, 'Free'));
        }))),
      ctx.loans.length ? h('tr', { class: 'loan-row' }, h('th', { scope: 'row' }, 'Equipment loans'),
        days.map((d) => h('td', {}, calLoansOn(ctx, d).map(calLoanChip)))) : null)));
}

/** Month: the shape of the month; each day lists what's on. */
function calMonthView(ctx) {
  const today = nvMidnight(ctx.data.now);
  // The grid fills the window; fit as many entries per day as there's room for.
  const MAX = Math.max(2, Math.min(10, Math.floor(((calSpare() - 30) / 6 - 32) / 21.5)));
  const cells = [...Array(ctx.range.days)].map((_, i) => {
    const d = ctx.range.from + i * CAL_DAY;
    const pieces = calClip(ctx.shownItems, d);
    const loans = calLoansOn(ctx, d);
    const pend = pieces.filter((p) => p.it.type === 'pending').length;
    const other = new Date(d).getUTCMonth() !== ctx.range.month;
    return h('div', {
      class: 'mo-cell' + (other ? ' other' : '') + (d === today ? ' today' : '') + (d < today ? ' past' : ''),
      role: 'button', tabindex: 0, title: 'Open this day',
      onclick: () => ctx.go({ view: 'day', date: nvDate(d) }),
      onkeydown: (e) => { if (e.key === 'Enter') ctx.go({ view: 'day', date: nvDate(d) }); },
    },
    h('div', { class: 'mo-date' }, h('span', {}, new Date(d).getUTCDate()),
      pend ? h('span', { class: 'mo-badge', title: `${pend} pending request date${pend > 1 ? 's' : ''}` }, pend) : null),
    h('div', { class: 'mo-chips' }, pieces.slice(0, pieces.length === MAX + 1 ? MAX + 1 : MAX).map((p) => calChip(ctx, p, 'mo-chip',
      h('span', { class: 'mo-text' }, p.before ? '… ' : `${nvTime(p.s)} `, p.it.title)))),
    pieces.length > MAX + 1 ? h('div', { class: 'small muted mo-more' }, `+${pieces.length - MAX} more`) : null,
    loans.length ? h('div', { class: 'small mo-loans', title: loans.map((x) => `${x.what} · ${x.l.event_name || x.l.organiser_name}`).join('\n') },
      `${loans.length} loan${loans.length > 1 ? 's' : ''}`, loans.some((x) => x.overdue) ? h('span', { class: 'cal-warn' }, ' · overdue') : null) : null);
  });
  const heads = [...Array(7)].map((_, i) => h('div', { class: 'mo-head' }, nvFmt(ctx.range.from + i * CAL_DAY, { weekday: 'short' })));
  return h('div', { class: 'cal-month' }, heads, cells);
}

/** List: day by day, the easiest to read on a phone or print. */
function calAgendaView(ctx) {
  const days = [...Array(ctx.range.days)].map((_, i) => ctx.range.from + i * CAL_DAY);
  return h('div', { class: 'card cal-agenda' }, days.map((d) => {
    const pieces = calClip(ctx.shownItems, d);
    const loans = calLoansOn(ctx, d);
    return [
      h('div', { class: 'day' + (d === nvMidnight(ctx.data.now) ? ' today' : '') }, nvLongDay(d)),
      pieces.length || loans.length ? null : h('div', { class: 'muted small ag-empty' }, ctx.staff ? 'Nothing on' : 'All rooms free'),
      pieces.map((p) => {
        const it = p.it;
        const room = ctx.roomById.get(it.room_id);
        return calChip(ctx, p, 'ag-row', [
          h('span', { class: 'ag-time' }, p.before ? '…' : nvTime(p.s), '–', p.after ? '…' : (p.e - d === CAL_DAY ? '24:00' : nvTime(p.e))),
          h('span', { class: 'ag-main' }, h('strong', {}, it.clash ? '⚠ ' : '', it.title),
            ctx.staff && calSub(it) && calSub(it) !== it.title ? h('span', { class: 'muted small' }, ` · ${calSub(it)}`) : null),
          h('span', { class: 'ag-room muted' }, calDot(room), room ? room.name : ''),
        ]);
      }),
      loans.length ? h('div', { class: 'row', style: 'padding:0.3rem 0' }, loans.map(calLoanChip)) : null,
    ];
  }));
}

// ------------------------------------------------------------ find a time

const CAL_WHEN = [['any', 'Any time (08–22)', 8, 22], ['morning', 'Morning (08–12)', 8, 12], ['afternoon', 'Afternoon (12–17)', 12, 17],
  ['evening', 'Evening (17–22)', 17, 22], ['allday', 'Any hour (00–24)', 0, 24]];

/** "Find a free time": free slots of a given length across rooms. */
function calFind(ctx) {
  const opt = (v, l) => h('option', { value: v }, l);
  const dur = h('select', {}, [[30, '30 min'], [60, '1 hour'], [90, '1½ hours'], [120, '2 hours'], [180, '3 hours'], [240, '4 hours'], [360, '6 hours'], [480, '8 hours']].map(([v, l]) => opt(v, l)));
  dur.value = 120;
  const people = h('input', { type: 'number', min: 1, placeholder: 'Any', style: 'max-width:6rem' });
  const when = h('select', {}, CAL_WHEN.map(([v, l]) => opt(v, l)));
  const which = h('select', {}, opt('all', 'Any day'), opt('weekdays', 'Weekdays'), opt('weekend', 'Weekends'),
    [...Array(7)].map((_, i) => opt(`d${i}`, `${nvFmt(nvMonday(nvNow()) + i * CAL_DAY, { weekday: 'long' })}s`)));
  const span = h('select', {}, [[7, 'Next 7 days'], [14, 'Next 2 weeks'], [28, 'Next 4 weeks']].map(([v, l]) => opt(v, l)));
  span.value = 14;
  const countPending = ctx.staff ? h('input', { type: 'checkbox', checked: true }) : null;
  const out = h('div');
  const btn = h('button', { class: 'primary', type: 'submit' }, 'Find');
  const form = h('form', { class: 'row cal-find-form' },
    field('How long', dur), field('People', people), field('When', when), field('Days', which), field('Look in', span),
    countPending ? h('label', { class: 'check small' }, countPending, 'Avoid pending requests') : null,
    btn);
  form.addEventListener('submit', busy(btn, async () => {
    const minutes = +dur.value;
    const need = people.value ? +people.value : 0;
    const [, , w0, w1] = CAL_WHEN.find(([v]) => v === when.value);
    const start = Math.max(nv(ctx.date), nvMidnight(ctx.data.now));
    const days = +span.value;
    const d = await calLoad(ctx.staff, nvDate(start), days);
    const rooms = d.rooms.filter((r) => r.bookable && (!need || !r.capacity || r.capacity >= need)
      && (ctx.rooms.some((x) => x.id === r.id) || ctx.view === 'room'));
    const dayOk = (day) => {
      const wd = nvWeekday(day);
      return which.value === 'all' || (which.value === 'weekdays' ? wd < 5 : which.value === 'weekend' ? wd >= 5 : which.value === `d${wd}`);
    };
    const step = 15 * CAL_MIN;
    const found = [];
    for (let i = 0; i < days && found.length < 60; i++) {
      const day = start + i * CAL_DAY;
      if (!dayOk(day)) continue;
      for (const r of rooms) {
        const ws = Math.max(day + w0 * CAL_HOUR, Math.ceil(d.now / step) * step);
        const we = day + w1 * CAL_HOUR;
        if (we - ws < minutes * CAL_MIN) continue;
        const taken = d.items
          .filter((it) => it.room_id === r.id && !it.cancelled && (it.type !== 'pending' || (countPending && countPending.checked)) && it.s < we && it.e > ws)
          .sort((a, b) => a.s - b.s);
        let cur = ws;
        for (const t of [...taken, { s: we, e: we }]) {
          if (t.s - cur >= minutes * CAL_MIN) found.push({ room: r, s: cur, e: Math.min(t.s, we) });
          cur = Math.max(cur, t.e);
        }
      }
    }
    if (!found.length) {
      return out.replaceChildren(h('p', { class: 'muted' }, 'Nothing free that matches. Try a shorter time, other days or more rooms.'));
    }
    const base = ctx.staff ? '/admin/bookings/new' : '/book';
    out.replaceChildren(
      h('p', { class: 'muted small' }, `${found.length >= 60 ? 'The first 60' : found.length} free time${found.length > 1 ? 's' : ''}${need ? ` for ${need} people` : ''}:`),
      ...[...groupBy(found, (f) => nvMidnight(f.s))].map(([day, list]) => [
        h('div', { class: 'day' }, nvLongDay(day)),
        list.map((f) => {
          const end = f.s + minutes * CAL_MIN;
          return h('div', { class: 'find-row' },
            calDot(f.room), h('strong', {}, f.room.name), f.room.capacity ? h('span', { class: 'muted small' }, ` up to ${f.room.capacity}`) : null,
            h('span', { class: 'muted' }, ` · free ${nvTime(f.s)}–${f.e - day === CAL_DAY ? '24:00' : nvTime(f.e)}`),
            h('span', { class: 'spacer' }),
            ctx.canBook ? h('a', { class: 'btn small', href: `${base}?room=${f.room.id}&start=${nvLocal(f.s)}&end=${nvLocal(end)}`, 'data-link': true },
              `Book ${nvTime(f.s)}–${nvTime(end)}`) : null);
        })]).flat(2));
  }));
  return h('div', { class: 'card cal-find no-print', hidden: true },
    h('div', { class: 'row' }, h('strong', {}, 'Find a free time'), h('span', { class: 'muted small' }, 'e.g. 2 hours for 30 people on a weekday evening')),
    form, out);
}
