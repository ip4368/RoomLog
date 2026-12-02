'use strict';
/* RoomLog — church rooms, AV equipment inventory & loans. Vanilla JS, no build step. */

// ------------------------------------------------------------------ helpers

function h(tag, attrs, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'class') el.className = v;
    else if (k === 'value') el.value = v;
    else if (k === 'checked') el.checked = !!v;
    else if (k === 'html') throw new Error('no innerHTML');
    else el.setAttribute(k, v === true ? '' : v);
  }
  const add = (c) => {
    if (c === null || c === undefined || c === false) return;
    if (Array.isArray(c)) c.forEach(add);
    else el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  };
  children.forEach(add);
  return el;
}

const $app = () => document.getElementById('app');

function render(...nodes) {
  const app = $app();
  app.replaceChildren(...nodes.flat().filter(Boolean));
  window.scrollTo(0, 0);
}

let toastTimer;
function toast(msg, isError = false) {
  const t = document.getElementById('toast');
  t.textContent = msg;
  t.className = 'toast show' + (isError ? ' error' : '');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.className = 'toast'), isError ? 5000 : 2500);
}

class ApiError extends Error {
  constructor(status, body) {
    super((body && body.error) || `Request failed (${status})`);
    this.status = status;
    this.body = body;
  }
}

async function api(method, path, body) {
  let res;
  try {
    res = await fetch(path, {
      method,
      headers: body !== undefined ? { 'Content-Type': 'application/json' } : {},
      body: body !== undefined ? JSON.stringify(body) : undefined,
      credentials: 'same-origin',
    });
  } catch (e) {
    throw new ApiError(0, { error: navigator.onLine ? 'Could not reach the server' : 'You are offline' });
  }
  let data = null;
  try { data = await res.json(); } catch (_) { /* empty body */ }
  if (res.status === 401 && path.startsWith('/api/') && !path.startsWith('/api/public') && path !== '/api/login') {
    me = null;
    navigate('/admin/login');
    throw new ApiError(401, data);
  }
  if (!res.ok) throw new ApiError(res.status, data);
  return data;
}

const GET = (p) => api('GET', p);
const POST = (p, b = {}) => api('POST', p, b);
const PUT = (p, b) => api('PUT', p, b);
const PATCH = (p, b) => api('PATCH', p, b);
const DEL = (p) => api('DELETE', p);

function busy(btn, fn) {
  return async (ev) => {
    if (ev) ev.preventDefault();
    const b = btn || (ev && ev.currentTarget);
    if (b) b.disabled = true;
    try { await fn(ev); } catch (e) { toast(e.message, true); } finally { if (b) b.disabled = false; }
  };
}

const pad = (n) => String(n).padStart(2, '0');
const toDate = (s) => (s instanceof Date ? s : new Date(s));
function fmtDT(s) {
  const d = toDate(s);
  return d.toLocaleString(undefined, { weekday: 'short', day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });
}
function fmtDate(s) {
  return toDate(s).toLocaleDateString(undefined, { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' });
}
function fmtTime(s) {
  const d = toDate(s);
  return `${pad(d.getHours())}:${pad(d.getMinutes())}`;
}
function localInput(d) {
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}
function isoDate(d) {
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}
const statusBadge = (s) => h('span', { class: `badge ${s}` }, s);
const sameDay = (a, b) => isoDate(toDate(a)) === isoDate(toDate(b));
function fmtRange(start, end) {
  const day = (d) => toDate(d).toLocaleDateString(undefined, { weekday: 'short', day: 'numeric', month: 'short' });
  return sameDay(start, end)
    ? `${day(start)}, ${fmtTime(start)}–${fmtTime(end)}`
    : `${day(start)} ${fmtTime(start)} → ${day(end)} ${fmtTime(end)}`;
}
const ORDINAL = { 1: '1st', 2: '2nd', 3: '3rd', 4: '4th', 5: '5th', '-1': 'last' };

function field(labelText, input, { required = false, hint } = {}) {
  const id = input.id || 'f' + Math.random().toString(36).slice(2);
  input.id = id;
  return h('div', { class: 'field' },
    h('label', { for: id }, labelText, required ? h('span', { class: 'req' }, ' *') : null),
    input,
    hint ? h('div', { class: 'muted small' }, hint) : null);
}

async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
  } catch (_) {
    const ta = h('textarea', { style: 'position:fixed;opacity:0' });
    ta.value = text;
    document.body.append(ta);
    ta.select();
    document.execCommand('copy');
    ta.remove();
  }
  toast('Copied');
}

function groupBy(arr, keyFn) {
  const m = new Map();
  for (const x of arr) {
    const k = keyFn(x);
    if (!m.has(k)) m.set(k, []);
    m.get(k).push(x);
  }
  return m;
}

// ------------------------------------------------------------------ router

function navigate(path, replace = false) {
  if (replace) history.replaceState(null, '', path);
  else history.pushState(null, '', path);
  route();
}

document.addEventListener('click', (e) => {
  const a = e.target.closest('a[data-link]');
  if (!a || e.metaKey || e.ctrlKey || e.shiftKey || a.target === '_blank') return;
  e.preventDefault();
  navigate(a.getAttribute('href'));
});
window.addEventListener('popstate', route);

// ------------------------------------------------------------- staff login

/** The logged-in staff member (from /api/me), or null. */
let me = null;

async function loadMe() {
  me = await GET('/api/me');
  return me;
}

/** Roles: admin (everything), bookings (room bookings), av (equipment & loans). */
const hasRole = (role) => !!me && (me.roles.includes('admin') || me.roles.includes(role));

const ROLE_LABELS = { admin: 'Admin', bookings: 'Room bookings', av: 'AV & loans' };

/** Read-only note shown instead of action buttons when a role is missing. */
const needsRoleNote = (role) => h('p', { class: 'muted small' },
  `Only staff with the "${ROLE_LABELS[role]}" role can change this.`);

// [href, label, role needed to see it (null = all staff), pending-count key]
const ADMIN_NAV = [
  ['/admin/bookings', 'Bookings', null, 'pending_bookings'],
  ['/admin/calendar', 'Calendar', null],
  ['/admin/loans', 'Loans', null, 'pending_loans'],
  ['/admin/check', 'Quick check', null],
  ['/admin/schedule', 'Schedule', null],
  ['/admin/stock', 'Stock', null],
  ['/admin/equipment', 'Equipment', null],
  ['/admin/rooms', 'Rooms', null],
  ['/admin/groups', 'Groups', null],
  ['/admin/events', 'Church events', null],
  ['/admin/users', 'Users', 'admin'],
  ['/admin/settings', 'Settings', null],
];

function showNav(path) {
  const nav = document.getElementById('nav');
  const isAdmin = path.startsWith('/admin') && path !== '/admin/login' && !!me;
  nav.hidden = !isAdmin;
  if (!isAdmin) return;
  nav.replaceChildren(...ADMIN_NAV.filter(([, , role]) => !role || hasRole(role)).map(([href, label, , countKey]) => {
    const count = countKey ? me[countKey] : 0;
    return h('a', { href, 'data-link': true, class: path.startsWith(href) ? 'active' : '' },
      label, count ? h('span', { class: 'count' }, count) : null);
  }));
}

/** Where staff land after logging in. */
const adminHome = () => (hasRole('av') && !hasRole('bookings') ? '/admin/loans' : '/admin/bookings');

async function route() {
  const path = location.pathname.replace(/\/+$/, '') || '/';
  const m = (re) => path.match(re);
  let r;
  if (site !== 'church') return pagePlatform();
  try {
    // Refresh who is logged in (and pending counts) on every console page.
    if (path.startsWith('/admin') && path !== '/admin/login') await loadMe();
    showNav(path);
    if (path === '/') return await pageHome();
    if (path === '/privacy') return await pagePrivacy();
    if (path === '/request') return await pageRequestForm();
    if (path === '/rooms') return await pageCalendar(false);
    if (path === '/book') return await pageBookRoom();
    if ((r = m(/^\/booking\/([A-Za-z0-9]+)$/))) return await pageBookingStatus(r[1]);
    if ((r = m(/^\/status\/([A-Za-z0-9]+)$/))) return await pageStatus(r[1]);
    if (path === '/admin/login') return pageLogin();
    if (path === '/admin') return navigate(adminHome(), true);
    if (path === '/admin/loans') return await pageLoans();
    if (path === '/admin/calendar') return await pageCalendar(true);
    if (path === '/admin/bookings') return await pageBookings();
    if (path === '/admin/bookings/new') return await pageBookingEdit(null);
    if ((r = m(/^\/admin\/bookings\/(\d+)\/edit$/))) return await pageBookingEdit(+r[1]);
    if ((r = m(/^\/admin\/bookings\/(\d+)$/))) return await pageBooking(+r[1]);
    if ((r = m(/^\/admin\/loans\/(\d+)$/))) return await pageLoan(+r[1]);
    if (path === '/admin/check') return await pageCheck();
    if (path === '/admin/schedule') return await pageSchedule();
    if (path === '/admin/stock') return await pageStock();
    if (path === '/admin/equipment') return await pageEquipment();
    if (path === '/admin/rooms') return await pageRooms();
    if (path === '/admin/groups') return await pageGroups();
    if (path === '/admin/events') return await pageEvents();
    if (path === '/admin/settings') return await pageSettings();
    if (path === '/admin/users') return await pageUsers();
    render(h('h1', {}, 'Not found'), h('p', {}, h('a', { href: '/', 'data-link': true }, 'Go home')));
  } catch (e) {
    if (e.status === 401) return;
    render(h('div', { class: 'banner bad' }, e.message));
  }
}

// ------------------------------------------------------------------ public

let churchName = 'RoomLog';
/**
 * What this address is: 'church' (the usual case, and single-church servers),
 * 'platform' (the main domain of a server hosting many churches) or 'none'
 * (an address on such a server with no church).
 */
let site = 'church';
let platform = null;
/** Whether the forms offer organisers updates on WhatsApp. */
let publicWhatsApp = false;
async function loadInfo() {
  try {
    const info = await GET('/api/public/info');
    churchName = info.church_name;
    publicWhatsApp = !!info.whatsapp;
    document.getElementById('brand-name').textContent = churchName;
  } catch (e) {
    if (e.status !== 404) return; // offline
    try {
      platform = await GET('/api/platform/info');
      site = 'platform';
    } catch (_) {
      site = 'none';
    }
  }
}

// --------------------------------------------------------------- platform

/** "St Mary's, Oxford" -> "st-marys-oxford" */
const slugify = (s) => s.toLowerCase().normalize('NFKD').replace(/[\u0300-\u036f']/g, '')
  .replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 40).replace(/-+$/, '');

function pagePlatform() {
  showNav('/');
  if (site === 'none') {
    return render(h('div', { class: 'hero' },
      h('h1', {}, "There's no church at this address"),
      h('p', { class: 'muted' }, 'Check the link you were given, or ask the church office for the right one.')));
  }
  const intro = h('div', { class: 'hero' },
    h('h1', {}, 'RoomLog'),
    h('p', { class: 'muted' }, 'Room bookings, AV equipment and loans for your church, in one place.'));
  if (!platform.signup_open) {
    return render(intro, h('div', { class: 'card', style: 'max-width:520px;margin:0 auto' },
      h('p', {}, 'New churches are set up by the administrator of this server.'),
      h('p', { class: 'muted small' }, "Already using RoomLog? Go to your church's own address, e.g. ",
        h('code', {}, `your-church.${platform.base_domain}`), '.')));
  }

  const churchNameInput = h('input', { autocomplete: 'organization', required: true });
  const address = h('input', { autocapitalize: 'none', spellcheck: 'false', required: true, pattern: '[a-z0-9]+(-[a-z0-9]+)*', minlength: 3, maxlength: 40 });
  const preview = h('strong', {}, `your-church.${platform.base_domain}`);
  const showAddress = () => { preview.textContent = `${address.value || 'your-church'}.${platform.base_domain}`; };
  let addressEdited = false;
  churchNameInput.addEventListener('input', () => {
    if (!addressEdited) address.value = slugify(churchNameInput.value);
    showAddress();
  });
  address.addEventListener('input', () => { addressEdited = true; address.value = address.value.toLowerCase(); showAddress(); });
  const yourName = h('input', { autocomplete: 'name', required: true });
  const email = h('input', { type: 'email', autocomplete: 'email' });
  const username = h('input', { value: 'admin', autocomplete: 'username', autocapitalize: 'none', spellcheck: 'false', required: true });
  const password = h('input', { type: 'password', autocomplete: 'new-password', minlength: 8, required: true });
  const zones = typeof Intl.supportedValuesOf === 'function' ? Intl.supportedValuesOf('timeZone') : [];
  const zone = h('input', { value: Intl.DateTimeFormat().resolvedOptions().timeZone || '', list: 'signup-zones', autocomplete: 'off' });
  const demo = h('input', { type: 'checkbox' });
  const country = h('input', { autocomplete: 'country', placeholder: 'e.g. GB' });
  const accept = h('input', { type: 'checkbox', required: true });
  const btn = h('button', { class: 'primary', type: 'submit' }, 'Create our RoomLog');
  const form = h('form', { class: 'card', style: 'max-width:520px;margin:0 auto' },
    h('h2', {}, 'Set up your church'),
    field('Church name', churchNameInput, { required: true }),
    field('Address', address, { required: true, hint: h('span', {}, 'Staff and organisers will find you at ', preview,
      '. Lowercase letters, digits and hyphens.') }),
    field('Time zone', zone, { hint: 'All dates and times are in this zone.' }),
    h('datalist', { id: 'signup-zones' }, zones.map((z) => h('option', { value: z }))),
    h('h2', {}, 'Your admin account'),
    field('Your name', yourName, { required: true }),
    field('Email', email),
    field('Username', username, { required: true }),
    field('Password', password, { required: true, hint: 'At least 8 characters.' }),
    field('Country your church is based in', country, { hint: 'Helps us apply the right data protection rules. You can change it later in Settings.' }),
    h('label', { class: 'check' }, demo, ' Start with sample rooms, equipment and events to try it out'),
    h('p', { class: 'muted small' }, 'Your church controls the booking and loan details it enters; the operator of this server processes them only to provide RoomLog. '
      + 'By creating an account you accept the operator\'s terms and data processing agreement. Ask the operator for a copy if you haven\'t seen them.'),
    h('label', { class: 'check' }, accept, ' I accept the terms and data processing agreement *'),
    btn);
  form.addEventListener('submit', busy(btn, async () => {
    const r = await POST('/api/platform/signup', {
      church_name: churchNameInput.value, address: address.value, your_name: yourName.value, email: email.value,
      username: username.value, password: password.value, time_zone: zone.value.trim(), demo: demo.checked,
      country: country.value.trim(), accept_privacy: accept.checked,
    });
    const login = `${location.protocol}//${r.host}/admin/login`;
    render(intro, h('div', { class: 'card', style: 'max-width:520px;margin:0 auto' },
      h('div', { class: 'banner ok' }, `${churchNameInput.value} is ready`),
      h('p', {}, 'Your address is ', h('strong', {}, r.host), '. Log in there as ', h('strong', {}, username.value), ' to add rooms, equipment and staff.'),
      h('a', { class: 'btn primary', href: login }, 'Go to your RoomLog')));
  }));
  render(intro, form);
}

const MY_REQUESTS_KEY = 'roomlog.myRequests';
// Status links organisers saved before the rename from Quippy.
const LEGACY_MY_REQUESTS_KEY = 'quippy.myRequests';

function myRequests() {
  const saved = localStorage.getItem(MY_REQUESTS_KEY) ?? localStorage.getItem(LEGACY_MY_REQUESTS_KEY);
  return JSON.parse(saved || '[]');
}

/** Remember a request's private status link on this device. kind: 'loan' | 'booking'. */
function rememberRequest(kind, token, label) {
  const mine = myRequests();
  mine.unshift({ kind, token, label });
  localStorage.setItem(MY_REQUESTS_KEY, JSON.stringify(mine.slice(0, 20)));
}

const requestLink = (r) => (r.kind === 'booking' ? `/booking/${r.token}` : `/status/${r.token}`);

async function pageHome() {
  let staff = false;
  try { await fetch('/api/me', { credentials: 'same-origin' }).then((r) => { staff = r.ok; }); } catch (_) {}
  if (staff) return navigate('/admin', true);
  const mine = myRequests();
  render(
    h('div', { class: 'hero' },
      h('h1', {}, churchName),
      h('p', { class: 'muted' }, 'Book a room at church, or borrow sound and video equipment for an event elsewhere.'),
      h('a', { class: 'btn primary', href: '/book', 'data-link': true }, 'Book a room'),
      h('a', { class: 'btn', href: '/rooms', 'data-link': true }, 'See room availability'),
      h('a', { class: 'btn', href: '/request', 'data-link': true }, 'Borrow equipment'),
      h('div', { style: 'margin-top:1rem' }, h('a', { class: 'small', href: '/admin/login', 'data-link': true }, 'Staff login'))),
    mine.length ? h('div', { class: 'card' },
      h('h2', {}, 'Your requests on this device'),
      h('ul', {}, mine.map((r) => h('li', {}, h('a', { href: requestLink(r), 'data-link': true }, r.label)))),
      h('p', { class: 'muted small' }, 'These private links are stored only in this browser. On a shared computer, forget them when you leave.'),
      h('button', { class: 'small', onclick: () => {
        localStorage.removeItem(MY_REQUESTS_KEY);
        localStorage.removeItem(LEGACY_MY_REQUESTS_KEY);
        toast('Forgotten on this device');
        route();
      } }, 'Forget on this device')) : null,
    h('p', { class: 'muted small', style: 'text-align:center' }, h('a', { href: '/privacy', 'data-link': true }, 'Privacy notice')),
  );
}

/** Short privacy line for public forms; full text lives on /privacy. */
const privacyLine = () => h('p', { class: 'muted small' },
  'We use your details only to handle this request. See our ',
  h('a', { href: '/privacy', 'data-link': true }, 'privacy notice'),
  ' for how long we keep them and your rights. Please don\'t include health or safeguarding details in notes.');

async function pagePrivacy() {
  let n = {};
  try { n = await GET('/api/privacy/notice'); } catch (_) { /* offline: generic wording still holds */ }
  const who = n.church_name || churchName;
  const contact = n.privacy_contact || 'the church office';
  const retention = n.retention_months > 0
    ? `We remove organiser contact details from finished requests ${n.retention_months} months after they end.`
    : 'We keep finished requests until the church removes them; ask us if you want yours removed sooner.';
  render(
    h('h1', {}, 'Privacy notice'),
    h('div', { class: 'card' },
      h('p', {}, h('strong', {}, who), ' uses RoomLog to manage room bookings and equipment loans.'),
      h('h2', {}, 'What we collect and why'),
      h('p', {}, 'When you ask to book a room or borrow equipment we collect your name, organisation (if any), email and/or phone number, the event details and anything you write in notes. We use them to consider your request, run the booking or loan, and contact you about it.'),
      h('h2', {}, 'Who sees it'),
      h('p', {}, 'Church staff who manage bookings and equipment. Your event name appears on the public busy-times page only if you choose “show the event name”; otherwise it shows as “Booked”. If you ask for WhatsApp updates, messages about your request go to your number via WhatsApp. You can change those choices any time from your private status link.'),
      h('h2', {}, 'How long we keep it'),
      h('p', {}, retention),
      h('h2', {}, 'Your status link'),
      h('p', {}, 'The link we give you is a private key to your request: anyone with it can view and cancel the request. Keep it safe and don\'t post it publicly. Links for finished requests stop working after a year. Links you open are remembered only on this device; you can forget them from the home page.'),
      h('h2', {}, 'Cookies'),
      h('p', {}, 'Staff logins use one essential cookie. We don\'t use analytics or advertising cookies.'),
      h('h2', {}, 'Your rights'),
      h('p', {}, 'You can ask to see your details, correct them, erase them, restrict or object to our use of them. Contact ', h('strong', {}, contact), '. You can also complain to your data protection authority.'),
      h('p', { class: 'muted small' }, 'Please don\'t include health, safeguarding or other sensitive details in request notes — contact the church directly about those.'),
    ),
  );
}

// ---------------------------------------------------------- equipment tree
// Equipment is a tree of kinds ("Microphones" > "Vocal mic" > "Wired vocal mic")
// with models (what's stocked, e.g. "Shure SM58") as leaves. A request line is
// {kind_id, type_id}: "any model of this kind", or "exactly this model".

const wantKey = (w) => (w.kind_id != null ? `k${w.kind_id}` : `m${w.type_id}`);
const keyWant = (k) => (k[0] === 'k' ? { kind_id: +k.slice(1), type_id: null } : { kind_id: null, type_id: +k.slice(1) });

/**
 * Kinds and models in tree order, for pickers and tables: [{ key, depth, kind | model }].
 * At each level sub-kinds come first, then models. Models whose kind isn't in
 * `kinds` are listed at the top level.
 */
function treeRows(kinds, models) {
  const known = new Set(kinds.map((k) => k.id));
  const kidsOf = groupBy(kinds, (k) => (known.has(k.parent_id) ? k.parent_id : null));
  const modelsOf = groupBy(models, (m) => (known.has(m.kind_id) ? m.kind_id : null));
  const out = [];
  const seen = new Set();
  const walk = (parent, depth) => {
    const ks = [...(kidsOf.get(parent) || [])].sort((a, b) => (a.sort_order || 0) - (b.sort_order || 0) || a.name.localeCompare(b.name));
    for (const k of ks) {
      if (seen.has(k.id)) continue;
      seen.add(k.id);
      out.push({ key: `k${k.id}`, depth, kind: k });
      walk(k.id, depth + 1);
    }
    for (const m of [...(modelsOf.get(parent) || [])].sort((a, b) => a.name.localeCompare(b.name))) {
      out.push({ key: `m${m.id}`, depth, model: m });
    }
  };
  walk(null, 0);
  return out;
}

/** Kinds and models from a `refs` object, as arrays. */
const refsCatalog = (refs) => ({
  kinds: Object.entries(refs.kinds || {}).map(([id, k]) => ({ id: +id, ...k })),
  models: Object.entries(refs.types).map(([id, t]) => ({ id: +id, ...t })),
});

const indent = (depth) => '\u00a0\u00a0\u00a0'.repeat(depth);

/**
 * Indent tree options only while the list is open: a closed <select> shows the
 * chosen option's text, which shouldn't start with the indentation.
 */
function indentWhenOpen(s) {
  const label = (o, open) => {
    if (o.dataset.label != null) o.textContent = (open || !o.selected ? indent(+o.dataset.depth) : '') + o.dataset.label;
  };
  const show = (open) => { for (const o of s.options) label(o, open); };
  s.addEventListener('mousedown', () => show(true));
  s.addEventListener('change', () => show(false));
  s.addEventListener('blur', () => show(false));
  show(false);
  return s;
}

const treeOption = (attrs, depth, text) => h('option', { ...attrs, 'data-depth': depth, 'data-label': text }, indent(depth) + text);

/** A <select> of the tree. Requestable kinds read "Name (any)"; other kinds are headings. */
function wantSelect(catalog, value) {
  const s = h('select', { 'aria-label': 'Equipment' }, h('option', { value: '' }, 'Choose equipment…'));
  for (const r of treeRows(catalog.kinds, catalog.models)) {
    if (r.kind) {
      s.append(treeOption({ value: r.key, disabled: !r.kind.requestable, class: 'kind-option' },
        r.depth, r.kind.name + (r.kind.requestable ? ' (any)' : '')));
    } else {
      s.append(treeOption({ value: r.key }, r.depth, r.model.name));
    }
  }
  if (value) {
    if (![...s.options].some((o) => o.value === value && !o.disabled)) s.append(h('option', { value }, 'Other (no longer listed)'));
    s.value = value;
  }
  return indentWhenOpen(s);
}

/** Rows of "what × how many". catalog: { kinds, models }. */
function itemsEditor(catalog, initial = []) {
  const wrap = h('div');
  const rows = h('div');
  const addRow = (key, quantity = 1) => {
    const sel = wantSelect(catalog, key);
    const qty = h('input', { type: 'number', min: 1, value: quantity, 'aria-label': 'Quantity' });
    const row = h('div', { class: 'item-row' }, sel, qty,
      h('button', { type: 'button', class: 'small', title: 'Remove', onclick: () => row.remove() }, '✕'));
    rows.append(row);
  };
  initial.forEach((i) => addRow(wantKey(i), i.quantity));
  if (!initial.length) addRow();
  wrap.append(rows, h('button', { type: 'button', class: 'small', onclick: () => addRow() }, '+ Add item'));
  return {
    el: wrap,
    get() {
      return [...rows.children]
        .map((r) => ({ key: r.querySelector('select').value, quantity: +r.querySelector('input').value }))
        .filter((i) => i.key && i.quantity > 0)
        .map((i) => ({ ...keyWant(i.key), quantity: i.quantity }));
    },
  };
}

const ANY_HINT = 'Choose a kind marked "(any)" if you don\'t mind which model; the AV team will pick one.';

function publicCheckView(check) {
  if (check.fully_available) {
    return h('div', { class: 'banner ok' }, 'Good news: everything you asked for is currently available.',
      h('p', {}, 'Your request still needs to be confirmed by the AV team.'));
  }
  return h('div', { class: 'banner warn' }, 'Some items are limited for those dates.',
    h('ul', {}, check.items.map((i) => h('li', {},
      i.available >= i.requested ? `${i.name}: ${i.requested} available ✓`
        : `${i.name}: ${i.available} of ${i.requested} currently available`))),
    h('p', {}, 'You can still submit. The AV team will check whether more can be freed up and get back to you.'));
}

/** "Send me updates on WhatsApp", when the church offers it. */
function whatsappOptIn(checked = false, staff = false) {
  const box = h('input', { type: 'checkbox', checked });
  const el = publicWhatsApp ? h('label', { class: 'check' }, box,
    staff ? 'Send the organiser updates about this booking on WhatsApp (to the phone number above)'
      : 'Send me updates about this request on WhatsApp (to the phone number above)') : null;
  // While the box is hidden (WhatsApp off), keep what was there: a staff edit must not
  // clear an organiser's opt-in for when it's turned back on.
  return { el, checked: () => box.checked };
}

async function pageRequestForm() {
  const catalog = await GET('/api/public/catalog');
  const f = {
    organiser_name: h('input', { autocomplete: 'name' }),
    organisation: h('input', { autocomplete: 'organization' }),
    email: h('input', { type: 'email', autocomplete: 'email' }),
    phone: h('input', { type: 'tel', autocomplete: 'tel' }),
    event_name: h('input'),
    event_location: h('input'),
    pickup_at: h('input', { type: 'datetime-local' }),
    return_at: h('input', { type: 'datetime-local' }),
    notes: h('textarea', { placeholder: 'Anything we should know? e.g. setup help, specific models' }),
  };
  const items = itemsEditor(catalog);
  const result = h('div');
  const wa = whatsappOptIn();
  const payload = () => ({
    ...Object.fromEntries(Object.entries(f).map(([k, el]) => [k, el.value])),
    items: items.get(),
    whatsapp_updates: wa.checked(),
  });
  const checkBtn = h('button', { type: 'button' }, 'Check availability');
  const submitBtn = h('button', { type: 'submit', class: 'primary' }, 'Submit request');
  checkBtn.addEventListener('click', busy(checkBtn, async () => {
    const p = payload();
    const check = await POST('/api/public/check', { pickup_at: p.pickup_at, return_at: p.return_at, items: p.items });
    result.replaceChildren(publicCheckView(check));
  }));
  const form = h('form', { class: 'card' },
    h('h2', {}, 'About you'),
    h('div', { class: 'grid' },
      field('Your name', f.organiser_name, { required: true }),
      field('Organisation / group', f.organisation),
      field('Email', f.email, { hint: 'Email or phone required' }),
      field('Phone', f.phone)),
    wa.el,
    h('h2', {}, 'Your event'),
    h('div', { class: 'grid' },
      field('Event name', f.event_name, { required: true }),
      field('Where will the equipment be used?', f.event_location)),
    h('div', { class: 'grid' },
      field('Pick up from church', f.pickup_at, { required: true }),
      field('Return to church', f.return_at, { required: true })),
    h('h2', {}, 'Equipment'),
    catalog.models.length ? [h('p', { class: 'muted small' }, ANY_HINT), items.el] : h('p', { class: 'muted' }, 'No equipment is currently listed for loan.'),
    h('div', { class: 'field', style: 'margin-top:1rem' }, h('label', {}, 'Notes'), f.notes,
      h('div', { class: 'muted small' }, 'Please don\'t include health, safeguarding or other sensitive details.')),
    result,
    privacyLine(),
    h('div', { class: 'row' }, checkBtn, submitBtn));
  form.addEventListener('submit', busy(submitBtn, async () => {
    const p = payload();
    if (!p.event_name.trim()) throw new Error('Event name is required');
    const res = await POST('/api/public/requests', p);
    rememberRequest('loan', res.token, `Equipment: ${p.event_name} (${fmtDT(p.pickup_at)})`);
    const link = `${location.origin}/status/${res.token}`;
    render(
      h('h1', {}, 'Request sent'),
      publicCheckView(res.check),
      h('div', { class: 'card' },
        h('p', {}, 'Keep this link to check the status of your request and see where to collect the equipment once it is approved:'),
        h('p', {}, h('a', { href: `/status/${res.token}`, 'data-link': true }, link)),
        h('button', { onclick: () => copyText(link) }, 'Copy link')),
    );
  }));
  render(
    h('h1', {}, 'Borrow AV equipment'),
    h('p', { class: 'muted' }, `Fill this in to ask ${churchName} to lend equipment for an off-site event. Check availability before submitting if you like.`),
    form,
  );
}

const STATUS_TEXT = {
  pending: 'Waiting for the AV team to review your request.',
  approved: 'Approved! See below for where to collect each item.',
  collected: 'Equipment collected. Please return it by the return time.',
  returned: 'Returned. Thank you!',
  declined: 'Sorry, this request could not be fulfilled.',
  cancelled: 'This request was cancelled.',
};

async function pageStatus(token) {
  const s = await GET(`/api/public/requests/${token}`);
  const waBox = h('input', { type: 'checkbox', checked: !!s.whatsapp_updates });
  waBox.addEventListener('change', busy(null, async () => {
    await POST(`/api/public/requests/${token}/preferences`, { whatsapp_updates: waBox.checked });
    toast(waBox.checked ? 'WhatsApp updates on' : 'WhatsApp updates off');
  }));
  const prefs = publicWhatsApp ? h('label', { class: 'check' }, waBox, 'Send me updates about this request on WhatsApp') : null;
  const cancelBtn = ['pending', 'approved'].includes(s.status)
    ? h('button', { class: 'danger' }, 'Cancel this request') : null;
  if (cancelBtn) {
    cancelBtn.addEventListener('click', busy(cancelBtn, async () => {
      if (!confirm('Cancel this request?')) return;
      await POST(`/api/public/requests/${token}/cancel`);
      toast('Request cancelled');
      route();
    }));
  }
  render(
    h('h1', {}, s.event_name || 'Your request'),
    h('div', { class: 'card' },
      h('div', { class: 'row' }, statusBadge(s.status), h('span', {}, STATUS_TEXT[s.status] || '')),
      s.message ? h('div', { class: 'banner info', style: 'margin-top:1rem' }, `Message from the AV team: `, h('p', {}, s.message)) : null,
      h('dl', { class: 'kv' },
        h('dt', {}, 'Pick up'), h('dd', {}, fmtDT(s.pickup_at)),
        h('dt', {}, 'Return'), h('dd', {}, fmtDT(s.return_at)))),
    h('div', { class: 'card' }, h('h2', {}, 'Requested'),
      h('ul', {}, s.items.map((i) => h('li', {}, `${i.quantity} × ${i.name}`,
        i.given && i.given.length ? h('span', { class: 'muted' }, ` → ${i.given.map((g) => `${g.quantity} × ${g.name}`).join(', ')}`) : null)))),
    s.collection.length ? h('div', { class: 'card' }, h('h2', {}, 'Where to collect'),
      s.collection.map((c) => [h('h3', {}, c.room), h('ul', {}, c.items.map((i) => h('li', {}, `${i.quantity} × ${i.name}`)))])) : null,
    prefs ? h('div', { class: 'card' }, h('h2', {}, 'Your choices'), prefs,
      h('p', { class: 'muted small' }, 'You can change this any time. See our ', h('a', { href: '/privacy', 'data-link': true }, 'privacy notice'), '.')) : null,
    cancelBtn,
  );
}


// ------------------------------------------------------------ room booking

/** Options for the "Repeats" select, which depend on the first date. */
function repeatOptions(dateStr) {
  const opts = [['none', 'Just once'], ['weekly:1', 'Every week'], ['weekly:2', 'Every 2 weeks'], ['weekly:3', 'Every 3 weeks'], ['weekly:4', 'Every 4 weeks']];
  if (dateStr) {
    const d = new Date(`${dateStr}T00:00`);
    const wd = d.toLocaleDateString(undefined, { weekday: 'long' });
    const nth = Math.ceil(d.getDate() / 7);
    const daysInMonth = new Date(d.getFullYear(), d.getMonth() + 1, 0).getDate();
    opts.push([`monthly:${nth}`, `Monthly on the ${ORDINAL[nth]} ${wd}`]);
    if (d.getDate() + 7 > daysInMonth) opts.push(['monthly:-1', `Monthly on the last ${wd}`]);
  }
  return opts;
}

/**
 * The booking form, shared by the public page and staff.
 * rooms: from /api/public/rooms (with the equipment in each room).
 */
function bookingForm(rooms, initial = {}, { staff = false } = {}) {
  const f = {
    room: h('select', {}, rooms.map((r) => h('option', { value: r.id }, r.name + (r.capacity ? ` (up to ${r.capacity} people)` : '')))),
    title: h('input', { value: initial.title || '' }),
    start: h('input', { type: 'datetime-local', value: initial.start_at ? initial.start_at.slice(0, 16) : '' }),
    end: h('input', { type: 'datetime-local', value: initial.end_at ? initial.end_at.slice(0, 16) : '' }),
    repeat: h('select'),
    until: h('input', { type: 'date', value: initial.until || '' }),
    attendees: h('input', { type: 'number', min: 1, value: initial.attendees ?? '' }),
    av_support: h('input', { type: 'checkbox', checked: initial.av_support }),
    public_title: h('input', { type: 'checkbox', checked: initial.public_title }),
    notes: h('textarea', { placeholder: 'Anything else? e.g. tables and chairs, kitchen use, access before the start time' }),
    organiser_name: h('input', { autocomplete: 'name', value: initial.organiser_name || '' }),
    organisation: h('input', { autocomplete: 'organization', value: initial.organisation || '' }),
    email: h('input', { type: 'email', autocomplete: 'email', value: initial.email || '' }),
    phone: h('input', { type: 'tel', autocomplete: 'tel', value: initial.phone || '' }),
  };
  f.notes.value = initial.notes || '';
  const wa = whatsappOptIn(initial.whatsapp_updates, staff);
  if (initial.room_id) {
    if (!rooms.some((r) => r.id === initial.room_id)) f.room.append(h('option', { value: initial.room_id }, `Room #${initial.room_id}`));
    f.room.value = initial.room_id;
  }
  const initialRepeat = initial.recurrence === 'weekly' ? `weekly:${initial.interval_weeks}`
    : initial.recurrence === 'monthly' ? `monthly:${initial.nth}` : 'none';
  const roomInfo = h('div', { class: 'muted small' });
  const equipment = h('div');
  const needQty = new Map((initial.needs || []).map((n) => [wantKey(n), n.quantity]));
  const repeatFields = h('div');

  const refreshRoom = () => {
    const room = rooms.find((r) => String(r.id) === f.room.value);
    roomInfo.textContent = room ? room.public_notes : '';
    if (!room || !room.equipment.length) {
      equipment.replaceChildren(h('p', { class: 'muted small' }, 'No equipment is listed for this room.'));
      return;
    }
    // The room's own tree: ask for "any" of a kind, or a specific model.
    const models = room.equipment.map((e) => ({ id: e.type_id, name: e.name, kind_id: e.kind_id, quantity: e.quantity }));
    equipment.replaceChildren(h('p', { class: 'muted small' }, ANY_HINT), h('div', {}, treeRows(room.kinds || [], models).map((r) => {
      const item = r.kind || r.model;
      const style = `padding-left:${r.depth * 1.2}rem`;
      if (r.kind && !r.kind.requestable) return h('div', { class: 'tree-heading', style }, item.name);
      const label = r.kind ? `${item.name} (any)` : item.name;
      const qty = h('input', { type: 'number', min: 0, max: item.quantity, value: needQty.get(r.key) || 0, 'aria-label': label, 'data-want': r.key });
      qty.addEventListener('change', () => needQty.set(r.key, +qty.value || 0));
      return h('div', { class: 'item-row' + (r.kind ? ' kind' : ''), style }, qty,
        h('span', {}, label, h('span', { class: 'muted small' }, ` (${item.quantity} in room)`)));
    })));
  };
  const refreshRepeat = (keep) => {
    const current = keep ?? f.repeat.value;
    f.repeat.replaceChildren(...repeatOptions(f.start.value.slice(0, 10)).map(([v, l]) => h('option', { value: v }, l)));
    f.repeat.value = [...f.repeat.options].some((o) => o.value === current) ? current : 'none';
    repeatFields.replaceChildren(...(f.repeat.value === 'none' ? []
      : [field('Last date', f.until, { required: true, hint: 'Repeating bookings can run for up to a year.' })]));
  };
  f.room.addEventListener('change', refreshRoom);
  f.repeat.addEventListener('change', () => refreshRepeat());
  f.start.addEventListener('change', () => {
    // Suggest a two-hour slot when the end is missing or before the start.
    if (f.start.value && (!f.end.value || f.end.value <= f.start.value)) {
      f.end.value = localInput(new Date(new Date(f.start.value).getTime() + 2 * 3600000));
    }
    refreshRepeat();
  });
  refreshRoom();
  refreshRepeat(initialRepeat);

  const payload = () => {
    const [kind, n] = f.repeat.value.split(':');
    return {
      room_id: +f.room.value, title: f.title.value, start_at: f.start.value, end_at: f.end.value,
      recurrence: kind, interval_weeks: kind === 'weekly' ? +n : 1, nth: kind === 'monthly' ? +n : 1,
      until: kind === 'none' ? null : f.until.value || null,
      attendees: f.attendees.value ? +f.attendees.value : null,
      needs: [...equipment.querySelectorAll('input[data-want]')].map((i) => ({ ...keyWant(i.dataset.want), quantity: +i.value || 0 })).filter((n) => n.quantity > 0),
      av_support: f.av_support.checked, public_title: f.public_title.checked, notes: f.notes.value,
      organiser_name: f.organiser_name.value, organisation: f.organisation.value, email: f.email.value, phone: f.phone.value,
      whatsapp_updates: wa.checked(),
    };
  };

  const result = h('div');
  const checkBtn = h('button', { type: 'button' }, 'Check availability');
  checkBtn.addEventListener('click', busy(checkBtn, async () => {
    const check = await POST('/api/public/bookings/check', payload());
    result.replaceChildren(bookingCheckView(check));
  }));

  const el = h('div', {},
    h('div', { class: 'card' },
      h('h2', {}, 'When and where'),
      h('div', { class: 'grid' }, field('Room', f.room, { required: true }), field('Event name', f.title, { required: true })),
      roomInfo,
      h('div', { class: 'grid', style: 'margin-top:0.7rem' },
        field('From', f.start, { required: true, hint: 'Include time to set up' }),
        field('Until', f.end, { required: true, hint: 'Include time to pack down' }),
        field('Repeats', f.repeat)),
      repeatFields,
      h('div', { class: 'grid' }, field('Expected number of people', f.attendees)),
      result,
      checkBtn),
    h('div', { class: 'card' },
      h('h2', {}, 'Equipment in the room'),
      h('p', { class: 'muted small' }, 'Say what you would like to use, so the AV team keeps it in the room for you.'),
      equipment,
      h('label', { class: 'check', style: 'margin-top:0.6rem' }, f.av_support, 'We would like someone from the AV team to help'),
      field('Notes', f.notes, { hint: 'Please don\'t include health, safeguarding or other sensitive details.' })),
    h('div', { class: 'card' },
      h('h2', {}, staff ? 'Organiser' : 'About you'),
      h('div', { class: 'grid' },
        field(staff ? 'Organiser name' : 'Your name', f.organiser_name, { required: true }),
        field('Organisation / group', f.organisation),
        field('Email', f.email, { hint: staff ? null : 'Email or phone required' }),
        field('Phone', f.phone)),
      wa.el,
      h('label', { class: 'check' }, f.public_title, 'Show the event name on the public calendar (otherwise it shows as "Booked")')));
  return { el, payload, result };
}

function bookingCheckView(check) {
  if (!check.clashes.length) {
    return h('div', { class: 'banner ok' },
      check.dates > 1 ? `The room is free on all ${check.dates} dates.` : 'The room is free at that time.',
      h('p', {}, 'Your booking still needs to be approved by the church office.'));
  }
  return h('div', { class: 'banner warn' },
    check.dates > 1 ? `${check.clashes.length} of ${check.dates} dates clash with something already booked:` : 'The room is already booked at that time:',
    h('ul', {}, check.clashes.slice(0, 12).map((c) => h('li', {}, fmtRange(c.start, c.end), ': ',
      c.with.map((w) => `${w.title} (${fmtTime(w.start)}–${fmtTime(w.end)})`).join(', ')))),
    check.clashes.length > 12 ? h('p', {}, `…and ${check.clashes.length - 12} more.`) : null,
    h('p', {}, 'Try a different time or room. For repeating bookings you can still send the request, and the office can approve just the free dates.'));
}

/** Room and times from ?room=&start=&end= (the calendar) or ?date= links. */
function slotFromParams(params) {
  const slot = {};
  const dt = (s) => (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}$/.test(s || '') ? s : null);
  if (params.get('room')) slot.room_id = +params.get('room');
  if (dt(params.get('start')) && dt(params.get('end'))) {
    slot.start_at = params.get('start');
    slot.end_at = params.get('end');
  } else if (/^\d{4}-\d{2}-\d{2}$/.test(params.get('date') || '')) {
    slot.start_at = `${params.get('date')}T10:00`;
    slot.end_at = `${params.get('date')}T12:00`;
  }
  return slot;
}

async function pageBookRoom() {
  const rooms = await GET('/api/public/rooms');
  if (!rooms.length) return render(h('h1', {}, 'Book a room'), h('p', { class: 'muted' }, 'No rooms are available to book online at the moment.'));
  const params = new URLSearchParams(location.search);
  const initial = {};
  if (params.get('room')) initial.room_id = +params.get('room');
  Object.assign(initial, slotFromParams(params));
  const form = bookingForm(rooms, initial);
  const submit = h('button', { type: 'submit', class: 'primary' }, 'Send booking request');
  const wrap = h('form', {}, form.el, privacyLine(), h('div', { class: 'row' }, submit));
  wrap.addEventListener('submit', busy(submit, async () => {
    const p = form.payload();
    const res = await POST('/api/public/bookings', p);
    rememberRequest('booking', res.token, `Room: ${p.title} (${fmtDT(p.start_at)})`);
    const link = `${location.origin}/booking/${res.token}`;
    render(
      h('h1', {}, 'Booking request sent'),
      bookingCheckView(res.check),
      h('div', { class: 'card' },
        h('p', {}, 'The church office will review your request. Keep this link to check whether it has been approved:'),
        h('p', {}, h('a', { href: `/booking/${res.token}`, 'data-link': true }, link)),
        h('button', { onclick: () => copyText(link) }, 'Copy link')),
    );
  }));
  render(
    h('h1', {}, 'Book a room'),
    h('p', { class: 'muted' }, 'Ask to use a room at ', churchName, '. Every request is reviewed by the church office. ',
      h('a', { href: '/rooms', 'data-link': true }, 'See what is already booked'), ', or choose a free time on the calendar.'),
    wrap,
  );
}

const BOOKING_STATUS_TEXT = {
  pending: 'Waiting for the church office to review your request.',
  approved: 'Approved. The room is booked for you.',
  declined: 'Sorry, this booking could not be approved.',
  cancelled: 'This booking was cancelled.',
};

async function pageBookingStatus(token) {
  const s = await GET(`/api/public/bookings/${token}`);
  const savePrefs = busy(null, async () => {
    await POST(`/api/public/bookings/${token}/preferences`, { whatsapp_updates: waBox.checked, public_title: titleBox.checked });
    toast('Choices saved');
  });
  const waBox = h('input', { type: 'checkbox', checked: !!s.whatsapp_updates, onchange: savePrefs });
  const titleBox = h('input', { type: 'checkbox', checked: !!s.public_title, onchange: savePrefs });
  const cancelBtn = ['pending', 'approved'].includes(s.status) ? h('button', { class: 'danger' }, 'Cancel this booking') : null;
  if (cancelBtn) {
    cancelBtn.addEventListener('click', busy(cancelBtn, async () => {
      if (!confirm(s.repeats ? 'Cancel this booking, including all its dates?' : 'Cancel this booking?')) return;
      await POST(`/api/public/bookings/${token}/cancel`);
      toast('Booking cancelled');
      route();
    }));
  }
  render(
    h('h1', {}, s.title),
    h('div', { class: 'card' },
      h('div', { class: 'row' }, statusBadge(s.status), h('span', {}, BOOKING_STATUS_TEXT[s.status] || '')),
      s.message ? h('div', { class: 'banner info', style: 'margin-top:1rem' }, 'Message from the church office: ', h('p', {}, s.message)) : null,
      h('dl', { class: 'kv' },
        h('dt', {}, 'Room'), h('dd', {}, s.room),
        h('dt', {}, 'When'), h('dd', {}, s.repeats ? s.description : fmtRange(s.start_at, s.end_at)),
        s.cancelled_dates.length ? [h('dt', {}, 'Except'), h('dd', {}, s.cancelled_dates.map((d) => h('span', { class: 'pill' }, fmtDT(d))))] : null,
        s.needs.length ? [h('dt', {}, 'Equipment'), h('dd', {}, s.needs.map((n) => h('span', { class: 'pill' }, `${n.quantity} × ${n.name}`)))] : null,
        s.av_support ? [h('dt', {}, 'AV help'), h('dd', {}, 'Requested')] : null)),
    h('div', { class: 'card' }, h('h2', {}, 'Your choices'),
      publicWhatsApp ? h('label', { class: 'check' }, waBox, 'Send me updates about this booking on WhatsApp') : null,
      h('label', { class: 'check' }, titleBox, 'Show the event name on the public calendar (otherwise it shows as "Booked")'),
      h('p', { class: 'muted small' }, 'You can change these any time. See our ', h('a', { href: '/privacy', 'data-link': true }, 'privacy notice'), '.')),
    cancelBtn,
  );
}

// ------------------------------------------------------------------- admin

function pageLogin() {
  showNav('/admin/login');
  const user = h('input', { autocomplete: 'username', autocapitalize: 'none', spellcheck: 'false' });
  const pw = h('input', { type: 'password', autocomplete: 'current-password' });
  const btn = h('button', { class: 'primary', type: 'submit' }, 'Log in');
  const form = h('form', { class: 'card', style: 'max-width:380px;margin:2rem auto' },
    h('h1', {}, 'Staff login'), field('Username', user), field('Password', pw), btn,
    h('p', { class: 'muted small' }, 'Forgotten your password? Ask an admin to reset it.'));
  form.addEventListener('submit', busy(btn, async () => {
    const r = await POST('/api/login', { username: user.value, password: pw.value });
    if (r.mfa_required) {
      const code = h('input', { inputmode: 'numeric', autocomplete: 'one-time-code', placeholder: '123456 or recovery code' });
      const verify = h('button', { class: 'primary', type: 'submit' }, 'Verify');
      const mfaForm = h('form', { class: 'card', style: 'max-width:380px;margin:2rem auto' },
        h('h1', {}, 'Two-factor authentication'),
        h('p', { class: 'muted small' }, 'Enter the code from your authenticator app, or a recovery code.'),
        field('Code', code), verify);
      mfaForm.addEventListener('submit', busy(verify, async () => {
        await POST('/api/login/mfa', { mfa_token: r.mfa_token, code: code.value.trim() });
        await loadMe();
        navigate(adminHome(), true);
      }));
      render(mfaForm);
      code.focus();
      return;
    }
    await loadMe();
    navigate(adminHome(), true);
  }));
  render(form);
  user.focus();
}

const LOAN_FILTERS = [['open', 'Open'], ['pending', 'Pending'], ['approved', 'Approved'], ['collected', 'Out now'], ['returned', 'Returned'], ['declined', 'Declined'], ['cancelled', 'Cancelled'], ['all', 'All']];

async function pageLoans() {
  const params = new URLSearchParams(location.search);
  const status = params.get('status') || 'open';
  const loans = await GET(`/api/loans?status=${status}`);
  const now = new Date();
  render(
    h('div', { class: 'row' }, h('h1', {}, 'Loan requests'), h('span', { class: 'spacer' }),
      hasRole('av') ? h('a', { class: 'btn', href: '/request', 'data-link': true }, '+ New request') : null),
    h('div', { class: 'row', style: 'margin-bottom:0.8rem' }, LOAN_FILTERS.map(([k, label]) =>
      h('a', { class: 'btn small' + (k === status ? ' primary' : ''), href: `/admin/loans?status=${k}`, 'data-link': true }, label))),
    loans.length === 0 ? h('p', { class: 'muted' }, 'Nothing here.') :
      h('div', { class: 'card table-wrap' }, h('table', {},
        h('thead', {}, h('tr', {}, ['Status', 'Event', 'Organiser', 'Pick up', 'Return', 'Items'].map((t) => h('th', {}, t)))),
        h('tbody', {}, loans.map((l) => {
          const overdue = l.status === 'collected' && toDate(l.return_at) < now;
          return h('tr', { class: 'clickable', onclick: () => navigate(`/admin/loans/${l.id}`) },
            h('td', {}, statusBadge(l.status), overdue ? h('div', { class: 'badge declined' }, 'overdue') : null),
            h('td', {}, l.event_name || '—'),
            h('td', {}, l.organiser_name, l.organisation ? h('div', { class: 'muted small' }, l.organisation) : null),
            h('td', {}, fmtDT(l.pickup_at)),
            h('td', {}, fmtDT(l.return_at)),
            h('td', { class: 'num' }, l.item_count));
        })))),
  );
}

// ---------------------------------------------------------- admin: bookings

const BOOKING_FILTERS = [['open', 'Open'], ['pending', 'Pending'], ['approved', 'Approved'], ['declined', 'Declined'], ['cancelled', 'Cancelled'], ['all', 'All']];

async function pageBookings() {
  const status = new URLSearchParams(location.search).get('status') || 'open';
  const [bookings, rooms] = await Promise.all([GET(`/api/bookings?status=${status}`), GET('/api/rooms')]);
  const rName = Object.fromEntries(rooms.map((r) => [r.id, r.name]));
  render(
    h('div', { class: 'row' }, h('h1', {}, 'Room bookings'), h('span', { class: 'spacer' }),
      h('a', { class: 'btn', href: '/admin/calendar', 'data-link': true }, 'Calendar'),
      hasRole('bookings') ? h('a', { class: 'btn primary', href: '/admin/bookings/new', 'data-link': true }, '+ New booking') : null),
    h('div', { class: 'row', style: 'margin-bottom:0.8rem' }, BOOKING_FILTERS.map(([k, label]) =>
      h('a', { class: 'btn small' + (k === status ? ' primary' : ''), href: `/admin/bookings?status=${k}`, 'data-link': true }, label))),
    bookings.length === 0 ? h('p', { class: 'muted' }, 'Nothing here.') :
      h('div', { class: 'card table-wrap' }, h('table', {},
        h('thead', {}, h('tr', {}, ['Status', 'Event', 'Room', 'When', 'Organiser'].map((t) => h('th', {}, t)))),
        h('tbody', {}, bookings.map((b) => h('tr', { class: 'clickable', onclick: () => navigate(`/admin/bookings/${b.id}`) },
          h('td', {}, statusBadge(b.status)),
          h('td', {}, b.title,
            b.av_support || b.needs.length ? h('div', {}, h('span', { class: 'pill' }, b.av_support ? 'AV help wanted' : 'Uses equipment')) : null),
          h('td', {}, rName[b.room_id] || `#${b.room_id}`),
          h('td', {}, b.recurrence === 'none' ? fmtRange(b.start_at, b.end_at) : b.description),
          h('td', {}, b.organiser_name, b.organisation ? h('div', { class: 'muted small' }, b.organisation) : null)))))),
  );
}

async function pageBookingEdit(id) {
  if (!hasRole('bookings')) return render(h('h1', {}, 'Room booking'), needsRoleNote('bookings'));
  const [rooms, existing] = await Promise.all([GET('/api/public/rooms'), id ? GET(`/api/bookings/${id}`) : null]);
  const initial = existing ? existing.booking : slotFromParams(new URLSearchParams(location.search));
  const form = bookingForm(rooms, initial, { staff: true });
  const save = h('button', { type: 'submit', class: id ? 'primary' : '' }, id ? 'Save changes' : 'Save as pending');
  const saveApprove = id ? null : h('button', { type: 'button', class: 'primary' }, 'Save & approve');
  const wrap = h('form', {}, form.el, h('div', { class: 'row' }, saveApprove, save,
    h('a', { class: 'btn', href: id ? `/admin/bookings/${id}` : '/admin/bookings', 'data-link': true }, 'Cancel')));
  wrap.addEventListener('submit', busy(save, async () => {
    if (id) {
      await PUT(`/api/bookings/${id}`, form.payload());
      toast('Saved');
      return navigate(`/admin/bookings/${id}`);
    }
    const res = await POST('/api/bookings', form.payload());
    toast('Booking saved as pending');
    navigate(`/admin/bookings/${res.id}`);
  }));
  if (saveApprove) {
    saveApprove.addEventListener('click', busy(saveApprove, async () => {
      const res = await POST('/api/bookings', form.payload());
      try {
        await POST(`/api/bookings/${res.id}/approve`, {});
        toast('Booking approved');
      } catch (e) {
        // Usually a clash: the detail page shows what and lets staff decide.
        toast(`Saved as pending: ${e.message}`, true);
      }
      navigate(`/admin/bookings/${res.id}`);
    }));
  }
  render(
    h('div', { class: 'row' }, h('a', { href: id ? `/admin/bookings/${id}` : '/admin/bookings', 'data-link': true }, '← Back')),
    h('h1', {}, id ? `Edit booking: ${initial.title}` : 'New room booking'),
    id ? null : h('p', { class: 'muted' }, 'For bookings that came in by phone or email, or from the old spreadsheet.'),
    wrap,
  );
}

async function pageBooking(id) {
  const d = await GET(`/api/bookings/${id}`);
  const { booking: b, refs } = d;
  const reload = () => pageBooking(id);
  const canEdit = hasRole('bookings');
  const groups = Object.values(refs.groups);

  const message = h('textarea', { placeholder: 'Shown to the organiser on their status page' });
  message.value = b.message_to_organiser;
  const notes = h('textarea', { placeholder: 'Private notes' });
  notes.value = b.admin_notes;
  const orgName = h('input', { value: b.organiser_name || '' });
  const orgEmail = h('input', { type: 'email', value: b.email || '' });
  const orgPhone = h('input', { type: 'tel', value: b.phone || '' });
  const saveNotes = h('button', { class: 'small' }, 'Save notes');
  saveNotes.addEventListener('click', busy(saveNotes, async () => {
    await PATCH(`/api/bookings/${id}`, { admin_notes: notes.value, message_to_organiser: message.value });
    const contact = {};
    if (orgName.value !== (b.organiser_name || '')) contact.organiser_name = orgName.value;
    if (orgEmail.value !== (b.email || '')) contact.email = orgEmail.value;
    if (orgPhone.value !== (b.phone || '')) contact.phone = orgPhone.value;
    if (Object.keys(contact).length) await PATCH(`/api/bookings/${id}/contact`, contact);
    toast('Saved');
  }));

  const actions = [];
  const act = (label, cls, fn) => {
    const btn = h('button', { class: cls }, label);
    btn.addEventListener('click', busy(btn, async () => { if (await fn() !== false) reload(); }));
    actions.push(btn);
  };
  const setStatus = (status, confirmText) => async () => {
    if (confirmText && !confirm(confirmText)) return false;
    await POST(`/api/bookings/${id}/status`, { status, message: message.value });
    toast(`Booking ${status}`);
  };

  // Which regular group the booking's event belongs to ("who to ask" for equipment).
  const groupSel = h('select', {},
    h('option', { value: 'new' }, `New group from organiser: ${b.organisation || b.organiser_name}`),
    h('option', { value: '' }, 'No regular group (one-off)'),
    groups.map((g) => h('option', { value: g.id }, g.name)));
  const existing = groups.find((g) => g.name === (b.organisation || b.organiser_name));
  groupSel.value = existing ? existing.id : b.recurrence === 'none' ? '' : 'new';
  const approveBody = (extra) => ({
    ...extra, message: message.value,
    create_group: groupSel.value === 'new', group_id: groupSel.value && groupSel.value !== 'new' ? +groupSel.value : null,
  });

  const clashCount = d.clashes.length;
  const total = d.dates.length;
  if (canEdit && b.status === 'pending') {
    if (!clashCount) {
      act('Approve', 'primary', async () => { await POST(`/api/bookings/${id}/approve`, approveBody({})); toast('Approved'); });
    } else {
      if (clashCount < total) {
        act(`Approve, skipping ${clashCount} clashing date${clashCount > 1 ? 's' : ''}`, 'primary', async () => {
          await POST(`/api/bookings/${id}/approve`, approveBody({ skip_clashing: true }));
          toast('Approved');
        });
      }
      act('Approve anyway (double-book)', '', async () => {
        if (!confirm('The room will be booked twice at the clashing times. Only do this if everyone involved has agreed. Continue?')) return false;
        await POST(`/api/bookings/${id}/approve`, approveBody({ force: true }));
        toast('Approved');
      });
    }
    act('Decline', 'danger', setStatus('declined', 'Decline this booking? Put a reason in the message to the organiser first.'));
  }
  if (canEdit && b.status === 'approved') {
    act('Back to pending', '', setStatus('pending', 'Take this booking off the calendar and return it to pending? Any changes made to its church event are lost.'));
    act('Cancel booking', 'danger', setStatus('cancelled', 'Cancel this booking and free the room?'));
  }
  if (canEdit && ['declined', 'cancelled'].includes(b.status)) {
    act('Reopen', '', setStatus('pending'));
    act('Delete', 'danger', async () => {
      if (!confirm('Delete this booking request permanently?')) return false;
      await DEL(`/api/bookings/${id}`);
      navigate('/admin/bookings');
      return false;
    });
  }

  const statusLink = `${location.origin}/booking/${b.token}`;
  const withLink = (w) => {
    const other = d.booked_events[w.event_id];
    const label = `${w.title} (${fmtTime(w.start)}–${fmtTime(w.end)})`;
    return other ? h('a', { href: `/admin/bookings/${other}`, 'data-link': true }, label) : label;
  };
  const clashList = h('ul', {}, d.clashes.slice(0, 30).map((c) => h('li', {}, fmtRange(c.start, c.end), ': ',
    c.with.map((w, k) => [k ? ', ' : '', withLink(w)]))),
  d.clashes.length > 30 ? h('li', {}, `…and ${d.clashes.length - 30} more`) : null);

  render(
    h('div', { class: 'row' }, h('a', { href: '/admin/bookings', 'data-link': true }, '← Room bookings')),
    h('div', { class: 'row' }, h('h1', {}, b.title), statusBadge(b.status)),
    h('div', { class: 'card' },
      h('dl', { class: 'kv' },
        h('dt', {}, 'Room'), h('dd', {}, roomName(refs, b.room_id)),
        h('dt', {}, 'When'), h('dd', {}, b.recurrence === 'none' ? fmtRange(b.start_at, b.end_at) : `${b.description} (${total} dates)`),
        d.cancelled_dates.length ? [h('dt', {}, 'Not on'), h('dd', {}, d.cancelled_dates.map((x) => h('span', { class: 'pill' }, fmtDT(x))))] : null,
        h('dt', {}, 'Organiser'), h('dd', {}, b.organiser_name, b.organisation ? ` (${b.organisation})` : ''),
        h('dt', {}, 'Contact'), h('dd', {},
          b.email ? h('a', { href: `mailto:${b.email}` }, b.email) : null, b.email && b.phone ? ' · ' : '',
          b.phone ? h('a', { href: `tel:${b.phone}` }, b.phone) : null, !b.email && !b.phone ? '—' : null),
        b.attendees ? [h('dt', {}, 'People'), h('dd', {}, b.attendees)] : null,
        h('dt', {}, 'Equipment'), h('dd', {}, b.needs.length ? b.needs.map((n) => h('span', { class: 'pill' }, `${n.quantity} × ${wantName(refs, n)}`)) : 'None',
          b.av_support ? h('span', { class: 'pill changed' }, 'AV help wanted') : null),
        h('dt', {}, 'Public calendar'), h('dd', {}, b.public_title ? `Shows "${b.title}"` : 'Shows "Booked"'),
        b.notes ? [h('dt', {}, 'Notes'), h('dd', {}, b.notes)] : null,
        b.decided_by ? [h('dt', {}, 'Decided by'), h('dd', {}, b.decided_by, b.decided_at ? h('span', { class: 'muted small' }, ` · ${fmtDT(b.decided_at)}`) : null)] : null),
      h('div', { class: 'row', style: 'margin-top:0.8rem' },
        h('span', { class: 'muted small' }, 'Organiser status link:'),
        h('a', { href: `/booking/${b.token}`, target: '_blank', class: 'small' }, 'open'),
        h('button', { class: 'small', onclick: () => copyText(statusLink) }, 'Copy'),
        canEdit && b.status === 'pending' ? h('a', { class: 'btn small', href: `/admin/bookings/${id}/edit`, 'data-link': true }, 'Edit request') : null,
        ['pending', 'approved'].includes(b.status) ? h('a', { class: 'btn small', href: `/admin/calendar?view=day&date=${b.start_at.slice(0, 10)}`, 'data-link': true }, 'See on calendar') : null)),

    clashCount ? h('div', { class: b.status === 'pending' ? 'banner bad' : 'banner warn' },
      b.status === 'pending'
        ? (total > 1 ? `${clashCount} of ${total} dates clash with something already in the room:` : 'This clashes with something already in the room:')
        : 'Overlaps with other things in the room:',
      clashList) : b.status === 'pending'
      ? h('div', { class: 'banner ok' }, total > 1 ? `The room is free on all ${total} dates.` : 'The room is free at that time.') : null,

    d.competing_pending.length ? h('div', { class: 'banner info' }, 'Other pending requests want this room at overlapping times: ',
      d.competing_pending.map((c, k) => [k ? ', ' : '', h('a', { href: `/admin/bookings/${c.id}`, 'data-link': true }, `${c.title} (${c.organiser_name})`)]),
      h('p', {}, 'Whichever is approved first gets the room.')) : null,

    d.equipment_impact.length ? h('div', { class: 'banner warn' }, 'The equipment this booking needs would leave approved loans short:',
      h('ul', {}, d.equipment_impact.map((x) => h('li', {},
        h('a', { href: `/admin/loans/${x.loan_id}`, 'data-link': true }, x.loan_name || `Loan #${x.loan_id}`),
        `: short by ${x.short_by} × ${nodeName(refs, x)} in ${roomName(refs, x.room_id)}`))),
      h('p', {}, 'Talk to the AV team before approving, or approve with less equipment.')) : null,

    canEdit ? h('div', { class: 'card' },
      h('h3', {}, 'Organiser details (correct mistakes here)'),
      h('div', { class: 'grid' }, field('Organiser name', orgName), field('Email', orgEmail), field('Phone', orgPhone)),
      b.status === 'pending' ? field('Regular group for this booking', groupSel, { hint: 'Used to contact them if the AV team needs to borrow equipment they use. Repeat hirers usually get their own group.' }) : null,
      field('Message to organiser', message),
      field('Private notes', notes, { hint: 'Don\'t record health, safeguarding or other sensitive details here — use your safeguarding system instead.' }),
      saveNotes) : needsRoleNote('bookings'),
    h('div', { class: 'row' }, actions),
  );
}

const typeName = (refs, id) => (refs.types[id] ? refs.types[id].name : `#${id}`);
const kindName = (refs, id) => (refs.kinds && refs.kinds[id] ? refs.kinds[id].name : `#${id}`);
/** A request line: "Shure SM58", or "Wired vocal mic (any)". */
const wantName = (refs, w) => (w.kind_id != null ? `${kindName(refs, w.kind_id)} (any)` : typeName(refs, w.type_id));
/** A tree node, e.g. the kind or model a problem is about. */
const nodeName = (refs, w) => (w.kind_id != null ? kindName(refs, w.kind_id) : typeName(refs, w.type_id));
const roomName = (refs, id) => refs.rooms[id] || `#${id}`;

/** Collect all "please manage with less" asks from an evaluation, grouped by group. */
function collectAsks(ev) {
  const asks = [];
  for (const item of ev.items) {
    for (const res of item.resolutions) for (const a of res.asks) asks.push(a);
  }
  return groupBy(asks, (a) => (a.group_id === null ? 'none' : a.group_id));
}

function contactMessage(group, asks, refs, ctx) {
  const hi = group && group.contact_name ? `Hi ${group.contact_name.split(' ')[0]},` : 'Hi,';
  const who = ctx.loan ? `${ctx.loan.organisation || ctx.loan.organiser_name}${ctx.loan.event_name ? ` (${ctx.loan.event_name})` : ''}` : 'An external event';
  const lines = asks.map((a) => `• ${fmtDT(a.start)} ${refs.events[a.event_id] || ''} in ${roomName(refs, a.room_id)}: ${a.reduce_to} × ${nodeName(refs, a)} instead of the usual ${a.normally}`);
  const period = ctx.loan ? ` from ${fmtDT(ctx.loan.pickup_at)} to ${fmtDT(ctx.loan.return_at)}` : '';
  return `${hi}\n\n${who} has asked to borrow some of the church's AV equipment${period}. To make it work, could ${group ? group.name : 'your group'} manage with a bit less on:\n\n${lines.join('\n')}\n\nIf that's not possible, no problem, just let me know. Thanks!\n\n${churchName} AV team`;
}

function renderEvaluation(ev, refs, ctx = {}) {
  const out = [];
  const short = ev.items.filter((i) => i.shortfall > 0);
  out.push(ev.fully_available
    ? h('div', { class: 'banner ok' }, 'Everything can be lent without affecting regular church users.')
    : h('div', { class: 'banner warn' }, `Short on ${short.length} item type${short.length > 1 ? 's' : ''}.`,
      h('p', {}, 'See below for who to ask, or approve a partial loan.')));

  out.push(h('div', { class: 'card table-wrap' },
    h('h2', { style: 'margin-top:0' }, 'Availability & where to collect'),
    h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, 'Item'), h('th', { class: 'num' }, 'Requested'), h('th', { class: 'num' }, 'Can lend'), h('th', {}, 'Collect from'), h('th', {}, 'Room detail'))),
      h('tbody', {}, ev.items.map((i) => h('tr', {},
        h('td', {}, wantName(refs, i)),
        h('td', { class: 'num' }, i.requested),
        h('td', { class: 'num' }, i.shortfall ? h('strong', { style: 'color:var(--bad)' }, i.available) : i.available),
        h('td', {}, i.allocation.length ? i.allocation.map((a) => h('div', {},
          i.kind_id != null ? `${a.qty} × ${typeName(refs, a.type_id)} (${roomName(refs, a.room_id)})` : `${a.qty} × ${roomName(refs, a.room_id)}`))
          : h('span', { class: 'muted' }, 'none')),
        h('td', { class: 'small muted' }, i.rooms.map((r) => h('div', {},
          `${roomName(refs, r.room_id)}: owns ${r.stock}, church needs ${r.peak_event_need}`,
          r.peak_on_loan ? `, ${r.peak_on_loan} on other loans` : '',
          ` → spare ${r.spare}`,
          r.overcommitted ? h('strong', { style: 'color:var(--bad)' }, ' (already overbooked!)') : null))),
      ))))));

  const byGroup = collectAsks(ev);
  if (byGroup.size) {
    out.push(h('h2', {}, 'Who to ask'));
    out.push(h('p', { class: 'muted small' }, 'If these regular users can manage with less during the loan, the full request can be met. When someone agrees, mark it here and the plan updates.'));
    for (const [gid, asks] of byGroup) {
      const g = gid === 'none' ? null : refs.groups[gid];
      const msg = contactMessage(g, asks, refs, ctx);
      const agreeAll = ctx.loan && hasRole('av') ? h('button', { class: 'small primary' }, 'They agreed to all') : null;
      const wa = g && g.contact_phone && ctx.whatsapp && ctx.loan && hasRole('av') && ['pending', 'approved'].includes(ctx.loan.status)
        ? askOnWhatsApp(g, asks, msg, ctx) : null;
      if (agreeAll) agreeAll.addEventListener('click', busy(agreeAll, async () => {
        for (const a of asks) await agree(a, ctx);
        toast('Recorded');
        ctx.reload && ctx.reload();
      }));
      out.push(h('div', { class: 'card contact' },
        h('div', { class: 'row' },
          h('div', {},
            h('div', { class: 'who' }, g ? g.name : 'No regular group (one-off event)'),
            g ? h('div', { class: 'small' },
              g.contact_name || 'No contact name', ' · ',
              g.contact_phone ? h('a', { href: `tel:${g.contact_phone}` }, g.contact_phone) : 'no phone', ' · ',
              g.contact_email ? h('a', { href: `mailto:${g.contact_email}?subject=${encodeURIComponent('AV equipment request')}&body=${encodeURIComponent(msg)}` }, g.contact_email) : 'no email') : null),
          h('span', { class: 'spacer' }),
          h('button', { class: 'small', onclick: () => copyText(msg) }, 'Copy message'),
          g && g.contact_phone ? h('a', { class: 'btn small', href: `sms:${g.contact_phone.replace(/\s+/g, '')}?&body=${encodeURIComponent(msg)}` }, 'Text') : null,
          wa && wa.button,
          agreeAll),
        wa && wa.panel,
        asks.map((a) => {
          const btn = ctx.loan && hasRole('av') ? h('button', { class: 'small' }, 'Agreed') : null;
          if (btn) btn.addEventListener('click', busy(btn, async () => {
            await agree(a, ctx);
            toast('Recorded');
            ctx.reload && ctx.reload();
          }));
          return h('div', { class: 'ask row' },
            h('div', {},
              h('div', {}, h('strong', {}, refs.events[a.event_id] || 'Event'), ` · ${roomName(refs, a.room_id)} · ${fmtDT(a.start)}–${fmtTime(a.end)}`),
              h('div', {}, `${wantName(refs, a)}: `, h('span', { class: 'strike' }, a.normally), ` → ${a.reduce_to}`)),
            h('span', { class: 'spacer' }), btn);
        })));
    }
  }

  const unres = ev.items.filter((i) => i.unresolvable > 0);
  if (unres.length) {
    out.push(h('div', { class: 'banner bad' }, 'Cannot be found even if every church group agreed:',
      h('ul', {}, unres.map((i) => h('li', {},
        `${i.unresolvable} × ${wantName(refs, i)}`,
        i.blocking_loans.length ? h('span', {}, ' (some are out on loan ',
          i.blocking_loans.map((id, k) => [k ? ', ' : '', h('a', { href: `/admin/loans/${id}`, 'data-link': true }, `#${id}`)]), ')') : ' (not enough owned)')))));
  }
  return out;
}

/**
 * "Ask on WhatsApp": sends the drafted message (editable) and a Yes/No poll to
 * the group's contact. "Yes" records the reductions, as "They agreed to all".
 */
function askOnWhatsApp(group, asks, msg, ctx) {
  const earlier = (ctx.asked || []).filter((x) => x.group_id === group.id);
  const last = earlier[earlier.length - 1];
  const state = !last ? null
    : last.answer ? `Answered on WhatsApp: "${last.answer}"`
      : last.status === 'failed' ? `Couldn't send on WhatsApp: ${last.last_error}`
        : last.status === 'pending' ? 'Sending on WhatsApp…' : 'Asked on WhatsApp, waiting for an answer';
  const panel = h('div', {}, state ? h('p', { class: 'small' }, h('strong', {}, state)) : null);
  const button = h('button', { class: 'small' }, last ? 'Ask again on WhatsApp' : 'Ask on WhatsApp');
  button.addEventListener('click', () => {
    const text = h('textarea', { rows: 8 });
    text.value = msg;
    const send = h('button', { class: 'small primary' }, 'Send');
    send.addEventListener('click', busy(send, async () => {
      await POST(`/api/loans/${ctx.loan.id}/whatsapp-ask`, {
        group_id: group.id,
        message: text.value,
        asks: asks.map((a) => ({ event_id: a.event_id, occurrence_start: a.start, kind_id: a.kind_id, type_id: a.type_id, reduce_to: a.reduce_to })),
      });
      toast('Sending on WhatsApp');
      ctx.reload && ctx.reload();
    }));
    panel.replaceChildren(
      h('p', { class: 'small muted' }, `${group.contact_name || group.name} gets this message, then a poll: "Yes, that's fine" or "No, sorry". If they say yes, it's recorded here as agreed.`),
      text,
      h('div', { class: 'row' }, send, h('button', { class: 'small', onclick: () => panel.replaceChildren() }, 'Cancel')));
    text.focus();
  });
  return { button, panel };
}

async function agree(a, ctx) {
  await POST('/api/overrides', {
    event_id: a.event_id,
    occurrence_start: a.start,
    kind_id: a.kind_id,
    type_id: a.type_id,
    quantity: a.reduce_to,
    note: `Agreed for loan #${ctx.loan.id}`,
    loan_id: ctx.loan.id,
  });
}

function pickList(loan, refs) {
  const byRoom = groupBy(loan.allocations, (a) => a.room_id);
  return h('div', { class: 'card' },
    h('div', { class: 'row' }, h('h2', { style: 'margin:0' }, loan.status === 'collected' ? 'Return to' : 'Collection list'),
      h('span', { class: 'spacer' }), h('button', { class: 'small', onclick: () => window.print() }, 'Print')),
    [...byRoom].map(([room, allocs]) => [
      h('h3', {}, roomName(refs, room)),
      h('ul', {}, allocs.map((a) => h('li', {}, `${a.quantity} × ${typeName(refs, a.type_id)}`)))]));
}

/** Is model `typeId` somewhere below kind `kindId`? */
function modelUnder(refs, typeId, kindId) {
  let k = refs.types[typeId] ? refs.types[typeId].kind_id : null;
  for (let depth = 0; k != null && depth < 32; depth++) {
    if (k === kindId) return true;
    k = refs.kinds[k] ? refs.kinds[k].parent_id : null;
  }
  return false;
}

/**
 * "Models to hand out" on a pending loan. Starts from the engine's suggestion;
 * the AV team can swap models, rooms and quantities. The server checks that the
 * choice serves the request and that the rooms can spare it.
 */
function allocEditor(loan, ev, refs, stock, onChange) {
  const suggested = new Map(ev.items.map((i) => [wantKey(i), i.allocation]));
  const owners = groupBy(stock, (s) => s.type_id);
  const byName = (a, b) => typeName(refs, a).localeCompare(typeName(refs, b));
  const lendable = (t) => refs.types[t] && refs.types[t].lendable;
  const lines = [];

  const lineEl = (item) => {
    const models = item.kind_id != null
      ? [...owners.keys()].filter((t) => modelUnder(refs, t, item.kind_id))
        .sort((a, b) => (lendable(b) - lendable(a)) || byName(a, b))
      : [item.type_id];
    const rows = h('div');
    const count = h('span', { class: 'muted small' });
    const update = () => {
      const chosen = line.chosen();
      count.textContent = `${chosen} of ${item.quantity} chosen`;
      count.style.color = chosen === item.quantity ? '' : 'var(--warn)';
      onChange();
    };
    const addRow = (pick = {}) => {
      const model = h('select', { 'aria-label': 'Model' }, models.map((t) => h('option', { value: t },
        typeName(refs, t) + (item.kind_id != null && !lendable(t) ? ' (not normally lent)' : ''))));
      const room = h('select', { 'aria-label': 'Room' });
      const qty = h('input', { type: 'number', min: 1, value: pick.qty || 1, 'aria-label': 'Quantity' });
      const fillRooms = (roomId) => {
        room.replaceChildren(...(owners.get(+model.value) || []).map((o) =>
          h('option', { value: o.room_id }, `${roomName(refs, o.room_id)} (owns ${o.quantity})`)));
        if (roomId != null) room.value = roomId;
      };
      if (pick.type_id != null) model.value = pick.type_id;
      fillRooms(pick.room_id);
      model.addEventListener('change', () => { fillRooms(); update(); });
      room.addEventListener('change', update);
      qty.addEventListener('input', update);
      const row = h('div', { class: 'item-row' }, model, room, qty,
        h('button', { type: 'button', class: 'small', title: 'Remove', onclick: () => { row.remove(); update(); } }, '✕'));
      row.pick = () => ({ room_id: +room.value, type_id: +model.value, quantity: +qty.value });
      rows.append(row);
    };
    const reset = () => {
      rows.replaceChildren();
      for (const p of suggested.get(wantKey(item)) || []) addRow(p);
    };
    const line = {
      picks: () => [...rows.children].map((r) => r.pick()).filter((p) => p.room_id && p.type_id && p.quantity > 0),
      chosen: () => line.picks().reduce((n, p) => n + p.quantity, 0),
      requested: item.quantity,
      reset: () => { reset(); update(); },
    };
    reset();
    lines.push(line);
    update();
    return h('div', { style: 'margin-bottom:0.8rem' },
      h('div', { class: 'row' }, h('strong', {}, `${item.quantity} × ${wantName(refs, item)}`), count),
      rows,
      models.length
        ? h('button', { type: 'button', class: 'small', onclick: () => { addRow(); update(); } }, '+ Add')
        : h('span', { class: 'muted small' }, 'No room owns anything that fits this line.'));
  };

  const normal = (picks) => JSON.stringify(picks.map((p) => [p.room_id, p.type_id, p.quantity ?? p.qty]).sort());
  const original = normal(loan.items.flatMap((i) => suggested.get(wantKey(i)) || []));
  const editor = {
    get: () => lines.flatMap((l) => l.picks()),
    total: () => lines.reduce((n, l) => n + l.chosen(), 0),
    short: () => lines.some((l) => l.chosen() < l.requested),
    dirty: () => normal(editor.get()) !== original,
  };
  const items = loan.items.map(lineEl);
  editor.el = h('div', { class: 'card no-print' },
    h('div', { class: 'row' }, h('h2', { style: 'margin:0' }, 'Models to hand out'), h('span', { class: 'spacer' }),
      h('button', { type: 'button', class: 'small', onclick: () => { lines.forEach((l) => l.reset()); } }, 'Reset to suggestion')),
    h('p', { class: 'muted small' }, 'Suggested from what each room can spare. Change the models or rooms if you prefer; you will be warned if a room can\'t spare them.'),
    items);
  return editor;
}

async function pageLoan(id) {
  const d = await GET(`/api/loans/${id}`);
  const { loan, refs } = d;
  const reload = () => pageLoan(id);
  const asked = me.whatsapp_on ? await GET(`/api/loans/${id}/whatsapp-ask`) : [];
  const ctx = { loan, reload, whatsapp: me.whatsapp_on, asked };

  const message = h('textarea', { placeholder: 'Shown to the organiser on their status page' });
  message.value = loan.message_to_organiser;
  const notes = h('textarea', { placeholder: 'Private notes' });
  notes.value = loan.admin_notes;
  const orgName = h('input', { value: loan.organiser_name || '' });
  const orgEmail = h('input', { type: 'email', value: loan.email || '' });
  const orgPhone = h('input', { type: 'tel', value: loan.phone || '' });
  const saveBtn = h('button', { class: 'small' }, 'Save notes');
  saveBtn.addEventListener('click', busy(saveBtn, async () => {
    const body = { admin_notes: notes.value, message_to_organiser: message.value };
    if (orgName.value !== (loan.organiser_name || '')) body.organiser_name = orgName.value;
    if (orgEmail.value !== (loan.email || '')) body.email = orgEmail.value;
    if (orgPhone.value !== (loan.phone || '')) body.phone = orgPhone.value;
    await PATCH(`/api/loans/${id}`, body);
    toast('Saved');
  }));

  const statusLink = `${location.origin}/status/${loan.token}`;
  const actions = [];
  const act = (label, cls, fn) => {
    const b = h('button', { class: cls }, label);
    b.addEventListener('click', busy(b, async () => { if (await fn() !== false) reload(); }));
    actions.push(b);
  };
  const setStatus = (status, confirmText) => async () => {
    if (confirmText && !confirm(confirmText)) return false;
    await POST(`/api/loans/${id}/status`, { status, message: message.value });
    toast(`Marked ${status}`);
  };

  let editor = null;
  if (loan.status === 'pending' && hasRole('av')) {
    const approveBtn = h('button', { class: 'primary' });
    const updateApprove = () => {
      approveBtn.textContent = editor.short() ? 'Approve partial loan' : 'Approve & reserve';
      approveBtn.disabled = editor.total() === 0;
    };
    editor = allocEditor(loan, d.evaluation, refs, d.stock, () => editor && updateApprove());
    approveBtn.addEventListener('click', busy(approveBtn, async () => {
      const partial = editor.short();
      if (partial && !confirm('Not everything requested is chosen. Approve and reserve only the models chosen?')) return;
      const body = { message: message.value, partial };
      if (editor.dirty()) body.allocations = editor.get();
      try {
        await POST(`/api/loans/${id}/approve`, body);
      } catch (e) {
        // A room can't spare what was chosen: overbooking needs an explicit OK.
        if (e.status !== 409 || !e.body || !Array.isArray(e.body.detail)) throw e;
        const over = e.body.detail.map((p) => `• ${roomName(refs, p.room_id)}: over by ${p.over} × ${nodeName(refs, p)}`);
        if (!confirm(`${e.message}:\n${over.join('\n')}\n\nReserve anyway? Church events in those rooms will be short.`)) return;
        await POST(`/api/loans/${id}/approve`, { ...body, force: true });
      }
      toast(partial ? 'Approved (partial)' : 'Approved');
      reload();
    }));
    actions.push(approveBtn);
    updateApprove();
    act('Decline', 'danger', setStatus('declined', 'Decline this request? Put a reason in the message to the organiser first.'));
  }
  if (!hasRole('av')) { /* read-only view */ } else if (loan.status === 'approved') {
    act('Mark collected', 'primary', setStatus('collected'));
    act('Back to pending', '', setStatus('pending', 'Release the reserved equipment and return to pending?'));
    act('Cancel loan', 'danger', setStatus('cancelled', 'Cancel this loan? Any agreements with groups for it are released.'));
  }
  if (loan.status === 'collected' && hasRole('av')) act('Mark returned', 'primary', setStatus('returned'));
  if (['declined', 'cancelled'].includes(loan.status) && hasRole('av')) {
    act('Reopen', '', setStatus('pending'));
    act('Delete', 'danger', async () => {
      if (!confirm('Delete this request permanently?')) return false;
      await DEL(`/api/loans/${id}`);
      navigate('/admin/loans');
      return false;
    });
  }

  const overdue = loan.status === 'collected' && toDate(loan.return_at) < new Date();
  render(
    h('div', { class: 'row' }, h('a', { href: '/admin/loans', 'data-link': true, class: 'no-print' }, '← Loan requests')),
    h('div', { class: 'row' }, h('h1', {}, loan.event_name || `Request #${loan.id}`), statusBadge(loan.status),
      overdue ? h('span', { class: 'badge declined' }, 'overdue') : null),
    h('div', { class: 'card' },
      h('dl', { class: 'kv' },
        h('dt', {}, 'Organiser'), h('dd', {}, loan.organiser_name, loan.organisation ? ` (${loan.organisation})` : ''),
        h('dt', {}, 'Contact'), h('dd', {},
          loan.email ? h('a', { href: `mailto:${loan.email}` }, loan.email) : null, loan.email && loan.phone ? ' · ' : '',
          loan.phone ? h('a', { href: `tel:${loan.phone}` }, loan.phone) : null),
        h('dt', {}, 'Used at'), h('dd', {}, loan.event_location || '—'),
        h('dt', {}, 'Pick up'), h('dd', {}, fmtDT(loan.pickup_at)),
        h('dt', {}, 'Return'), h('dd', {}, fmtDT(loan.return_at), h('span', { class: 'muted small' }, ` (+${d.buffer_hours}h turnaround)`)),
        h('dt', {}, 'Requested'), h('dd', {}, loan.items.map((i, k) => {
          // For "any of a kind", show which models were given.
          const given = i.kind_id != null && d.given[k] && d.given[k].length
            ? ` → ${d.given[k].map((g) => `${g.qty} × ${typeName(refs, g.type_id)}`).join(', ')}` : '';
          return h('span', { class: 'pill' }, `${i.quantity} × ${wantName(refs, i)}`, given ? h('span', { class: 'muted' }, given) : null);
        })),
        loan.notes ? [h('dt', {}, 'Notes'), h('dd', {}, loan.notes)] : null,
        loan.decided_by ? [h('dt', {}, 'Decided by'), h('dd', {}, loan.decided_by)] : null),
      h('div', { class: 'row no-print', style: 'margin-top:0.8rem' },
        h('span', { class: 'muted small' }, 'Organiser status link:'),
        h('a', { href: `/status/${loan.token}`, target: '_blank', class: 'small' }, 'open'),
        h('button', { class: 'small', onclick: () => copyText(statusLink) }, 'Copy'),
        loan.status === 'pending' && hasRole('av') ? h('button', { class: 'small', onclick: () => editLoanDialog(loan, refs, reload) }, 'Edit dates / items') : null)),

    d.competing_pending.length ? h('div', { class: 'banner info' }, 'Other pending requests want the same equipment around these dates: ',
      d.competing_pending.map((c, k) => [k ? ', ' : '', h('a', { href: `/admin/loans/${c.id}`, 'data-link': true }, `#${c.id} ${c.event_name || c.organiser_name}`)]),
      h('p', {}, 'Approving this one first reserves the equipment for it.')) : null,

    d.allocation_problems.length ? h('div', { class: 'banner bad' }, 'Schedule changed since approval: some rooms are now short.',
      h('ul', {}, d.allocation_problems.map((p) => h('li', {}, `${roomName(refs, p.room_id)}: over by ${p.over} × ${nodeName(refs, p)}`)))) : null,

    d.evaluation ? renderEvaluation(d.evaluation, refs, ctx) : null,
    editor ? editor.el : null,
    loan.allocations.length && loan.status !== 'pending' ? pickList(loan, refs) : null,

    d.agreed_overrides.length ? h('div', { class: 'card' }, h('h2', { style: 'margin-top:0' }, 'Agreements recorded for this loan'),
      d.agreed_overrides.map((o) => h('div', { class: 'row ask' },
        h('span', {}, `${refs.events[o.event_id] || 'Event'} · ${fmtDT(o.occurrence_start)} · ${o.type_id != null || o.kind_id != null ? `${wantName(refs, o)} reduced to ${o.quantity}` : 'cancelled'}`),
        h('span', { class: 'spacer' }),
        h('button', { class: 'small', onclick: busy(null, async () => { await DEL(`/api/overrides/${o.id}`); reload(); }) }, 'Undo'))),
      h('p', { class: 'muted small' }, 'These are released automatically if the loan is declined, cancelled or returned.')) : null,

    hasRole('av') ? h('div', { class: 'card no-print' },
      h('h3', {}, 'Organiser details (correct mistakes here)'),
      h('div', { class: 'grid' }, field('Organiser name', orgName), field('Email', orgEmail), field('Phone', orgPhone)),
      field('Message to organiser', message),
      field('Private notes', notes, { hint: 'Don\'t record health, safeguarding or other sensitive details here — use your safeguarding system instead.' }),
      saveBtn) : needsRoleNote('av'),
    h('div', { class: 'row no-print' }, actions),
  );
}

function editLoanDialog(loan, refs, reload) {
  const catalog = refsCatalog(refs);
  const pickup = h('input', { type: 'datetime-local', value: loan.pickup_at.slice(0, 16) });
  const ret = h('input', { type: 'datetime-local', value: loan.return_at.slice(0, 16) });
  const items = itemsEditor(catalog, loan.items);
  const save = h('button', { class: 'primary' }, 'Save');
  const dlg = h('dialog', {},
    h('h2', { style: 'margin-top:0' }, 'Edit request'),
    h('div', { class: 'grid' }, field('Pick up', pickup), field('Return', ret)),
    items.el,
    h('div', { class: 'row', style: 'margin-top:1rem' }, save, h('button', { onclick: () => dlg.close() }, 'Cancel')));
  save.addEventListener('click', busy(save, async () => {
    await PATCH(`/api/loans/${loan.id}`, { pickup_at: pickup.value, return_at: ret.value, items: items.get() });
    dlg.close();
    reload();
  }));
  dlg.addEventListener('close', () => dlg.remove());
  document.body.append(dlg);
  dlg.showModal();
}

async function pageCheck() {
  const [kinds, equipment] = await Promise.all([GET('/api/kinds'), GET('/api/equipment')]);
  const catalog = { kinds, models: equipment.filter((e) => e.total > 0) };
  const now = new Date();
  now.setMinutes(0, 0, 0);
  const pickup = h('input', { type: 'datetime-local', value: localInput(new Date(now.getTime() + 86400000)) });
  const ret = h('input', { type: 'datetime-local', value: localInput(new Date(now.getTime() + 2 * 86400000)) });
  const items = itemsEditor(catalog);
  const out = h('div');
  const btn = h('button', { class: 'primary' }, 'Check');
  btn.addEventListener('click', busy(btn, async () => {
    const r = await POST('/api/check', { pickup_at: pickup.value, return_at: ret.value, items: items.get() });
    out.replaceChildren(...renderEvaluation(r.evaluation, r.refs, {}).flat().filter(Boolean));
  }));
  render(
    h('h1', {}, 'Quick availability check'),
    h('p', { class: 'muted' }, 'Answer "can we lend X on these dates?" without creating a request.'),
    h('div', { class: 'card' }, h('div', { class: 'grid' }, field('Pick up', pickup), field('Return', ret)), items.el,
      h('div', { style: 'margin-top:1rem' }, btn)),
    out,
  );
}

async function pageSchedule() {
  const params = new URLSearchParams(location.search);
  const from = params.get('from') || isoDate(new Date());
  const days = params.get('days') || '14';
  const d = await GET(`/api/schedule?from=${from}&days=${days}`);
  const { refs } = d;
  const fromIn = h('input', { type: 'date', value: from });
  const daysIn = h('select', {}, [7, 14, 28, 60].map((n) => h('option', { value: n }, `${n} days`)));
  daysIn.value = days;
  const go = () => navigate(`/admin/schedule?from=${fromIn.value}&days=${daysIn.value}`);
  fromIn.addEventListener('change', go);
  daysIn.addEventListener('change', go);

  const byDay = groupBy(d.occurrences, (o) => o.start.slice(0, 10));
  const reload = () => pageSchedule();
  render(
    h('div', { class: 'row' }, h('h1', {}, 'Church schedule'), h('span', { class: 'spacer' }),
      h('a', { class: 'btn', href: `/admin/calendar?view=agenda&date=${from}`, 'data-link': true }, 'Calendar view')),
    h('p', { class: 'muted' }, 'Church events and approved room bookings, with the equipment each needs.'),
    h('div', { class: 'row card' }, field('From', fromIn), field('Show', daysIn)),
    d.loans.length ? h('div', { class: 'card' }, h('h2', { style: 'margin-top:0' }, 'Loans in this period'),
      d.loans.map((l) => h('div', { class: 'row' }, statusBadge(l.status),
        h('a', { href: `/admin/loans/${l.id}`, 'data-link': true }, l.event_name || l.organiser_name),
        h('span', { class: 'muted small' }, `${fmtDT(l.pickup_at)} → ${fmtDT(l.return_at)}`)))) : null,
    d.occurrences.length === 0 ? h('p', { class: 'muted' }, 'No church events in this period.') :
      h('div', { class: 'card' }, [...byDay].map(([day, occs]) => [
        h('div', { class: 'day' }, fmtDate(day + 'T00:00:00')),
        occs.map((o) => {
          const group = o.group_id ? refs.groups[o.group_id] : null;
          const cancelOv = o.overrides.find((x) => x.type_id === null && x.kind_id === null);
          const toggle = h('button', { class: 'small' }, o.cancelled ? 'Restore' : 'Cancel this date');
          toggle.addEventListener('click', busy(toggle, async () => {
            if (o.cancelled) await DEL(`/api/overrides/${cancelOv.id}`);
            else {
              const note = prompt('Reason (optional), e.g. "School holidays"');
              if (note === null) return;
              await POST('/api/overrides', { event_id: o.event_id, occurrence_start: o.start, type_id: null, note });
            }
            reload();
          }));
          return h('div', { class: 'occ' + (o.cancelled ? ' cancelled' : '') },
            h('div', { class: 'time' }, `${fmtTime(o.start)}–${fmtTime(o.end)}`),
            h('div', { style: 'flex:1;min-width:220px' },
              h('div', {}, h('strong', {}, o.title), ` · ${roomName(refs, o.room_id)}`, group ? h('span', { class: 'muted' }, ` · ${group.name}`) : null,
                d.booked_events[o.event_id] ? ' ' : null,
                d.booked_events[o.event_id] ? h('a', { class: 'pill', href: `/admin/bookings/${d.booked_events[o.event_id]}`, 'data-link': true }, 'booking') : null,
                o.cancelled ? h('span', { class: 'badge cancelled', style: 'margin-left:0.4rem' }, 'cancelled') : null),
              h('div', {}, o.needs.map((n) => {
                const u = o.usual_needs.find((x) => wantKey(x) === wantKey(n));
                const usual = u ? u.quantity : undefined;
                const changed = usual !== n.quantity;
                return h('span', { class: 'pill' + (changed ? ' changed' : '') }, `${n.quantity} × ${wantName(refs, n)}`, changed ? ` (usually ${usual ?? 0})` : '');
              })),
              o.overrides.filter((x) => x.type_id !== null || x.kind_id !== null).map((x) => h('div', { class: 'small muted row' },
                `${wantName(refs, x)} → ${x.quantity}${x.note ? ` · ${x.note}` : ''}`,
                hasRole('av') ? h('button', { class: 'small', onclick: busy(null, async () => { await DEL(`/api/overrides/${x.id}`); reload(); }) }, 'Undo') : null))),
            toggle);
        })])),
  );
}

async function pageStock() {
  const [rooms, kinds, equipment, stock] = await Promise.all([GET('/api/rooms'), GET('/api/kinds'), GET('/api/equipment'), GET('/api/stock')]);
  if (!rooms.length || !equipment.length) {
    return render(h('h1', {}, 'Stock'), h('div', { class: 'banner info' }, 'Add some ',
      h('a', { href: '/admin/rooms', 'data-link': true }, 'rooms'), ' and ',
      h('a', { href: '/admin/equipment', 'data-link': true }, 'equipment'), ' first.'));
  }
  const q = new Map(stock.map((s) => [`${s.room_id}:${s.type_id}`, s.quantity]));
  // Kinds above each model, for the per-kind subtotal rows.
  const parent = new Map(kinds.map((k) => [k.id, k.parent_id]));
  const ancestors = (kindId) => {
    const out = [];
    for (let k = kindId; k != null && parent.has(k) && !out.includes(k); k = parent.get(k)) out.push(k);
    return out;
  };
  const above = new Map(equipment.map((t) => [t.id, ancestors(t.kind_id)]));
  const cells = []; // { room (null = total), kind | type, td }
  const refresh = () => {
    for (const c of cells) {
      const models = c.type != null ? [c.type] : equipment.filter((t) => above.get(t.id).includes(c.kind)).map((t) => t.id);
      const rs = c.room != null ? [c.room] : rooms.map((r) => r.id);
      const sum = models.reduce((s, t) => s + rs.reduce((a, r) => a + (q.get(`${r}:${t}`) || 0), 0), 0);
      c.td.textContent = sum;
    }
  };
  const body = treeRows(kinds, equipment).map((r) => {
    const indented = `padding-left:${0.6 + r.depth * 1.2}rem`;
    if (r.kind) {
      const k = r.kind;
      const tds = [...rooms.map((room) => ({ room: room.id })), { room: null }].map((c) => {
        const td = h('td', { class: 'num' });
        cells.push({ ...c, kind: k.id, td });
        return td;
      });
      return h('tr', { class: 'cat' }, h('td', { style: indented }, k.name, k.requestable ? h('span', { class: 'muted small' }, ' (any)') : null), tds);
    }
    const t = r.model;
    const totalCell = h('td', { class: 'num' });
    cells.push({ room: null, type: t.id, td: totalCell });
    return h('tr', {},
      h('th', { style: indented }, t.name, t.lendable ? null : h('div', { class: 'muted small' }, 'not lendable')),
      rooms.map((room) => {
        const input = h('input', { type: 'number', min: 0, value: q.get(`${room.id}:${t.id}`) || 0, 'aria-label': `${t.name} in ${room.name}`, disabled: !hasRole('av') });
        input.addEventListener('change', async () => {
          try {
            const quantity = Math.max(0, parseInt(input.value || '0', 10));
            await PUT('/api/stock', { room_id: room.id, type_id: t.id, quantity });
            q.set(`${room.id}:${t.id}`, quantity);
            refresh();
            toast('Saved');
          } catch (e) { toast(e.message, true); }
        });
        return h('td', { class: 'num' }, input);
      }),
      totalCell);
  });
  refresh();
  render(
    h('h1', {}, 'Stock by room'),
    h('p', { class: 'muted' }, 'Where each model normally lives. Kind rows show subtotals. Changes save automatically.'),
    hasRole('av') ? null : needsRoleNote('av'),
    h('div', { class: 'card table-wrap' }, h('table', { class: 'stock-matrix' },
      h('thead', {}, h('tr', {}, h('th', {}, 'Equipment'), rooms.map((r) => h('th', { class: 'num' }, r.name)), h('th', { class: 'num' }, 'Total'))),
      h('tbody', {}, body))),
  );
}

/**
 * An inline add/edit form for one entity, shown in `editor`. Fields:
 * { key, label, type: text|number|textarea|checkbox|select, options(item) → [[value, label, disabled?]] }.
 * Select values are ids: '' becomes null, anything else a number.
 */
function crudEditor(editor, { fields, endpoint, rowLabel }) {
  return (item) => {
    const isNew = !item.id;
    const inputs = {};
    const els = fields.map((f) => {
      let input;
      if (f.type === 'checkbox') {
        input = h('input', { type: 'checkbox', checked: item[f.key] });
        inputs[f.key] = input;
        return h('div', { class: 'field' }, h('label', { class: 'check' }, input, f.label));
      }
      if (f.type === 'select') {
        input = h('select', {}, f.options(item).map(([v, l, disabled]) => h('option', { value: v, disabled }, l)));
        input.value = item[f.key] ?? '';
      } else {
        input = f.type === 'textarea' ? h('textarea') : h('input', { type: f.type || 'text', list: f.list || null });
        input.value = item[f.key] ?? '';
      }
      inputs[f.key] = input;
      return field(f.label, input, { required: f.required, hint: f.hint });
    });
    const save = h('button', { class: 'primary', type: 'submit' }, isNew ? 'Add' : 'Save');
    const form = h('form', { class: 'card' }, h('h2', { style: 'margin-top:0' }, isNew ? `Add ${rowLabel}` : `Edit ${rowLabel}`),
      h('div', { class: 'grid' }, els),
      h('div', { class: 'row' }, save, h('button', { type: 'button', onclick: () => editor.replaceChildren() }, 'Cancel'),
        isNew ? null : h('span', { class: 'spacer' }),
        isNew ? null : h('button', { type: 'button', class: 'danger', onclick: busy(null, async () => {
          if (!confirm(`Delete this ${rowLabel}?`)) return;
          await DEL(`${endpoint}/${item.id}`);
          toast('Deleted');
          route();
        }) }, 'Delete')));
    form.addEventListener('submit', busy(save, async () => {
      const body = { ...item };
      for (const f of fields) {
        const v = f.type === 'checkbox' ? inputs[f.key].checked : inputs[f.key].value;
        body[f.key] = f.type === 'number' || f.type === 'select' ? (v === '' ? null : Number(v)) : v;
      }
      if (isNew) await POST(endpoint, body); else await PUT(`${endpoint}/${item.id}`, body);
      toast('Saved');
      route();
    }));
    editor.replaceChildren(form);
    form.scrollIntoView({ behavior: 'smooth' });
    form.querySelector('input,textarea').focus();
  };
}

/** Generic list + inline editor page for simple entities. */
function simpleCrud({ title, intro, items, columns, fields, endpoint, blank, rowLabel, canEdit = true, editRole }) {
  const editor = h('div');
  const openEditor = crudEditor(editor, { fields, endpoint, rowLabel });
  render(
    h('div', { class: 'row' }, h('h1', {}, title), h('span', { class: 'spacer' }),
      canEdit ? h('button', { class: 'primary', onclick: () => openEditor({ ...blank }) }, `+ Add ${rowLabel}`) : null),
    intro ? h('p', { class: 'muted' }, intro) : null,
    canEdit ? null : needsRoleNote(editRole),
    editor,
    items.length === 0 ? h('p', { class: 'muted' }, 'None yet.') :
      h('div', { class: 'card table-wrap' }, h('table', {},
        h('thead', {}, h('tr', {}, columns.map((c) => h('th', { class: c.num ? 'num' : '' }, c.label)))),
        h('tbody', {}, items.map((it) => h('tr', { class: canEdit ? 'clickable' : '', onclick: canEdit ? () => openEditor(it) : null },
          columns.map((c) => h('td', { class: c.num ? 'num' : '' }, c.render ? c.render(it) : it[c.key]))))))),
  );
}

async function pageRooms() {
  simpleCrud({
    title: 'Rooms', rowLabel: 'room', endpoint: '/api/rooms', items: await GET('/api/rooms'),
    intro: 'Rooms people can book, and storage areas where equipment lives.',
    blank: { name: '', notes: '', bookable: true, capacity: null, public_notes: '' },
    columns: [
      { label: 'Name', key: 'name' },
      { label: 'Bookable', render: (r) => (r.bookable ? 'Yes' : 'No') },
      { label: 'Capacity', key: 'capacity', num: true },
      { label: 'Staff notes', key: 'notes' }],
    fields: [
      { key: 'name', label: 'Name', required: true },
      { key: 'capacity', label: 'Capacity (people)', type: 'number' },
      { key: 'public_notes', label: 'Description for people booking', type: 'textarea', hint: 'e.g. "Kitchen next door, piano, seats 80"' },
      { key: 'notes', label: 'Staff notes', type: 'textarea' },
      { key: 'bookable', label: 'Can be booked online (untick for store rooms and offices)', type: 'checkbox' }],
  });
}

async function pageEquipment() {
  const [kinds, models] = await Promise.all([GET('/api/kinds'), GET('/api/equipment')]);
  const canEdit = hasRole('av');
  const editor = h('div');
  const rows = treeRows(kinds, models);
  const kindById = new Map(kinds.map((k) => [k.id, k]));
  // A kind can't move under itself or its own sub-kinds.
  const isUnder = (kindId, ancestorId) => {
    for (let k = kindId, n = 0; k != null && n < 50; k = kindById.get(k)?.parent_id, n++) if (k === ancestorId) return true;
    return false;
  };
  const kindOptions = (none, exclude) => [['', none],
    ...rows.filter((r) => r.kind).map((r) => [r.kind.id, indent(r.depth) + r.kind.name, exclude != null && isUnder(r.kind.id, exclude)])];
  const editKind = crudEditor(editor, {
    endpoint: '/api/kinds', rowLabel: 'kind',
    fields: [
      { key: 'name', label: 'Name', required: true, hint: 'e.g. "Wireless vocal mic". Names are unique across the whole tree.' },
      { key: 'parent_id', label: 'Inside', type: 'select', options: (k) => kindOptions('— top level —', k.id || null) },
      { key: 'public_notes', label: 'Notes for people asking (public)', type: 'textarea', hint: 'e.g. "Dynamic, with clip". Shown on public pages.' },
      { key: 'notes', label: 'Staff notes', type: 'textarea', hint: 'Only staff see this.' },
      { key: 'requestable', label: 'People can ask for "any" of these (untick for headings like Cables, where models aren\'t interchangeable)', type: 'checkbox' }],
  });
  const editModel = crudEditor(editor, {
    endpoint: '/api/equipment', rowLabel: 'model',
    fields: [
      { key: 'name', label: 'Name', required: true, hint: 'e.g. "Shure SM58 vocal mic"' },
      { key: 'kind_id', label: 'Kind', type: 'select', options: () => kindOptions('— none —') },
      { key: 'public_notes', label: 'Description for people asking (public)', type: 'textarea', hint: 'Shown on public pages. Leave blank to show nothing.' },
      { key: 'notes', label: 'Staff notes', type: 'textarea', hint: 'Only staff see this.' },
      { key: 'lendable', label: 'Can be lent out (untick for installed equipment)', type: 'checkbox' }],
  });
  const newKind = (parent_id = null) => editKind({ name: '', parent_id, requestable: true, sort_order: 0, notes: '', public_notes: '' });
  const newModel = (kind_id = null) => editModel({ name: '', kind_id, notes: '', public_notes: '', lendable: true });

  // Units owned below each kind.
  const totals = new Map();
  for (const m of models) {
    for (let k = m.kind_id, n = 0; k != null && kindById.has(k) && n < 50; k = kindById.get(k).parent_id, n++) {
      totals.set(k, (totals.get(k) || 0) + m.total);
    }
  }
  const stop = (fn) => (e) => { e.stopPropagation(); fn(); };
  render(
    h('div', { class: 'row' }, h('h1', {}, 'Equipment'), h('span', { class: 'spacer' }),
      canEdit ? h('button', { onclick: () => newKind() }, '+ Add kind') : null,
      canEdit ? h('button', { class: 'primary', onclick: () => newModel() }, '+ Add model') : null),
    h('p', { class: 'muted' }, 'Models are what you own (set how many are in each room on the Stock page). ',
      'Kinds group interchangeable models, so people can ask for "any wireless vocal mic" and the AV team picks which. ',
      'Kinds can sit inside other kinds, e.g. Microphones › Vocal mic › Wireless vocal mic.'),
    canEdit ? null : needsRoleNote('av'),
    editor,
    rows.length === 0 ? h('p', { class: 'muted' }, 'None yet.') :
      h('div', { class: 'card table-wrap' }, h('table', { class: 'tree-table' },
        h('thead', {}, h('tr', {}, h('th', {}, 'Name'), h('th', {}, ''), h('th', { class: 'num' }, 'Total owned'), canEdit ? h('th', {}, '') : null)),
        h('tbody', {}, rows.map((r) => {
          const indented = `padding-left:${0.6 + r.depth * 1.4}rem`;
          if (r.kind) {
            const k = r.kind;
            return h('tr', { class: 'kind' + (canEdit ? ' clickable' : ''), onclick: canEdit ? () => editKind(k) : null },
              h('td', { style: indented }, h('strong', {}, k.name), k.notes ? h('div', { class: 'muted small' }, k.notes) : null),
              h('td', { class: 'small' }, k.requestable ? 'Kind · can ask for any' : h('span', { class: 'muted' }, 'Heading')),
              h('td', { class: 'num' }, totals.get(k.id) || 0),
              canEdit ? h('td', { class: 'nowrap' },
                h('button', { class: 'small', onclick: stop(() => newKind(k.id)) }, '+ Kind'), ' ',
                h('button', { class: 'small', onclick: stop(() => newModel(k.id)) }, '+ Model')) : null);
          }
          const m = r.model;
          return h('tr', { class: canEdit ? 'clickable' : '', onclick: canEdit ? () => editModel(m) : null },
            h('td', { style: indented }, m.name, m.notes ? h('div', { class: 'muted small' }, m.notes) : null),
            h('td', { class: 'small muted' }, m.lendable ? 'Model' : 'Model · not lendable'),
            h('td', { class: 'num' }, m.total),
            canEdit ? h('td', {}) : null);
        })))),
  );
}

async function pageGroups() {
  simpleCrud({
    title: 'Regular groups', rowLabel: 'group', endpoint: '/api/groups', items: await GET('/api/groups'),
    intro: 'Groups that use the church regularly, and who to contact if they need to make do with less.',
    blank: { name: '', contact_name: '', contact_phone: '', contact_email: '', notes: '', whatsapp_ok: false, source: '' },
    columns: [
      { label: 'Group', key: 'name' }, { label: 'Point of contact', key: 'contact_name' },
      { label: 'Phone', key: 'contact_phone' }, { label: 'Email', key: 'contact_email' },
      { label: 'WhatsApp OK', render: (g) => (g.whatsapp_ok ? 'Yes' : '—') }],
    fields: [
      { key: 'name', label: 'Group name', required: true },
      { key: 'contact_name', label: 'Point of contact' },
      { key: 'contact_phone', label: 'Phone', type: 'tel' },
      { key: 'contact_email', label: 'Email', type: 'email' },
      { key: 'whatsapp_ok', label: 'OK to WhatsApp this contact (only tick with their agreement)', type: 'checkbox' },
      { key: 'source', label: 'Where this contact came from', hint: 'e.g. "Given by group leader, Jan 2026". Auto-filled for contacts created from a booking.' },
      { key: 'notes', label: 'Notes', type: 'textarea', hint: 'Please don\'t record health, safeguarding or other sensitive details here.' }],
  });
}

async function pageEvents() {
  const [events, rooms, groups, kinds, equipment] = await Promise.all(
    [GET('/api/events'), GET('/api/rooms'), GET('/api/groups'), GET('/api/kinds'), GET('/api/equipment')]);
  const rName = Object.fromEntries(rooms.map((r) => [r.id, r.name]));
  const gName = Object.fromEntries(groups.map((g) => [g.id, g.name]));
  const names = { types: Object.fromEntries(equipment.map((t) => [t.id, t])), kinds: Object.fromEntries(kinds.map((k) => [k.id, k])) };
  const editor = h('div');

  const openEditor = (ev) => {
    const isNew = !ev.id;
    const title = h('input', { value: ev.title });
    const room = h('select', {}, rooms.map((r) => h('option', { value: r.id }, r.name)));
    if (ev.room_id) room.value = ev.room_id;
    const group = h('select', {}, h('option', { value: '' }, '— none (one-off / no regular group) —'), groups.map((g) => h('option', { value: g.id }, g.name)));
    group.value = ev.group_id ?? '';
    const date = h('input', { type: 'date', value: ev.start_date });
    const time = h('input', { type: 'time', value: ev.start_time });
    const endTime = h('input', { type: 'time' });
    const durDays = h('input', { type: 'number', min: 0, max: 6, value: 0, style: 'max-width:5rem' });
    // Convert duration to an end time (+ days) for easier editing.
    const setEnd = () => {
      const [hh, mm] = (time.value || '00:00').split(':').map(Number);
      const endMin = hh * 60 + mm + (ev.duration_minutes || 120);
      durDays.value = Math.floor(endMin / 1440);
      endTime.value = `${pad(Math.floor((endMin % 1440) / 60))}:${pad(endMin % 60)}`;
    };
    setEnd();
    const rec = h('select', {}, h('option', { value: 'none' }, 'Once'), h('option', { value: 'weekly' }, 'Weekly'), h('option', { value: 'monthly' }, 'Monthly (nth weekday)'));
    rec.value = ev.recurrence;
    const interval = h('select', {}, [1, 2, 3, 4].map((n) => h('option', { value: n }, n === 1 ? 'every week' : `every ${n} weeks`)));
    interval.value = ev.interval_weeks;
    const nth = h('select', {}, [[1, '1st'], [2, '2nd'], [3, '3rd'], [4, '4th'], [5, '5th'], [-1, 'last']].map(([v, l]) => h('option', { value: v }, `${l} of the month`)));
    nth.value = ev.nth;
    const until = h('input', { type: 'date', value: ev.until || '' });
    const isPrivate = h('input', { type: 'checkbox', checked: !!ev.is_private });
    const notes = h('textarea');
    notes.value = ev.notes || '';
    const needs = itemsEditor({ kinds, models: equipment }, ev.needs.length ? ev.needs : []);
    const recFields = h('div', { class: 'grid' });
    const updateRec = () => {
      recFields.replaceChildren(...[
        rec.value === 'weekly' ? field('Repeat', interval) : null,
        rec.value === 'monthly' ? field('Which', nth, { hint: 'Weekday is taken from the first date' }) : null,
        rec.value !== 'none' ? field('Until (optional)', until) : null].filter(Boolean));
    };
    rec.addEventListener('change', updateRec);
    updateRec();
    const save = h('button', { class: 'primary', type: 'submit' }, isNew ? 'Add event' : 'Save');
    const form = h('form', { class: 'card' },
      h('h2', { style: 'margin-top:0' }, isNew ? 'Add church event' : 'Edit church event'),
      ev.booking_id ? h('div', { class: 'banner info' }, 'This event comes from ',
        h('a', { href: `/admin/bookings/${ev.booking_id}`, 'data-link': true }, `room booking #${ev.booking_id}`),
        h('p', {}, 'Changes here update the live booking. To remove it, cancel the booking.')) : null,
      h('div', { class: 'grid' },
        field('Title', title, { required: true }),
        field('Room', room, { required: true }),
        field('Regular group', group)),
      h('div', { class: 'grid' },
        field(rec.value === 'none' ? 'Date' : 'First date', date, { required: true }),
        field('Start', time, { required: true }),
        field('End', endTime, { required: true }),
        field('Ends days later', durDays, { hint: 'For overnight events' })),
      h('div', { class: 'grid' }, field('Repeats', rec)),
      recFields,
      h('h3', {}, 'Minimum equipment that must stay in the room'),
      h('p', { class: 'muted small' }, 'Only equipment from this room counts for this event. Choose a kind marked "(any)" when any model will do, so the AV team can lend whichever is spare.'),
      needs.el,
      h('label', { class: 'check', style: 'margin-top:1rem' }, isPrivate,
        'Private: show as “Booked” on public pages (for youth, prayer and other sensitive activities)'),
      h('div', { class: 'field', style: 'margin-top:1rem' }, h('label', {}, 'Notes'), notes,
        h('div', { class: 'muted small' }, 'Please don\'t record health, safeguarding or other sensitive details here.')),
      h('div', { class: 'row' }, save, h('button', { type: 'button', onclick: () => editor.replaceChildren() }, 'Cancel'),
        isNew || ev.booking_id ? null : h('span', { class: 'spacer' }),
        isNew || ev.booking_id ? null : h('button', { type: 'button', class: 'danger', onclick: busy(null, async () => {
          if (!confirm('Delete this event and all its occurrences?')) return;
          await DEL(`/api/events/${ev.id}`);
          route();
        }) }, 'Delete')));
    form.addEventListener('submit', busy(save, async () => {
      if (!time.value || !endTime.value) throw new Error('Start and end times are required');
      const [sh, sm] = time.value.split(':').map(Number);
      const [eh, em] = endTime.value.split(':').map(Number);
      const duration = (+durDays.value || 0) * 1440 + (eh * 60 + em) - (sh * 60 + sm);
      if (!(duration > 0)) throw new Error('End must be after start');
      const body = {
        title: title.value, room_id: +room.value, group_id: group.value ? +group.value : null,
        start_date: date.value, start_time: time.value, duration_minutes: duration,
        recurrence: rec.value, interval_weeks: +interval.value, nth: +nth.value,
        until: rec.value === 'none' ? null : until.value || null, notes: notes.value, is_private: isPrivate.checked, needs: needs.get(),
      };
      const res = isNew ? await POST('/api/events', body) : await PUT(`/api/events/${ev.id}`, body);
      toast('Saved');
      if (!res.clashes.length) return route();
      // Saved, but the room is double-booked on some dates: make sure staff see it.
      editor.replaceChildren(h('div', { class: 'banner warn' },
        `Saved, but "${body.title}" overlaps other things in ${rName[body.room_id]} on ${res.clashes.length} date${res.clashes.length > 1 ? 's' : ''}:`,
        h('ul', {}, res.clashes.slice(0, 10).map((c) => h('li', {}, fmtRange(c.start, c.end), ': ', c.with.map((w) => w.title).join(', ')))),
        res.clashes.length > 10 ? h('p', {}, `…and ${res.clashes.length - 10} more.`) : null,
        h('p', {}, 'If that is not intended, change the time or room, or cancel the clashing dates on the Schedule page.'),
        h('button', { onclick: () => route() }, 'OK')));
      editor.scrollIntoView({ behavior: 'smooth' });
    }));
    editor.replaceChildren(form);
    form.scrollIntoView({ behavior: 'smooth' });
  };

  if (!rooms.length) {
    return render(h('h1', {}, 'Church events'), h('div', { class: 'banner info' }, 'Add ', h('a', { href: '/admin/rooms', 'data-link': true }, 'rooms'), ' first.'));
  }
  const blank = { title: '', room_id: rooms[0].id, group_id: null, start_date: isoDate(new Date()), start_time: '10:00', duration_minutes: 120, recurrence: 'weekly', interval_weeks: 1, nth: 1, until: null, notes: '', needs: [] };
  const byRoom = groupBy(events, (e) => e.room_id);
  render(
    h('div', { class: 'row' }, h('h1', {}, 'Church events'), h('span', { class: 'spacer' }),
      h('button', { class: 'primary', onclick: () => openEditor({ ...blank }) }, '+ Add event')),
    h('p', { class: 'muted' }, 'Regular and one-off events at church, and the minimum equipment each needs to stay in its room.'),
    editor,
    events.length === 0 ? h('p', { class: 'muted' }, 'No events yet.') :
      [...byRoom].map(([roomId, evs]) => h('div', { class: 'card table-wrap' },
        h('h2', { style: 'margin-top:0' }, rName[roomId]),
        h('table', {}, h('tbody', {}, evs.map((e) => h('tr', { class: 'clickable', onclick: () => openEditor(e) },
          h('td', {}, h('strong', {}, e.title), e.booking_id ? [' ', h('span', { class: 'pill' }, 'booking')] : null,
            h('div', { class: 'muted small' }, e.group_id ? gName[e.group_id] : 'No regular group')),
          h('td', {}, e.description),
          h('td', {}, e.needs.map((n) => h('span', { class: 'pill' }, `${n.quantity} × ${wantName(names, n)}`))))))))),
  );
}

async function pageSettings() {
  const s = await GET('/api/settings');
  const isAdmin = hasRole('admin');
  const name = h('input', { value: s.church_name, disabled: !isAdmin });
  const buffer = h('input', { type: 'number', min: 0, max: 336, value: s.buffer_hours, disabled: !isAdmin });
  const browserZone = Intl.DateTimeFormat().resolvedOptions().timeZone || '';
  const zones = typeof Intl.supportedValuesOf === 'function' ? Intl.supportedValuesOf('timeZone') : [];
  const zoneList = h('datalist', { id: 'time-zones' }, zones.map((z) => h('option', { value: z })));
  const zone = h('input', { value: s.time_zone, list: 'time-zones', placeholder: "The server's time zone", disabled: !isAdmin, autocomplete: 'off' });
  const useBrowserZone = browserZone && browserZone !== s.time_zone && isAdmin
    ? h('button', { type: 'button', class: 'small', onclick: () => { zone.value = browserZone; } }, `Use ${browserZone}`)
    : null;
  const save = h('button', { class: 'primary', type: 'submit' }, 'Save');
  const privacyContact = h('input', { value: s.privacy_contact || '', disabled: !isAdmin, placeholder: 'privacy@your-church.example.org' });
  const country = h('input', { value: s.establishment_country || '', disabled: !isAdmin, placeholder: 'e.g. GB' });
  const retention = h('input', { type: 'number', min: 0, max: 120, value: s.retention_months ?? 24, disabled: !isAdmin });
  const form = h('form', { class: 'card' },
    h('h2', {}, 'Church'),
    field('Church name', name),
    field('Time zone', zone, { hint: h('span', {}, 'All dates and times are in this zone, e.g. Europe/London. ', useBrowserZone) }),
    zoneList,
    field('Equipment turnaround buffer (hours)', buffer, { hint: 'How long after a loan is due back before the equipment counts as available again (checking, setting back up).' }),
    h('h2', {}, 'Privacy'),
    field('Privacy contact', privacyContact, { hint: 'Shown in the privacy notice for questions and rights requests.' }),
    field('Country your church is based in', country),
    field('Remove organiser details after (months)', retention, { hint: 'Finished loans/bookings older than this are anonymised by “Run retention” below. 0 = never automatically.' }),
    h('p', { class: 'muted small' }, 'Your public ', h('a', { href: '/privacy', 'data-link': true }, 'privacy notice'), ' uses these details.'),
    isAdmin ? save : needsRoleNote('admin'));
  form.addEventListener('submit', busy(save, async () => {
    await PUT('/api/settings', {
      church_name: name.value, buffer_hours: +buffer.value, time_zone: zone.value.trim(),
      privacy_contact: privacyContact.value, establishment_country: country.value, retention_months: +retention.value,
    });
    await loadInfo();
    toast('Saved');
  }));

  const links = [['Book a room', '/book'], ['Room availability', '/rooms'], ['Borrow equipment', '/request']];
  const exportBtn = h('button', { type: 'button', class: 'btn' }, 'Download a copy');
  exportBtn.addEventListener('click', busy(exportBtn, async () => {
    let res = await fetch('/api/export', { credentials: 'same-origin' });
    if (res.status === 403) {
      await stepUpPrompt();
      res = await fetch('/api/export', { credentials: 'same-origin' });
    }
    if (!res.ok) throw new Error(`Download failed (${res.status})`);
    const a = h('a', { href: URL.createObjectURL(await res.blob()), download: 'roomlog.db' });
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 5000);
  }));
  const dataCard = isAdmin ? h('div', { class: 'card' }, h('h2', {}, 'Your data'),
    h('p', {}, "Download everything (rooms, equipment, bookings, loans and staff accounts) as one RoomLog database file. Keep it as a backup, or run it with your own copy of RoomLog. "
      + "This file contains everyone's details and password hashes: store it securely and never send it as a reply to one person's data request — use Privacy → Export for that. You will be asked to confirm your password first."),
    exportBtn) : null;
  render(
    h('h1', {}, 'Settings'),
    accountCard(),
    form,
    isAdmin ? whatsappCard() : null,
    isAdmin ? privacyCard() : null,
    dataCard,
    h('div', { class: 'card' }, h('h2', {}, 'Links for organisers'),
      links.map(([label, path]) => {
        const link = `${location.origin}${path}`;
        return h('div', { class: 'row', style: 'margin-bottom:0.4rem' }, h('strong', {}, label), h('a', { href: link, target: '_blank' }, link),
          h('button', { class: 'small', onclick: () => copyText(link) }, 'Copy'));
      })),
  );
}

/** Settings → Privacy tools (admins): find a person, export/erase, retention, requests, audit. */
function privacyCard() {
  const q = h('input', { placeholder: 'Name, email or phone (3+ characters)' });
  const results = h('div');
  const output = h('pre', { class: 'small', style: 'white-space:pre-wrap' });
  let found = []; // {kind, id, email, phone, box}
  const selector = () => {
    const sel = { loan_ids: [], booking_ids: [], group_ids: [], user_ids: [], email: '', phone: '' };
    const key = { loan: 'loan_ids', booking: 'booking_ids', group: 'group_ids', user: 'user_ids' };
    for (const f of found.filter((x) => x.box.checked)) {
      sel[key[f.kind]].push(f.id);
      if (!sel.email && f.email) sel.email = f.email;
      if (!sel.phone && f.phone) sel.phone = f.phone;
    }
    return sel;
  };
  const needSelection = () => {
    const sel = selector();
    if (!sel.loan_ids.length && !sel.booking_ids.length && !sel.group_ids.length && !sel.user_ids.length) {
      throw new Error('Tick at least one record first');
    }
    return sel;
  };
  const searchBtn = h('button', { type: 'button' }, 'Search');
  searchBtn.addEventListener('click', busy(searchBtn, async () => {
    const r = await GET(`/api/privacy/persons?q=${encodeURIComponent(q.value.trim())}`);
    found = [];
    const rows = [];
    const add = (kind, list, label) => {
      for (const it of list) {
        const box = h('input', { type: 'checkbox', checked: true });
        found.push({ kind, id: it.id, email: it.email, phone: it.phone, box });
        rows.push(h('label', { class: 'check' }, box, ` ${label} #${it.id}: ${it.name || ''} ${it.email || ''} ${it.phone || ''} (${it.status || ''} ${it.when || ''})`));
      }
    };
    add('loan', r.loans, 'Loan');
    add('booking', r.bookings, 'Booking');
    add('group', r.groups, 'Group');
    add('user', r.staff_accounts, 'Staff');
    results.replaceChildren(...(rows.length ? rows : [h('p', { class: 'muted' }, 'Nothing found.')]));
  }));
  const act = (label, fn, confirmMsg) => {
    const b = h('button', { type: 'button', class: 'small' }, label);
    b.addEventListener('click', busy(b, async () => {
      if (confirmMsg && !confirm(confirmMsg)) return;
      output.textContent = JSON.stringify(await fn(needSelection()), null, 2);
    }));
    return b;
  };
  const exportBtn = h('button', { type: 'button', class: 'small' }, 'Export (DSAR copy)');
  exportBtn.addEventListener('click', busy(exportBtn, async () => {
    const sel = needSelection();
    if (!sel.email && !sel.phone) throw new Error('Export needs a record with an email or phone to match on');
    const data = await GET(`/api/privacy/persons/export?email=${encodeURIComponent(sel.email)}&phone=${encodeURIComponent(sel.phone)}`);
    const a = h('a', { href: URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' })), download: 'person-export.json' });
    a.click();
    URL.revokeObjectURL(a.href);
    output.textContent = 'Export downloaded. Review and redact other people\'s data before sending it on.';
  }));
  const mode = h('select', {}, h('option', { value: 'anonymise' }, 'Anonymise (keep counts)'), h('option', { value: 'delete' }, 'Delete finished records'));
  const previewBtn = h('button', { type: 'button', class: 'small' }, 'Preview retention');
  previewBtn.addEventListener('click', busy(previewBtn, async () => {
    output.textContent = JSON.stringify(await POST('/api/privacy/retention/run', { dry_run: true }), null, 2);
  }));
  const runBtn = h('button', { type: 'button', class: 'small' }, 'Run retention');
  runBtn.addEventListener('click', busy(runBtn, async () => {
    if (!confirm('Apply the retention schedule now? Finished requests older than the retention period will have organiser details removed.')) return;
    output.textContent = JSON.stringify(await POST('/api/privacy/retention/run', { dry_run: false }), null, 2);
  }));
  const reqKind = h('select', {}, ['access', 'rectification', 'erasure', 'restriction', 'objection', 'portability', 'other'].map((k) => h('option', { value: k }, k)));
  const reqSubject = h('input', { placeholder: 'Who is it about? (short label)' });
  const reqList = h('div');
  const loadRequests = async () => {
    const list = await GET('/api/privacy/requests');
    reqList.replaceChildren(...(list.length ? list.map((r) => {
      const doneBtn = r.status === 'open' ? h('button', { class: 'small' }, 'Mark done') : null;
      if (doneBtn) doneBtn.addEventListener('click', busy(doneBtn, async () => { await PATCH(`/api/privacy/requests/${r.id}`, { status: 'done' }); loadRequests(); }));
      return h('div', { class: 'row' }, h('span', {}, `#${r.id} ${r.kind} — ${r.subject_label || '(no label)'} · ${r.status} · due ${r.due_at}`), doneBtn);
    }) : [h('p', { class: 'muted small' }, 'No rights requests logged.')]));
  };
  const addReq = h('button', { type: 'button', class: 'small' }, 'Log request');
  addReq.addEventListener('click', busy(addReq, async () => {
    await POST('/api/privacy/requests', { kind: reqKind.value, subject_label: reqSubject.value });
    reqSubject.value = '';
    loadRequests();
  }));
  loadRequests().catch(() => {});
  const auditBtn = h('button', { type: 'button', class: 'small' }, 'Show recent audit log');
  auditBtn.addEventListener('click', busy(auditBtn, async () => {
    const rows = await GET('/api/privacy/audit?limit=50');
    output.textContent = rows.map((r) => `${r.at} ${r.actor || '—'} ${r.action} ${r.object_type}#${r.object_id ?? ''} ${r.detail}`).join('\n') || 'No audit entries yet.';
  }));
  return h('div', { class: 'card' },
    h('h2', {}, 'Privacy: people, retention and audit'),
    h('p', { class: 'muted small' }, 'Find everything held about one person, export it, restrict it, or erase it. Erasure needs ticked records (never a name alone). Backups age out separately — see docs/privacy.'),
    h('div', { class: 'row' }, q, searchBtn),
    results,
    h('div', { class: 'row' }, exportBtn,
      act('Restrict', (sel) => POST('/api/privacy/persons/restrict', { ...sel, restricted: true })),
      act('Unrestrict', (sel) => POST('/api/privacy/persons/restrict', { ...sel, restricted: false })),
      mode,
      act('Erase selected person', (sel) => POST('/api/privacy/persons/erase', { ...sel, mode: mode.value }),
        'Erase/anonymise the ticked person\'s records? This cannot be undone.')),
    h('h3', {}, 'Retention'),
    h('div', { class: 'row' }, previewBtn, runBtn),
    h('h3', {}, 'Rights requests'),
    h('div', { class: 'row' }, reqKind, reqSubject, addReq),
    reqList,
    h('h3', {}, 'Audit'),
    auditBtn,
    output);
}

/** Settings → WhatsApp: link the number, choose what's sent, see what went out. */
function whatsappCard() {
  const card = h('div', { class: 'card' }, h('h2', {}, 'WhatsApp'), h('p', { class: 'muted' }, 'Loading…'));
  let timer;
  const load = async () => {
    clearTimeout(timer);
    const o = await GET('/api/whatsapp');
    card.replaceChildren(...whatsappCardBody(o, load).filter(Boolean));
    // While waiting for someone to scan the code, check back for it.
    const waiting = o.helper && o.helper.ok && !o.helper.logged_in;
    if (waiting) timer = setTimeout(() => { if (card.isConnected) load().catch(() => {}); }, 5000);
  };
  load().catch((e) => card.replaceChildren(h('h2', {}, 'WhatsApp'), h('div', { class: 'banner bad' }, e.message)));
  return card;
}

function whatsappCardBody(o, reload) {
  const title = h('h2', {}, 'WhatsApp');
  if (!o.available) {
    return [title, h('p', {}, 'RoomLog can send staff a WhatsApp message about each new request, so they can approve or decline it there, and keep organisers posted.'),
      h('p', { class: 'muted small' }, "This isn't set up on this server. It needs the WhatsApp helper running next to a self-hosted RoomLog: see whatsapp-helper/README.md. It isn't offered when one server hosts many churches.")];
  }
  const s = o.settings;
  const hp = o.helper || {};
  let status;
  if (!hp.ok) {
    status = h('div', { class: 'banner bad' }, `Can't reach the WhatsApp helper: ${hp.error || 'no answer'}`);
  } else if (hp.logged_in) {
    status = h('div', { class: 'banner ok' }, `Linked to +${hp.phone}, connected.`);
  } else if (hp.linked) {
    status = h('div', { class: 'banner warn' }, `Linked to +${hp.phone}, but not connected right now. It reconnects by itself; if this lasts, check the phone has internet.`);
  } else if (hp.waiting_for_scan) {
    status = h('div', { class: 'banner info' },
      h('p', {}, h('strong', {}, "Link RoomLog's WhatsApp number. "),
        'On the phone with that number, open WhatsApp → Settings → Linked devices → Link a device, and scan this code:'),
      h('img', { src: `/api/whatsapp/qr?t=${Date.now()}`, alt: 'Code to scan with WhatsApp', width: 240, height: 240, style: 'background:#fff;padding:8px;border-radius:6px' }),
      h('p', { class: 'small' }, 'The code changes every few seconds; this page keeps up.'));
  } else {
    status = h('div', { class: 'banner info' }, 'The helper is starting…');
  }

  const box = (checked) => h('input', { type: 'checkbox', checked });
  const f = {
    enabled: box(s.enabled), notify_bookings: box(s.notify_bookings), notify_loans: box(s.notify_loans),
    organiser_updates: box(s.organiser_updates),
    country_code: h('input', { value: s.country_code, inputmode: 'numeric', placeholder: '44', style: 'max-width:6rem' }),
    public_url: h('input', { value: s.public_url || location.origin, type: 'url' }),
  };
  const save = h('button', { class: 'primary', type: 'submit' }, 'Save');
  const form = h('form', {},
    h('label', { class: 'check' }, f.enabled, h('strong', {}, 'Send WhatsApp messages')),
    h('div', { style: 'margin-left:1.6rem' },
      h('label', { class: 'check' }, f.notify_bookings, 'New room booking requests, to staff with the "Room bookings" role'),
      h('label', { class: 'check' }, f.notify_loans, 'New equipment loan requests, to staff with the "AV & loans" role'),
      h('label', { class: 'check' }, f.organiser_updates, 'Offer organisers updates when their request is decided')),
    h('div', { class: 'grid', style: 'margin-top:0.7rem' },
      field('Country code', f.country_code, { hint: 'Used for numbers written without one, e.g. 44 turns 07700 900123 into +44 7700 900123' }),
      field("RoomLog's address", f.public_url, { hint: 'For links in messages' })),
    h('p', { class: 'muted small' }, 'Staff get messages once they add their number and tick "Message me" under Your account (or an admin does, under Users). ',
      'When a request can simply be approved they get a poll to approve or decline it; otherwise a link to decide here.'),
    save);
  form.addEventListener('submit', busy(save, async () => {
    await PUT('/api/whatsapp/settings', Object.fromEntries(Object.entries(f).map(([k, el]) => [k, el.type === 'checkbox' ? el.checked : el.value.trim()])));
    await loadMe();
    toast('Saved');
    reload();
  }));

  const test = h('button', { class: 'small' }, 'Send me a test message');
  test.addEventListener('click', busy(test, async () => {
    const r = await POST('/api/whatsapp/test');
    toast(`Sending to ${r.to}`);
    setTimeout(reload, 4000);
  }));
  const unlink = hp.linked ? h('button', { class: 'small danger' }, 'Unlink this number') : null;
  if (unlink) unlink.addEventListener('click', busy(unlink, async () => {
    if (!confirm('Unlink the WhatsApp number from RoomLog? Messages stop until a number is linked again.')) return;
    await POST('/api/whatsapp/unlink');
    toast('Unlinked');
    setTimeout(reload, 3000);
  }));
  const retry = o.failed ? h('button', { class: 'small' }, `Try ${o.failed} failed again`) : null;
  if (retry) retry.addEventListener('click', busy(retry, async () => { await POST('/api/whatsapp/retry', {}); reload(); }));

  const STATUS = { pending: ['pending', 'waiting'], sent: ['approved', 'sent'], failed: ['declined', 'failed'] };
  const recent = o.recent.length ? h('div', { class: 'table-wrap', style: 'margin-top:1rem' },
    h('h3', {}, 'Recent messages'),
    h('table', {},
      h('thead', {}, h('tr', {}, ['When', 'To', 'Message', 'Status'].map((t) => h('th', {}, t)))),
      h('tbody', {}, o.recent.map((m) => {
        const [cls, label] = STATUS[m.status] || ['', m.status];
        return h('tr', {},
          h('td', { class: 'small' }, fmtDT(`${m.sent_at || m.created_at}Z`)),
          h('td', { class: 'small' }, m.to_phone),
          h('td', { class: 'small' }, m.poll ? h('span', { class: 'pill' }, 'poll') : null, m.body.length > 120 ? `${m.body.slice(0, 120)}…` : m.body,
            m.answer ? h('div', {}, h('strong', {}, `Answer: ${m.answer}`)) : null),
          h('td', {}, h('span', { class: `badge ${cls}` }, label),
            m.last_error ? h('div', { class: 'muted small' }, m.last_error) : null));
      })))) : null;

  return [title,
    h('p', { class: 'muted small' }, 'This uses an unofficial WhatsApp connection, so WhatsApp could block the number. Use a number just for RoomLog, never the office\'s main one. Everything can always be decided here as well.'),
    status,
    o.problem ? h('div', { class: 'banner warn' }, o.problem, o.problem_at ? h('div', { class: 'small' }, `Reported ${fmtDT(`${o.problem_at}Z`)}`) : null) : null,
    o.pending ? h('p', { class: 'small' }, `${o.pending} message${o.pending > 1 ? 's' : ''} waiting to be sent.`) : null,
    form,
    h('div', { class: 'row', style: 'margin-top:0.8rem' }, s.enabled ? test : null, retry, h('span', { class: 'spacer' }), unlink),
    recent];
}

function accountCard() {
  const current = h('input', { type: 'password', autocomplete: 'current-password' });
  const next = h('input', { type: 'password', autocomplete: 'new-password', minlength: 8 });
  const change = h('button', { type: 'submit' }, 'Change password');
  const form = h('form', {}, h('div', { class: 'grid' }, field('Current password', current), field('New password', next, { hint: 'At least 8 characters' })), change);
  form.addEventListener('submit', busy(change, async () => {
    await POST('/api/me/password', { current_password: current.value, new_password: next.value });
    current.value = next.value = '';
    toast('Password changed. Other devices have been logged out.');
  }));
  const logout = h('button', {}, 'Log out');
  logout.addEventListener('click', busy(logout, async () => { await POST('/api/logout'); me = null; navigate('/', true); }));
  return h('div', { class: 'card' },
    h('div', { class: 'row' }, h('h2', { style: 'margin:0' }, 'Your account'), h('span', { class: 'spacer' }), logout),
    h('p', {}, `${me.display_name} (${me.username}) · `, me.roles.map((r) => h('span', { class: 'pill' }, ROLE_LABELS[r] || r))),
    form,
    myStepUp(),
    myTotp(),
    me.whatsapp_on ? myWhatsApp() : null);
}

/** Ask for password (+ authenticator code when enrolled) and step up. */
async function stepUpPrompt() {
  const password = prompt("Confirm it's you: enter your password");
  if (password === null) throw new Error('Cancelled');
  const body = { password };
  if (me && me.totp_enabled) {
    const code = prompt('Enter your authenticator code');
    if (code === null) throw new Error('Cancelled');
    body.code = code.trim();
  }
  await POST('/api/me/step-up', body);
}

function myStepUp() {
  const btn = h('button', { type: 'button' }, "Confirm it's you");
  btn.addEventListener('click', busy(btn, async () => { await stepUpPrompt(); toast('Confirmed for 10 minutes'); }));
  return h('div', { style: 'margin-top:1rem' },
    h('h3', {}, 'Sensitive actions'),
    h('p', { class: 'muted small' }, 'Downloading a full copy and changing staff accounts ask you to confirm your password again'
      + (me.totp_enabled ? ' and an authenticator code' : '') + '. It lasts 10 minutes.'),
    btn);
}

function myTotp() {
  const wrap = h('div', { style: 'margin-top:1rem' }, h('h3', {}, 'Two-factor authentication'));
  if (me.totp_enabled) {
    const password = h('input', { type: 'password', autocomplete: 'current-password' });
    const code = h('input', { inputmode: 'numeric', autocomplete: 'one-time-code' });
    const off = h('button', { type: 'submit' }, 'Turn off');
    const form = h('form', {},
      h('p', {}, h('span', { class: 'badge approved' }, 'On'), ' Login asks for an authenticator code as well as your password.'),
      h('div', { class: 'grid' }, field('Password', password), field('Current code', code)), off);
    form.addEventListener('submit', busy(off, async () => {
      if (!confirm('Turn off two-factor authentication for your account?')) return;
      await POST('/api/me/totp/disable', { password: password.value, code: code.value.trim() });
      await loadMe();
      toast('Two-factor authentication off');
      route();
    }));
    wrap.append(form);
    return wrap;
  }
  const start = h('button', { type: 'button' }, 'Set up two-factor authentication');
  start.addEventListener('click', busy(start, async () => {
    const s = await POST('/api/me/totp/setup');
    const code = h('input', { inputmode: 'numeric', autocomplete: 'one-time-code', placeholder: '123456' });
    const confirmBtn = h('button', { type: 'submit', class: 'primary' }, 'Confirm code');
    const form = h('form', {},
      h('p', {}, 'Add this secret to your authenticator app (type it in, or open the link on your phone), then enter the code it shows:'),
      h('p', {}, h('code', {}, s.secret)),
      h('p', { class: 'small' }, h('a', { href: s.otpauth_url }, 'Open in authenticator app')),
      field('Code from the app', code), confirmBtn);
    form.addEventListener('submit', busy(confirmBtn, async () => {
      const r = await POST('/api/me/totp/confirm', { code: code.value.trim() });
      await loadMe();
      wrap.replaceChildren(h('h3', {}, 'Two-factor authentication'),
        h('div', { class: 'banner ok' }, 'On. Save these recovery codes somewhere safe — each works once if you lose your phone. They are not shown again.'),
        h('ul', {}, r.recovery_codes.map((c) => h('li', {}, h('code', {}, c)))),
        h('button', { onclick: () => route() }, 'Done'));
    }));
    wrap.replaceChildren(h('h3', {}, 'Two-factor authentication'), form);
  }));
  wrap.append(h('p', { class: 'muted small' }, 'Adds an authenticator-app code to your login. Strongly recommended for admins.'), start);
  return wrap;
}

/** Staff choose whether to get WhatsApp messages about requests they can decide. */
function myWhatsApp() {
  const phone = h('input', { type: 'tel', autocomplete: 'tel', value: me.phone, placeholder: '+44 7700 900123' });
  const on = h('input', { type: 'checkbox', checked: me.whatsapp });
  const save = h('button', { type: 'submit' }, 'Save');
  const what = [hasRole('bookings') ? 'room booking requests' : null, hasRole('av') ? 'equipment loan requests' : null].filter(Boolean);
  const form = h('form', { style: 'margin-top:1rem' },
    h('h3', {}, 'WhatsApp'),
    h('div', { class: 'grid' }, field('Your WhatsApp number', phone)),
    h('label', { class: 'check' }, on,
      what.length ? `Message me about new ${what.join(' and ')}, so I can approve or decline from WhatsApp`
        : 'Message me on WhatsApp (your roles don\'t include approving requests yet)'),
    save);
  form.addEventListener('submit', busy(save, async () => {
    const r = await PUT('/api/me/whatsapp', { phone: phone.value, whatsapp: on.checked });
    phone.value = r.phone;
    Object.assign(me, r);
    toast('Saved');
  }));
  return form;
}

async function pageUsers() {
  if (!hasRole('admin')) return render(h('h1', {}, 'Users'), needsRoleNote('admin'));
  const users = await GET('/api/users');
  const editor = h('div');
  const openEditor = (u) => {
    const isNew = !u.id;
    const username = h('input', { value: u.username, autocapitalize: 'none', spellcheck: 'false' });
    const display = h('input', { value: u.display_name });
    const email = h('input', { type: 'email', value: u.email });
    const phone = me.whatsapp_on ? h('input', { type: 'tel', value: u.phone || '', placeholder: '+44 7700 900123' }) : null;
    const whatsapp = me.whatsapp_on ? h('input', { type: 'checkbox', checked: u.whatsapp }) : null;
    const password = h('input', { type: 'password', autocomplete: 'new-password' });
    const active = h('input', { type: 'checkbox', checked: u.active });
    const resetTotp = (!isNew && u.totp_enabled) ? h('input', { type: 'checkbox' }) : null;
    const roleBoxes = Object.keys(ROLE_LABELS).map((r) => [r, h('input', { type: 'checkbox', checked: u.roles.includes(r) })]);
    const save = h('button', { class: 'primary', type: 'submit' }, isNew ? 'Add user' : 'Save');
    const form = h('form', { class: 'card' },
      h('h2', {}, isNew ? 'Add staff member' : `Edit ${u.display_name}`),
      h('div', { class: 'grid' },
        field('Name', display, { required: true }),
        field('Username', username, { required: true, hint: 'Used to log in' }),
        field('Email', email),
        phone ? field('WhatsApp number', phone) : null,
        field(isNew ? 'Password' : 'New password', password, { required: isNew, hint: isNew ? 'At least 8 characters. They can change it under Settings.' : 'Leave blank to keep their current password' })),
      h('div', { class: 'field' }, h('label', {}, 'Roles'),
        roleBoxes.map(([r, box]) => h('label', { class: 'check' }, box, ROLE_LABELS[r],
          h('span', { class: 'muted small' }, {
            admin: ' (users, settings and everything else)',
            bookings: ' (approve and manage room bookings)',
            av: ' (equipment, stock and loans)',
          }[r]))),
        h('p', { class: 'muted small' }, 'Everyone can see bookings and loans, but organiser contacts and private notes only show to the team that manages them. Rooms, groups and church events are shared.')),
      whatsapp ? h('div', { class: 'field' }, h('label', { class: 'check' }, whatsapp,
        'Message them on WhatsApp about new requests their roles can decide (only with their agreement)')) : null,
      resetTotp ? h('div', { class: 'field' }, h('label', { class: 'check' }, resetTotp,
        'Reset two-factor authentication (they lost their authenticator; audited)')) : null,
      h('div', { class: 'field' }, h('label', { class: 'check' }, active, 'Account active (untick to block login)')),
      h('div', { class: 'row' }, save, h('button', { type: 'button', onclick: () => editor.replaceChildren() }, 'Cancel'),
        isNew || u.id === me.id ? null : h('span', { class: 'spacer' }),
        isNew || u.id === me.id ? null : h('button', { type: 'button', class: 'danger', onclick: busy(null, async () => {
          if (!confirm(`Delete ${u.display_name}'s account? (Untick "active" instead to keep their name on past decisions.)`)) return;
          try {
            await DEL(`/api/users/${u.id}`);
          } catch (e) {
            if (e.status !== 403 || !/Step-up/.test(e.message)) throw e;
            await stepUpPrompt();
            await DEL(`/api/users/${u.id}`);
          }
          toast('Deleted');
          route();
        }) }, 'Delete')));
    form.addEventListener('submit', busy(save, async () => {
      const body = {
        username: username.value, display_name: display.value, email: email.value, password: password.value,
        active: active.checked, roles: roleBoxes.filter(([, b]) => b.checked).map(([r]) => r),
        // Kept as they are when WhatsApp is off and the fields aren't shown.
        phone: phone ? phone.value : (u.phone || ''), whatsapp: whatsapp ? whatsapp.checked : !!u.whatsapp,
        reset_totp: !!(resetTotp && resetTotp.checked),
      };
      const saveCall = () => (isNew ? POST('/api/users', body) : PUT(`/api/users/${u.id}`, body));
      try {
        await saveCall();
      } catch (e) {
        if (e.status !== 403 || !/Step-up/.test(e.message)) throw e;
        await stepUpPrompt();
        await saveCall();
      }
      toast('Saved');
      route();
    }));
    editor.replaceChildren(form);
    form.scrollIntoView({ behavior: 'smooth' });
    display.focus();
  };
  render(
    h('div', { class: 'row' }, h('h1', {}, 'Staff accounts'), h('span', { class: 'spacer' }),
      h('button', { class: 'primary', onclick: () => openEditor({ username: '', display_name: '', email: '', roles: [], active: true }) }, '+ Add user')),
    h('p', { class: 'muted' }, 'Each staff member logs in with their own account. Their name is recorded on the requests they approve or decline.'),
    editor,
    h('div', { class: 'card table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, ['Name', 'Username', 'Roles', ''].map((t) => h('th', {}, t)))),
      h('tbody', {}, users.map((u) => h('tr', { class: 'clickable', onclick: () => openEditor(u) },
        h('td', {}, u.display_name, u.email ? h('div', { class: 'muted small' }, u.email) : null,
          me.whatsapp_on && u.whatsapp ? h('div', { class: 'muted small' }, `WhatsApp ${u.phone}`) : null),
        h('td', {}, u.username),
        h('td', {}, u.roles.map((r) => h('span', { class: 'pill' }, ROLE_LABELS[r] || r))),
        h('td', {}, u.active ? '' : h('span', { class: 'badge cancelled' }, 'disabled'))))))),
  );
}

// -------------------------------------------------------------------- boot

function updateOnline() {
  document.getElementById('offline').hidden = navigator.onLine;
}
window.addEventListener('online', updateOnline);
window.addEventListener('offline', updateOnline);
updateOnline();

if ('serviceWorker' in navigator) {
  window.addEventListener('load', () => navigator.serviceWorker.register('/sw.js').catch(() => {}));
}

loadInfo().finally(route);
