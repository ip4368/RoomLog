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
  ['/admin/reports', 'Reports', null],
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
  const notice = document.getElementById('notice');
  notice.replaceChildren();
  notice.hidden = true;
  if (!isAdmin) return;
  // Things an admin must do (docs/gdpr-plan.md, A1, A3).
  const todo = [];
  if (me.needs_dp_contact) todo.push(h('span', {}, 'Add a contact email for data protection questions. ', h('a', { href: '/admin/settings#data-protection', 'data-link': true }, 'Settings')));
  if (me.terms_to_accept) todo.push(termsBanner(me.terms_to_accept));
  if (me.must_set_up_2fa) todo.push(h('span', {}, 'Admins here must use two-factor sign-in. ', h('a', { href: '/admin/settings#two-factor', 'data-link': true }, 'Set it up')));
  if (todo.length) {
    notice.hidden = false;
    notice.replaceChildren(h('div', { class: 'banner warn' }, todo.map((t) => h('p', {}, t))));
  }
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
  document.getElementById('footer').hidden = site !== 'church';
  if (site !== 'church') return pagePlatform();
  try {
    // Refresh who is logged in (and pending counts) on every console page.
    if (path.startsWith('/admin') && path !== '/admin/login') await loadMe();
    showNav(path);
    if (path === '/') return await pageHome();
    if (path === '/request') return await pageRequestForm();
    if (path === '/rooms') return await pageCalendar(false);
    if (path === '/book') return await pageBookRoom();
    if (path === '/privacy') return await pagePrivacy();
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
    if (path === '/admin/reports') return await pageReports();
    if (path === '/admin/stock') return await pageStock();
    if (path === '/admin/equipment') return await pageEquipment();
    if (path === '/admin/rooms') return await pageRooms();
    if (path === '/admin/groups') return await pageGroups();
    if (path === '/admin/events') return await pageEvents();
    if (path === '/admin/settings') return await pageSettings();
    if (path === '/admin/users') return await pageUsers();
    if (path === '/admin/activity') return await pageActivity();
    if (path === '/admin/data-requests') return await pageDataRequests();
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
/** How long organisers' details are kept, and where the privacy notice is. */
let publicPrivacy = { retention_months: 12, notice_url: '/privacy' };
async function loadInfo() {
  try {
    const info = await GET('/api/public/info');
    churchName = info.church_name;
    publicWhatsApp = !!info.whatsapp;
    if (info.privacy) publicPrivacy = info.privacy;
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
  const accept = h('input', { type: 'checkbox', required: true });
  const op = platform.operator || {};
  const doc = (url, label) => (url ? h('a', { href: url, target: '_blank' }, label) : label);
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
    field('Email', email, { required: true, hint: 'Also where people (and we) can reach your church about data protection. You can change it later.' }),
    field('Username', username, { required: true }),
    field('Password', password, { required: true, hint: 'At least 8 characters.' }),
    h('label', { class: 'check' }, demo, ' Start with sample rooms, equipment and events to try it out'),
    h('label', { class: 'check' }, accept, ' On behalf of the church, I accept the ', doc(op.terms_url, 'terms of service'),
      ' and the ', doc(op.dpa_url, 'data processing agreement'), ` (version ${platform.terms_version}).`),
    op.privacy_url ? h('p', { class: 'muted small' }, 'How we use your details: ', doc(op.privacy_url, 'privacy notice'), '.') : null,
    btn);
  form.addEventListener('submit', busy(btn, async () => {
    const r = await POST('/api/platform/signup', {
      church_name: churchNameInput.value, address: address.value, your_name: yourName.value, email: email.value,
      username: username.value, password: password.value, time_zone: zone.value.trim(), demo: demo.checked,
      accept_terms: accept.checked,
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
const requestDataPath = (r) => (r.kind === 'booking' ? `/api/public/bookings/${r.token}/data` : `/api/public/requests/${r.token}/data`);

/** Saves JSON as a file on the visitor's device. */
function saveJson(name, data) {
  const url = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' }));
  const a = h('a', { href: url, download: name });
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** "Download all my details": every request saved on this device, in one file. */
async function downloadAllMine(mine) {
  const files = await Promise.all(mine.map(async (r) => {
    const res = await fetch(requestDataPath(r), { credentials: 'same-origin' });
    if (res.status === 404) return null; // deleted since
    if (!res.ok) throw new Error('Could not download your details. Please try again.');
    return res.json();
  }));
  const found = files.filter(Boolean);
  if (!found.length) throw new Error('None of these requests are held any more.');
  saveJson(`roomlog-my-requests-${isoDate(new Date())}.json`, { requests: found });
  const gone = mine.length - found.length;
  if (gone === 1) toast("One of these requests isn't held any more, so it's not included.");
  else if (gone) toast(`${gone} of these requests aren't held any more, so they're not included.`);
}

/** Forget a request's status link on this device. */
function forgetRequest(token) {
  localStorage.setItem(MY_REQUESTS_KEY, JSON.stringify(myRequests().filter((r) => r.token !== token)));
  localStorage.removeItem(LEGACY_MY_REQUESTS_KEY);
}

/**
 * On a request's status page: the organiser's details as held, and what they
 * can do with them: correct, download and delete (docs/gdpr-plan.md, B2).
 * Pausing is done by an admin, on request.
 * r: { kind: 'booking' | 'loan', token }; s: the status response.
 */
function yourDetailsCard(r, s) {
  const base = r.kind === 'booking' ? `/api/public/bookings/${r.token}` : `/api/public/requests/${r.token}`;
  const noun = r.kind === 'booking' ? 'booking' : 'request';
  const rights = s.rights;
  const card = h('div', { class: 'card' });

  const show = () => {
    const buttons = [];
    const btn = (label, cls, fn) => {
      const b = h('button', { class: cls }, label);
      b.addEventListener('click', busy(b, fn));
      buttons.push(b);
    };
    btn('Correct my details', '', async () => edit());
    buttons.push(h('a', { class: 'btn', href: `${base}/data`, download: '' }, 'Download my details'));
    if (rights.delete !== 'no') {
      btn('Delete my details', 'danger', async () => {
        const text = rights.delete === 'cancel'
          ? `${churchName} needs your details while it's holding this for you, so deleting them cancels this ${noun}. Cancel it and delete your details?`
          : s.status === 'pending'
            ? `This cancels your ${noun} and deletes your details. Go ahead?`
            : `Delete your details from this ${noun}? This link will stop working.`;
        if (!confirm(text)) return;
        await POST(`${base}/delete`, { cancel: rights.delete === 'cancel' });
        forgetRequest(r.token);
        render(h('h1', {}, 'Your details have been deleted'),
          h('div', { class: 'card' },
            h('p', {}, `${churchName} no longer holds your name, contact details or notes for this ${noun}, and this link no longer works. A record that the room or equipment was asked for, without anything about you, is kept.`),
            h('a', { class: 'btn', href: '/', 'data-link': true }, 'Home')));
      });
    }
    if (myRequests().some((m) => m.token === r.token)) {
      btn('Forget on this device', '', async () => {
        forgetRequest(r.token);
        toast('Forgotten on this device. Keep the link if you want to come back.');
      });
    }
    card.replaceChildren(...[
      h('h2', {}, 'Your details'),
      rights.paused ? h('div', { class: 'banner warn' }, `This ${noun} is paused, as you asked.`,
        h('p', {}, `${churchName} can't see your details, and won't decide it or change it, until it's resumed. Ask ${churchName} to resume it.`)) : null,
      h('dl', { class: 'kv' },
        h('dt', {}, 'Name'), h('dd', {}, s.organiser_name),
        s.organisation ? [h('dt', {}, 'Organisation'), h('dd', {}, s.organisation)] : null,
        h('dt', {}, 'Email'), h('dd', {}, s.email || '—'),
        h('dt', {}, 'Phone'), h('dd', {}, s.phone || '—')),
      h('div', { class: 'row' }, buttons),
      rights.delete === 'no' ? h('p', { class: 'muted small' }, 'Your details can be deleted once the equipment is back.') : null,
      h('p', { class: 'muted small' }, `Download a copy of everything ${churchName} holds about you for this ${noun}, with who sees it and why.`),
    ].filter(Boolean));
  };

  const edit = () => {
    const f = {
      organiser_name: h('input', { autocomplete: 'name', value: s.organiser_name }),
      organisation: h('input', { autocomplete: 'organization', value: s.organisation }),
      email: h('input', { type: 'email', autocomplete: 'email', value: s.email }),
      phone: h('input', { type: 'tel', autocomplete: 'tel', value: s.phone }),
    };
    const save = h('button', { class: 'primary', type: 'submit' }, 'Save');
    const form = h('form', {},
      h('h2', {}, 'Correct your details'),
      h('div', { class: 'grid' },
        field('Your name', f.organiser_name, { required: true }),
        field('Organisation', f.organisation),
        field('Email', f.email),
        field('Phone', f.phone)),
      h('div', { class: 'row' }, save, h('button', { type: 'button', onclick: show }, 'Back')));
    form.addEventListener('submit', busy(save, async () => {
      await PUT(`${base}/contact`, Object.fromEntries(Object.entries(f).map(([k, el]) => [k, el.value])));
      toast('Saved');
      route();
    }));
    card.replaceChildren(form);
  };

  show();
  return card;
}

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
    mine.length ? (() => {
      const all = h('button', {}, 'Download all my details');
      all.addEventListener('click', busy(all, () => downloadAllMine(mine)));
      const forget = h('button', {}, 'Forget them on this device');
      forget.addEventListener('click', busy(forget, async () => {
        if (!confirm('Forget these requests on this device? They stay with the church; keep your links if you want to come back to them.')) return;
        localStorage.removeItem(MY_REQUESTS_KEY);
        localStorage.removeItem(LEGACY_MY_REQUESTS_KEY);
        pageHome();
      }));
      return h('div', { class: 'card' },
        h('h2', {}, 'Your requests on this device'),
        h('ul', {}, mine.map((r) => h('li', {}, h('a', { href: requestLink(r), 'data-link': true }, r.label)))),
        h('div', { class: 'row' }, all, forget));
    })() : null,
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
    privacyLine(),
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
    field('Notes', f.notes, { hint: "Please don't include health or other sensitive details." }),
    result,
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
    yourDetailsCard({ kind: 'loan', token }, s),
    cancelBtn,
  );
}


/** Under the contact fields of the public forms: what happens to them (Art. 13). */
function privacyLine() {
  const m = publicPrivacy.retention_months;
  return h('p', { class: 'muted small' },
    `${churchName} uses these details to handle your request, and removes them ${m} month${m === 1 ? '' : 's'} after it ends. You can see, correct, download or delete them from your request's page. `,
    h('a', { href: publicPrivacy.notice_url, target: publicPrivacy.notice_url.startsWith('/') ? null : '_blank', 'data-link': publicPrivacy.notice_url.startsWith('/') ? true : null }, 'Privacy notice'));
}

/** The church's privacy notice: its own page, or the one RoomLog writes. */
async function pagePrivacy() {
  const n = await GET('/api/public/privacy');
  if (n.url) {
    render(h('h1', {}, 'Privacy notice'), h('div', { class: 'card' },
      h('p', {}, `${n.church_name}'s privacy notice is on its own website.`),
      h('a', { class: 'btn primary', href: n.url }, 'Read the privacy notice')));
    return;
  }
  render(
    h('h1', {}, `Privacy notice: ${n.church_name}`),
    n.sections.map((s) => h('div', { class: 'card' }, h('h2', {}, s.heading), s.paragraphs.map((p) => h('p', {}, p)))),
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
      field('Notes', f.notes, { hint: "Please don't include health or other sensitive details." })),
    h('div', { class: 'card' },
      h('h2', {}, staff ? 'Organiser' : 'About you'),
      h('div', { class: 'grid' },
        field(staff ? 'Organiser name' : 'Your name', f.organiser_name, { required: true }),
        field('Organisation / group', f.organisation),
        field('Email', f.email, { hint: staff ? null : 'Email or phone required' }),
        field('Phone', f.phone)),
      staff ? null : privacyLine(),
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
  const wrap = h('form', {}, form.el, h('div', { class: 'row' }, submit));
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
    yourDetailsCard({ kind: 'booking', token }, s),
    cancelBtn,
  );
}

// ------------------------------------------------------------------- admin

function pageLogin() {
  showNav('/admin/login');
  const user = h('input', { autocomplete: 'username', autocapitalize: 'none', spellcheck: 'false' });
  const pw = h('input', { type: 'password', autocomplete: 'current-password' });
  // Two-factor sign-in: asked for once the password is right.
  const code = h('input', { autocomplete: 'one-time-code', inputmode: 'numeric', autocapitalize: 'none' });
  const codeField = field('Code from your authenticator app', code, { hint: 'Or one of your recovery codes' });
  codeField.hidden = true;
  const btn = h('button', { class: 'primary', type: 'submit' }, 'Log in');
  const form = h('form', { class: 'card', style: 'max-width:380px;margin:2rem auto' },
    h('h1', {}, 'Staff login'), field('Username', user), field('Password', pw), codeField, btn,
    h('p', { class: 'muted small' }, 'Forgotten your password, or lost your phone? Ask an admin.'));
  form.addEventListener('submit', busy(btn, async () => {
    try {
      const r = await POST('/api/login', { username: user.value, password: pw.value, code: code.value });
      if (r.recovery_codes_left !== undefined) {
        alert(`You used a recovery code. ${r.recovery_codes_left} left. Make new ones under Settings → Your account if you're running low.`);
      }
    } catch (e) {
      if (e.body && e.body.detail && e.body.detail.needs_code) {
        codeField.hidden = false;
        code.focus();
        if (!code.value) return;
      }
      throw e;
    }
    await loadMe();
    navigate(me.must_set_up_2fa ? '/admin/settings' : adminHome(), true);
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

/** On a staff page: the request is paused, or the organiser deleted their details. */
function privacyBanner(x) {
  if (x.paused) {
    return h('div', { class: 'banner warn' }, "This request is paused at the organiser's request.",
      h('p', {}, "Their details are hidden, and it can't be decided or changed until an admin resumes it (Settings → Data requests)."));
  }
  if (x.anonymised) {
    return h('div', { class: 'banner info' }, "The organiser's details have been deleted.",
      h('p', {}, 'What was asked for and when is kept, without anything about who asked.'));
  }
  return null;
}

async function pageBooking(id) {
  const d = await GET(`/api/bookings/${id}`);
  const { booking: b, refs } = d;
  const reload = () => pageBooking(id);
  // A paused request can't be decided or changed (privacyBanner says why).
  const canEdit = hasRole('bookings') && !b.paused;
  const groups = Object.values(refs.groups);

  const message = h('textarea', { placeholder: 'Shown to the organiser on their status page' });
  message.value = b.message_to_organiser;
  const notes = h('textarea', { placeholder: "Private notes about the booking (not about the person). Don't record health or other sensitive details." });
  notes.value = b.admin_notes;
  const saveNotes = h('button', { class: 'small' }, 'Save notes');
  saveNotes.addEventListener('click', busy(saveNotes, async () => {
    await PATCH(`/api/bookings/${id}`, { admin_notes: notes.value, message_to_organiser: message.value });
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
  // Their details would be kept for something new, so they must agree (docs/gdpr-plan.md, E3).
  const agreed = h('input', { type: 'checkbox' });
  const agreedRow = h('label', { class: 'check' }, agreed,
    `${b.organiser_name} has agreed to be this group's contact (their name, phone and email are kept for that)`);
  const showAgreed = () => { agreedRow.hidden = groupSel.value !== 'new'; };
  groupSel.addEventListener('change', showAgreed);
  showAgreed();
  const approveBody = (extra) => ({
    ...extra, message: message.value,
    create_group: groupSel.value === 'new', contact_agreed: agreed.checked,
    group_id: groupSel.value && groupSel.value !== 'new' ? +groupSel.value : null,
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
    privacyBanner(b),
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
        b.token ? [
          h('span', { class: 'muted small' }, 'Organiser status link:'),
          h('a', { href: `/booking/${b.token}`, target: '_blank', class: 'small' }, 'open'),
          h('button', { class: 'small', onclick: () => copyText(statusLink) }, 'Copy')] : null,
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
      b.status === 'pending' ? [field('Regular group for this booking', groupSel, { hint: 'Used to contact them if the AV team needs to borrow equipment they use. Repeat hirers usually get their own group.' }), agreedRow] : null,
      field('Message to organiser', message),
      field('Private notes', notes),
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
  // Only the organisation, never the organiser's own name (docs/gdpr-plan.md, G19).
  const who = ctx.loan && ctx.loan.organisation ? ctx.loan.organisation : 'An outside event';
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
  const notes = h('textarea', { placeholder: "Private notes about the loan (not about the person). Don't record health or other sensitive details." });
  notes.value = loan.admin_notes;
  const saveBtn = h('button', { class: 'small' }, 'Save notes');
  saveBtn.addEventListener('click', busy(saveBtn, async () => {
    await PATCH(`/api/loans/${id}`, { admin_notes: notes.value, message_to_organiser: message.value });
    toast('Saved');
  }));

  // A paused request can't be decided or changed (privacyBanner says why).
  const canAct = hasRole('av') && !loan.paused;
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
  if (loan.status === 'pending' && canAct) {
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
  if (!canAct) { /* read-only view */ } else if (loan.status === 'approved') {
    act('Mark collected', 'primary', setStatus('collected'));
    act('Back to pending', '', setStatus('pending', 'Release the reserved equipment and return to pending?'));
    act('Cancel loan', 'danger', setStatus('cancelled', 'Cancel this loan? Any agreements with groups for it are released.'));
  }
  if (loan.status === 'collected' && canAct) act('Mark returned', 'primary', setStatus('returned'));
  if (['declined', 'cancelled'].includes(loan.status) && canAct) {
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
    privacyBanner(loan),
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
        loan.token ? [
          h('span', { class: 'muted small' }, 'Organiser status link:'),
          h('a', { href: `/status/${loan.token}`, target: '_blank', class: 'small' }, 'open'),
          h('button', { class: 'small', onclick: () => copyText(statusLink) }, 'Copy')] : null,
        loan.status === 'pending' && canAct ? h('button', { class: 'small', onclick: () => editLoanDialog(loan, refs, reload) }, 'Edit dates / items') : null)),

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
      field('Message to organiser', message),
      field('Private notes', notes),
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

// ----------------------------------------------------------------- reports

function repShift(iso, days) {
  const [y, m, d] = iso.split('-').map(Number);
  return new Date(Date.UTC(y, m - 1, d + days)).toISOString().slice(0, 10);
}
function repShiftMonths(iso, months) {
  const [y, m, d] = iso.split('-').map(Number);
  const first = new Date(Date.UTC(y, m - 1 + months, 1));
  const last = new Date(Date.UTC(first.getUTCFullYear(), first.getUTCMonth() + 1, 0)).getUTCDate();
  return new Date(Date.UTC(first.getUTCFullYear(), first.getUTCMonth(), Math.min(d, last))).toISOString().slice(0, 10);
}
const repNum = (x, digits = 1) => (x === null || x === undefined
  ? '—' : Number(x).toLocaleString(undefined, { maximumFractionDigits: digits }));
const repPct = (x) => (x === null || x === undefined ? '—' : `${repNum(x, 1)}%`);
const repSigned = (x, digits = 1) => (x === null || x === undefined ? '—' : `${x > 0 ? '+' : ''}${repNum(x, digits)}`);

function repCsvButton(filename, rows) {
  const btn = h('button', { class: 'small' }, 'Download CSV');
  btn.addEventListener('click', () => {
    const esc = (v) => {
      const s = v === null || v === undefined ? '' : String(v);
      return /[",\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
    };
    const url = URL.createObjectURL(new Blob([rows.map((r) => r.map(esc).join(',')).join('\n') + '\n'], { type: 'text/csv' }));
    const a = h('a', { href: url, download: filename });
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  });
  return btn;
}

/** A table from plain rows; `nums` lists right-aligned column indexes. */
function repTable(headers, rows, nums = []) {
  if (!rows.length) return h('p', { class: 'muted' }, 'Nothing in this period.');
  return h('div', { class: 'table-wrap' }, h('table', {},
    h('thead', {}, h('tr', {}, headers.map((t, i) => h('th', { class: nums.includes(i) ? 'num' : '' }, t)))),
    h('tbody', {}, rows.map((r) => h('tr', {}, r.map((c, i) => h('td', { class: nums.includes(i) ? 'num' : '' }, c)))))));
}

function repSvg(tag, attrs, ...children) {
  const el = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined) continue;
    el.setAttribute(k, v);
  }
  for (const c of children.flat()) {
    if (c === null || c === undefined) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return el;
}

/** Horizontal bars: [{label, pct (0–100 of scale), text, rc, title}]. */
function repBars(items) {
  if (!items.length) return h('p', { class: 'muted' }, 'Nothing in this period.');
  return h('div', { class: 'rep-bars', role: 'img', 'aria-label': items.map((i) => `${i.label}: ${i.text}`).join('; ') },
    items.map((i) => h('div', { class: `rep-bar-row ${i.rc || ''}`, title: i.title || `${i.label}: ${i.text}` },
      h('span', { class: 'rep-bar-label' }, i.rc ? h('span', { class: 'dot', 'aria-hidden': 'true' }) : null, i.label),
      h('span', { class: 'rep-bar-track' }, h('span', { class: 'rep-bar-fill', style: `width:${Math.max(0, Math.min(100, i.pct))}%` })),
      h('span', { class: 'rep-bar-value' }, i.text))));
}

/** Monthly church vs booking hours as stacked bars. */
function repTrend(monthly) {
  if (!monthly.length || monthly.every((m) => !m.hours)) {
    return h('p', { class: 'muted' }, 'No room use in this period.');
  }
  const W = 720, H = 210, base = 180, top = 12;
  const max = Math.max(...monthly.map((m) => m.hours), 1);
  const slot = W / monthly.length;
  const bw = Math.max(3, Math.min(44, slot * 0.62));
  const labelEvery = Math.max(1, Math.ceil(monthly.length / 12));
  const parts = [repSvg('line', { x1: 0, y1: base, x2: W, y2: base, class: 'rep-axis' })];
  monthly.forEach((m, i) => {
    const x = i * slot + (slot - bw) / 2;
    const hc = (m.church_hours / max) * (base - top);
    const hb = (m.booking_hours / max) * (base - top);
    parts.push(repSvg('rect', { x, y: base - hc, width: bw, height: hc, class: 'rep-church' },
      repSvg('title', {}, `${m.month}: church events ${m.church_hours} h`)));
    parts.push(repSvg('rect', { x, y: base - hc - hb, width: bw, height: hb, class: 'rep-booking' },
      repSvg('title', {}, `${m.month}: room bookings ${m.booking_hours} h`)));
    if (i % labelEvery === 0) {
      parts.push(repSvg('text', { x: x + bw / 2, y: base + 16, 'text-anchor': 'middle', class: 'rep-svg-label' }, m.month.slice(2)));
    }
  });
  return h('div', {},
    repSvg('svg', {
      viewBox: `0 0 ${W} ${H}`, class: 'rep-svg', role: 'img',
      'aria-label': `Monthly booked hours: ${monthly.map((m) => `${m.month} ${m.hours} hours`).join('; ')}`,
    }, parts),
    h('p', { class: 'small muted' },
      h('span', { class: 'rep-swatch rep-church-bg' }), ' Church events   ',
      h('span', { class: 'rep-swatch rep-booking-bg' }), ' Room bookings'));
}

const REP_WEEKDAYS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];

function repHeatmap(room) {
  const head = h('tr', {}, h('th', {}, ''), Array.from({ length: 24 }, (_, hr) => h('th', { class: 'rep-hm-h' }, hr % 3 === 0 ? String(hr) : '')));
  const body = room.heatmap.map((row, wd) => h('tr', {},
    h('th', {}, REP_WEEKDAYS[wd]),
    row.map((pct, hr) => h('td', {
      class: 'rep-hm-cell',
      title: `${REP_WEEKDAYS[wd]} ${pad(hr)}:00 – busy on ${repPct(pct)} of ${room.weekday_dates[wd]} dates`,
      style: pct ? `background:color-mix(in srgb, var(--accent) ${Math.round(8 + pct * 0.77)}%, var(--card))` : '',
    }, pct >= 50 ? Math.round(pct) : ''))));
  return h('div', { class: 'table-wrap' },
    h('table', { class: 'rep-hm' }, h('thead', {}, head), h('tbody', {}, body)));
}

async function pageReports() {
  const params = new URLSearchParams(location.search);
  const compare = params.get('compare') !== '0';
  const qs = new URLSearchParams();
  if (params.get('from')) qs.set('from', params.get('from'));
  if (params.get('to')) qs.set('to', params.get('to'));
  const d = await GET(`/api/reports/utilisation${qs.toString() ? `?${qs}` : ''}`);
  const from = d.from, to = d.to; // `to` is exclusive; the page shows the last day included.
  const lastDay = repShift(to, -1);
  const stamp = `${from}_to_${lastDay}`;

  // Same room colours as the calendar.
  const colourRooms = d.rooms.map((r) => ({ id: r.room_id, bookable: r.bookable }));
  if (typeof calColourRooms === 'function') calColourRooms(colourRooms, []);
  const rcOf = new Map(colourRooms.map((r) => [r.id, r.rc || '']));

  const go = (f, t) => navigate(`/admin/reports?from=${f}&to=${t}&compare=${compare ? 1 : 0}`);
  const todayISO = isoDate(new Date());
  const presets = {
    last12: [repShift(repShiftMonths(todayISO, -12), 1), repShift(todayISO, 1)],
    prevYear: [`${+todayISO.slice(0, 4) - 1}-01-01`, `${todayISO.slice(0, 4)}-01-01`],
    ytd: [`${todayISO.slice(0, 4)}-01-01`, repShift(todayISO, 1)],
    last90: [repShift(todayISO, -89), repShift(todayISO, 1)],
  };
  const presetSel = h('select', {},
    h('option', { value: 'last12' }, 'Last 12 months'),
    h('option', { value: 'prevYear' }, 'Previous calendar year'),
    h('option', { value: 'ytd' }, 'Year to date'),
    h('option', { value: 'last90' }, 'Last 90 days'),
    h('option', { value: 'custom' }, 'Custom dates'));
  presetSel.value = Object.entries(presets).find(([, [f, t]]) => f === from && t === to)?.[0] || 'custom';
  presetSel.addEventListener('change', () => {
    const p = presets[presetSel.value];
    if (p) go(p[0], p[1]);
  });
  const fromIn = h('input', { type: 'date', value: from });
  const toIn = h('input', { type: 'date', value: lastDay });
  const compareIn = h('input', { type: 'checkbox', checked: compare });
  compareIn.addEventListener('change', () => navigate(`/admin/reports?from=${from}&to=${to}&compare=${compareIn.checked ? 1 : 0}`));
  const applyBtn = h('button', { class: 'primary' }, 'Show');
  applyBtn.addEventListener('click', () => {
    if (!fromIn.value || !toIn.value) return toast('Choose both dates', true);
    go(fromIn.value, repShift(toIn.value, 1));
  });

  const prev = new Map(d.previous.rooms.map((r) => [r.room_id, r]));
  const prevLabel = `${fmtDate(`${d.previous.from}T00:00:00`)} – ${fmtDate(`${repShift(d.previous.to, -1)}T00:00:00`)}`;
  const delta = (nowV, prevV, suffix = '') => (nowV === null || nowV === undefined || prevV === null || prevV === undefined
    ? '—' : `${repSigned(+(nowV - prevV).toFixed(1))}${suffix}`);

  const roomHeaders = ['Room', 'Events & bookings', 'Booked hours', 'Church events', 'Room bookings', 'Days used', 'Average length (h)', `Utilisation of ${d.report_hours.start}–${d.report_hours.end}`];
  if (compare) roomHeaders.push('Prev. booked hours', 'Change (h)', 'Prev. utilisation', 'Change (points)');
  const roomRows = d.rooms.map((r) => {
    const row = [r.name, r.occurrences, repNum(r.booked_hours), repNum(r.church_hours), repNum(r.booking_hours),
      r.days_used, repNum(r.avg_occurrence_hours), repPct(r.utilisation_pct)];
    if (compare) {
      const p = prev.get(r.room_id) || {};
      row.push(repNum(p.booked_hours), delta(r.booked_hours, p.booked_hours), repPct(p.utilisation_pct), delta(r.utilisation_pct, p.utilisation_pct));
    }
    return row;
  });
  const roomCsv = [roomHeaders, ...roomRows.map((r) => r.map(String))];
  const roomBars = [...d.rooms]
    .sort((a, b) => (b.utilisation_pct || 0) - (a.utilisation_pct || 0))
    .map((r) => ({
      label: r.name, rc: rcOf.get(r.room_id), pct: r.utilisation_pct || 0,
      text: `${repPct(r.utilisation_pct)} · ${repNum(r.booked_hours)} h`,
    }));

  const capacityRows = d.rooms
    .filter((r) => r.capacity_pressure.samples > 0)
    .map((r) => [r.name, r.capacity, r.capacity_pressure.samples, repPct(r.capacity_pressure.avg_fill_pct),
      repPct(r.capacity_pressure.peak_fill_pct), r.capacity_pressure.near_full]);

  const monthlyRows = d.monthly.map((m) => [m.month, repNum(m.church_hours), repNum(m.booking_hours), repNum(m.hours)]);
  const groupRows = d.groups.map((g) => [g.name, g.occurrences, repNum(g.hours)]);

  const equipOut = d.equipment.out;
  const equipRows = equipOut.map((r) => {
    const name = '\u2003'.repeat(r.depth) + r.name + (r.is_model ? '' : ' (all below)');
    return [r.is_model ? name : h('strong', {}, name), r.stock || '—', r.loans, repNum(r.unit_days), repPct(r.utilisation_pct)];
  });
  const equipCsv = [['Equipment', 'Stock now', 'Loans', 'Unit-days out', 'Utilisation %'],
    ...equipOut.map((r) => [('  '.repeat(r.depth) + r.name + (r.is_model ? '' : ' (all below)')),
      r.stock, r.loans, r.unit_days, r.utilisation_pct ?? ''].map(String))];
  const topModels = equipOut.filter((r) => r.is_model && r.unit_days > 0).sort((a, b) => b.unit_days - a.unit_days).slice(0, 10);
  const equipBars = topModels.map((r) => ({
    label: r.name, pct: topModels[0] ? (r.unit_days / topModels[0].unit_days) * 100 : 0,
    text: `${repNum(r.unit_days)} unit-days · ${repPct(r.utilisation_pct)}`,
  }));
  const inRoomRows = d.equipment.in_room.map((r) => [r.name, r.occurrences, repNum(r.quantity_hours)]);

  const bookingRows = ['approved', 'pending', 'declined', 'cancelled'].map((s) => {
    const v = d.demand.bookings.by_status[s] || { requests: 0, occurrences: 0, hours: 0 };
    return [s, v.requests, v.occurrences, repNum(v.hours)];
  });
  const declinedRoomRows = Object.entries(d.demand.bookings.by_room_declined).map(([room, hrs]) => [room, repNum(hrs)]);
  const loanRows = ['returned', 'collected', 'approved', 'pending', 'declined', 'cancelled']
    .map((s) => [s, d.demand.loans.by_status[s] || 0]);
  const declinedItemRows = d.demand.loans.declined_items.map((r) => [r.name, r.quantity, r.loans]);
  const shortfallRows = d.demand.loans.shortfall_items.map((r) => [r.name, r.quantity, r.loans]);

  // Heatmap for one room (the busiest first); the printed report shows the room chosen here.
  const heatRooms = [...d.rooms].sort((a, b) => b.booked_hours - a.booked_hours);
  const heatSel = h('select', {}, d.rooms.map((r) => h('option', { value: r.room_id }, r.name)));
  if (heatRooms.length) heatSel.value = String(heatRooms[0].room_id);
  const heatSlot = h('div', {});
  const drawHeat = () => {
    const room = d.rooms.find((r) => r.room_id === +heatSel.value);
    heatSlot.replaceChildren(room ? repHeatmap(room) : h('p', { class: 'muted' }, 'No rooms yet.'));
  };
  heatSel.addEventListener('change', drawHeat);

  const kpi = (label, value, sub) => h('div', { class: 'card rep-kpi' },
    h('div', { class: 'rep-kpi-num' }, value), h('div', { class: 'rep-kpi-label' }, label),
    sub ? h('div', { class: 'muted small' }, sub) : null);
  const sectionHead = (title, csvBtn) => h('div', { class: 'row' },
    h('h2', { style: 'margin:0' }, title), h('span', { class: 'spacer' }), csvBtn || null);

  render(
    h('div', { class: 'rep-head' },
      h('h1', {}, 'Utilisation report'),
      h('p', { class: 'muted', style: 'margin-top:0' },
        `${d.church_name} · ${fmtDate(`${from}T00:00:00`)} – ${fmtDate(`${lastDay}T00:00:00`)} (${d.days} days) · ` +
        `report hours ${d.report_hours.start}–${d.report_hours.end} · generated ${fmtDT(d.generated_at)}`)),
    h('div', { class: 'card no-print' },
      h('div', { class: 'grid' },
        field('Period', presetSel),
        field('From', fromIn),
        field('To (last day included)', toIn)),
      h('div', { class: 'row' },
        applyBtn,
        h('label', { class: 'check' }, compareIn, `Compare with the previous ${d.days} days`),
        h('span', { class: 'spacer' }),
        h('button', { onclick: () => window.print() }, 'Print / save PDF')),
      h('p', { class: 'muted small' }, 'Printed and PDF copies are the frozen record for a meeting; this page always reflects the data as it now stands. ',
        hasRole('admin') ? h('a', { href: '/admin/settings', 'data-link': true }, 'Report hours are in Settings.') : null)),

    h('div', { class: 'grid rep-kpis' },
      kpi('Booked room hours', repNum(d.totals.booked_hours), 'double-booked time counted once'),
      kpi('Events & bookings', d.totals.occurrences, `in ${d.totals.rooms_used} of ${d.rooms.length} rooms`),
      kpi('Equipment loans out', d.totals.loans_out, `${repNum(d.totals.equipment_unit_days)} unit-days`),
      kpi('Room requests for these dates', d.totals.booking_requests, 'approved, waiting, declined and cancelled')),

    h('div', { class: 'card rep-section' },
      sectionHead('Rooms', repCsvButton(`rooms-${stamp}.csv`, roomCsv)),
      h('p', { class: 'muted small' },
        `Utilisation is booked time inside the report hours (${d.report_hours.start}–${d.report_hours.end}) as a share of those hours. ` +
        'A low overall share can still hide full peak times — see “When rooms are busy” below.'),
      repBars(roomBars),
      repTable(roomHeaders, roomRows, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
      compare ? h('p', { class: 'muted small' }, `Previous period: ${prevLabel}.`) : null,
      capacityRows.length ? [
        h('h3', {}, 'How full rooms were expected to be'),
        h('p', { class: 'muted small' }, 'From the headcount organisers gave when booking, where the room has a capacity. Church events do not record attendance, so they are not included.'),
        repTable(['Room', 'Capacity', 'Bookings with a headcount', 'Average fill', 'Fullest', 'At least 80% full'], capacityRows, [1, 2, 3, 4, 5]),
      ] : h('p', { class: 'muted small' }, 'No bookings in this period recorded an expected headcount for a room with a capacity, so there is no “how full” figure. Church events do not record attendance.')),

    h('div', { class: 'card rep-section' },
      sectionHead('Month by month', repCsvButton(`monthly-${stamp}.csv`, [['Month', 'Church events (h)', 'Room bookings (h)', 'Total (h)'], ...monthlyRows.map((r) => r.map(String))])),
      repTrend(d.monthly),
      repTable(['Month', 'Church events (h)', 'Room bookings (h)', 'Total (h)'], monthlyRows, [1, 2, 3])),

    h('div', { class: 'card rep-section' },
      sectionHead('When rooms are busy'),
      h('div', { class: 'row no-print', style: 'margin:0.4rem 0' }, field('Room', heatSel)),
      h('p', { class: 'muted small' }, 'Each cell is the share of dates with that weekday on which the room was in use at some point in that hour. Hover a cell for the exact figure.'),
      heatSlot,
      groupRows.length ? [h('h3', {}, 'Use by regular group'),
        repTable(['Group', 'Events & bookings', 'Hours'], groupRows, [1, 2])] : null),

    h('div', { class: 'card rep-section' },
      sectionHead('Equipment out on loan', repCsvButton(`equipment-out-${stamp}.csv`, equipCsv)),
      h('p', { class: 'muted small' },
        'Unit-days are units × days from pick-up to return (the turnaround buffer is not counted). Utilisation is counted against today’s stock, ' +
        'as stock changes are not kept as history. Kind rows cover everything below them.'),
      equipBars.length ? repBars(equipBars) : null,
      repTable(['Equipment', 'Stock now', 'Loans', 'Unit-days out', 'Utilisation'], equipRows, [1, 2, 3, 4]),
      h('h3', {}, 'Needed in the room'),
      h('p', { class: 'muted small' }, 'What church events and approved bookings needed in the room, as asked for. Quantity-hours are quantity × event hours: 5 mics for a 3-hour service is 15.'),
      repTable(['Equipment', 'Events & bookings', 'Quantity-hours'], inRoomRows, [1, 2])),

    h('div', { class: 'card rep-section' },
      sectionHead('Demand: what was asked for'),
      h('p', { class: 'muted small' },
        'Requests for dates in this period, by where they stand now. Declined requests have no recorded reason, so treat these as demand that did not happen, ' +
        'not proof it was turned away for lack of space or equipment.'),
      h('h3', {}, 'Room bookings'),
      repTable(['Status', 'Requests', 'Dates', 'Hours asked for'], bookingRows, [1, 2, 3]),
      declinedRoomRows.length ? [h('p', { class: 'small', style: 'margin-bottom:0.2rem' }, 'Declined hours by room:'),
        repTable(['Room', 'Declined hours'], declinedRoomRows, [1])] : null,
      h('h3', {}, 'Equipment loans'),
      repTable(['Status', 'Requests'], loanRows, [1]),
      d.demand.loans.partly_filled_loans
        ? h('p', { class: 'small' }, `${d.demand.loans.partly_filled_loans} loan(s) were given less than was asked for:`) : null,
      shortfallRows.length ? repTable(['Given less of', 'Units short', 'Loans affected'], shortfallRows, [1, 2]) : null,
      declinedItemRows.length ? [h('p', { class: 'small', style: 'margin-bottom:0.2rem' }, 'Asked for on declined loans:'),
        repTable(['Equipment', 'Quantity asked for', 'Loans'], declinedItemRows, [1, 2])] : null,
      h('p', { class: 'muted small' },
        'One gap: when a group agreed to “manage with less” so a loan could go ahead, that agreement is cleared once the loan comes back, ' +
        'so past compromises like that do not appear here.')),

    h('div', { class: 'card rep-section rep-notes' },
      h('h2', { style: 'margin-top:0' }, 'How to read this report'),
      h('ul', { class: 'small', style: 'margin:0;padding-left:1.2rem' },
        h('li', {}, 'Booked hours count each room once even if two things were double-booked into it. Cancelled dates are left out; events that start before or end after the period are cut at its edges.'),
        h('li', {}, 'Booked is not attended: RoomLog knows what was booked and what went out on loan, not how many people came or exactly when equipment was collected and brought back. Headcounts are the numbers organisers expected.'),
        h('li', {}, 'Figures are worked out from the records as they now stand. Editing a regular event changes its past here, deleting a request removes it, and today’s stock and room capacities are applied to earlier periods. Save the printed copy if a meeting needs the numbers as they were.'),
        h('li', {}, 'Anything that happened before this church used RoomLog, or was arranged without recording it, does not appear.'),
        h('li', {}, 'No organiser names, event titles or contact details are used in these figures. Requests whose details have been removed still count, without anything about the person.'))),
  );
  drawHeat();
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
      { key: 'notes', label: 'Notes for people asking', type: 'textarea', hint: 'e.g. "Dynamic, with clip"' },
      { key: 'requestable', label: 'People can ask for "any" of these (untick for headings like Cables, where models aren\'t interchangeable)', type: 'checkbox' }],
  });
  const editModel = crudEditor(editor, {
    endpoint: '/api/equipment', rowLabel: 'model',
    fields: [
      { key: 'name', label: 'Name', required: true, hint: 'e.g. "Shure SM58 vocal mic"' },
      { key: 'kind_id', label: 'Kind', type: 'select', options: () => kindOptions('— none —') },
      { key: 'notes', label: 'Notes', type: 'textarea' },
      { key: 'lendable', label: 'Can be lent out (untick for installed equipment)', type: 'checkbox' }],
  });
  const newKind = (parent_id = null) => editKind({ name: '', parent_id, requestable: true, sort_order: 0, notes: '' });
  const newModel = (kind_id = null) => editModel({ name: '', kind_id, notes: '', lendable: true });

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
    blank: { name: '', contact_name: '', contact_phone: '', contact_email: '', notes: '', contact_informed: false },
    // Contacts' phone and email are for the AV team and admins (docs/gdpr-plan.md, C1).
    columns: [
      { label: 'Group', key: 'name' }, { label: 'Point of contact', key: 'contact_name' },
      ...(hasRole('av') ? [{ label: 'Phone', key: 'contact_phone' }, { label: 'Email', key: 'contact_email' }] : []),
      { label: 'Told', key: 'contact_informed', render: (g) => (g.contact_name ? (g.contact_informed ? 'Yes' : 'Not yet') : '') }],
    fields: [
      { key: 'name', label: 'Group name', required: true },
      { key: 'contact_name', label: 'Point of contact' },
      ...(hasRole('av') ? [
        { key: 'contact_phone', label: 'Phone', type: 'tel' },
        { key: 'contact_email', label: 'Email', type: 'email' }] : []),
      { key: 'notes', label: 'Notes', type: 'textarea', hint: "Don't record health or other sensitive details here." },
      { key: 'contact_informed', label: 'The contact knows we keep these details to arrange rooms and equipment with them', type: 'checkbox' }],
  });
  const tell = h('button', { class: 'small' }, 'Copy a message telling a contact');
  tell.addEventListener('click', () => copyText(groupContactNotice()));
  $app().insertBefore(h('div', { class: 'banner info' },
    "Let each group's contact know we keep their details (it's the law).",
    h('p', {}, 'Send them this message, then tick "The contact knows" on their group. ', tell)), $app().children[2] || null);
}

/** What a group's contact is told about their details being kept (Art. 14). */
function groupContactNotice() {
  return `Hi,\n\nYou're the contact for your group at ${churchName}. So that we can arrange rooms and equipment with you, we keep your name, phone number and email address in RoomLog, our room booking system. Staff who look after rooms and equipment can see them. We keep them while you're the group's contact, and you can ask us to correct or remove them at any time. More: ${location.origin}/privacy\n\nThanks!\n${churchName}`;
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
    const notes = h('textarea', { placeholder: "Don't record health or other sensitive details here" });
    notes.value = ev.notes || '';
    // A group's name can say a lot about people (e.g. a support group), so
    // new events of a regular group show as "Booked" unless staff choose otherwise.
    const isNewEvent = !ev.id;
    const publicTitle = h('input', { type: 'checkbox', checked: isNewEvent ? !ev.group_id : ev.public_title !== false });
    if (isNewEvent) group.addEventListener('change', () => { publicTitle.checked = !group.value; });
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
      h('div', { class: 'field', style: 'margin-top:1rem' }, h('label', {}, 'Notes'), notes),
      ev.booking_id ? null : h('label', { class: 'check' }, publicTitle,
        'Show the name on the public calendar (otherwise it shows "Booked"). Leave it off for anything sensitive, e.g. a support group.'),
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
        until: rec.value === 'none' ? null : until.value || null, notes: notes.value, needs: needs.get(),
        public_title: publicTitle.checked,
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
  const repStart = h('input', { value: s.report_day_start, placeholder: '08:00', disabled: !isAdmin, autocomplete: 'off' });
  const repEnd = h('input', { value: s.report_day_end, placeholder: '22:00', disabled: !isAdmin, autocomplete: 'off' });
  const save = h('button', { class: 'primary', type: 'submit' }, 'Save');
  const form = h('form', { class: 'card' },
    h('h2', {}, 'Church'),
    field('Church name', name),
    field('Time zone', zone, { hint: h('span', {}, 'All dates and times are in this zone, e.g. Europe/London. ', useBrowserZone) }),
    zoneList,
    field('Equipment turnaround buffer (hours)', buffer, { hint: 'How long after a loan is due back before the equipment counts as available again (checking, setting back up).' }),
    h('div', { class: 'grid' },
      field('Report day starts', repStart, { hint: 'Utilisation reports count room use against these hours, every day.' }),
      field('Report day ends', repEnd, { hint: 'e.g. 22:00. Use 24:00 for midnight.' })),
    isAdmin ? save : needsRoleNote('admin'));
  form.addEventListener('submit', busy(save, async () => {
    await PUT('/api/settings', {
      church_name: name.value, buffer_hours: +buffer.value, time_zone: zone.value.trim(),
      report_day_start: repStart.value.trim(), report_day_end: repEnd.value.trim(),
    });
    await loadInfo();
    toast('Saved');
  }));

  const links = [['Book a room', '/book'], ['Room availability', '/rooms'], ['Borrow equipment', '/request']];
  const dataCard = isAdmin ? h('div', { class: 'card' }, h('h2', {}, "The church's data"),
    h('p', {}, "Download everything (rooms, equipment, bookings, loans and staff accounts) as one RoomLog database file. Keep it as a backup, or run it with your own copy of RoomLog."),
    exportForm()) : null;
  render(
    h('h1', {}, 'Settings'),
    accountCard(),
    form,
    await dataProtectionCard(isAdmin),
    isAdmin ? whatsappCard() : null,
    dataCard,
    isAdmin && me.hosted ? closeChurchCard() : null,
    h('div', { class: 'card' }, h('h2', {}, 'Links for organisers'),
      links.map(([label, path]) => {
        const link = `${location.origin}${path}`;
        return h('div', { class: 'row', style: 'margin-bottom:0.4rem' }, h('strong', {}, label), h('a', { href: link, target: '_blank' }, link),
          h('button', { class: 'small', onclick: () => copyText(link) }, 'Copy'));
      })),
  );
}

/** Download the whole church: asks for the password again (docs/gdpr-plan.md, C7). */
function exportForm() {
  const password = h('input', { type: 'password', autocomplete: 'current-password' });
  const without = h('input', { type: 'checkbox' });
  const btn = h('button', { type: 'submit' }, 'Download a copy');
  const form = h('form', {},
    h('div', { class: 'grid' }, field('Your password', password)),
    h('label', { class: 'check' }, without, "Leave out staff passwords (they'll need new ones wherever it runs)"),
    btn);
  form.addEventListener('submit', busy(btn, async () => {
    const res = await fetch('/api/export', {
      method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ password: password.value, without_passwords: without.checked }),
    });
    if (!res.ok) throw new ApiError(res.status, await res.json().catch(() => null));
    const name = (res.headers.get('Content-Disposition') || '').match(/filename="([^"]+)"/);
    const url = URL.createObjectURL(await res.blob());
    const a = h('a', { href: url, download: name ? name[1] : 'roomlog.db' });
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    password.value = '';
  }));
  return form;
}

/** New terms of service / DPA for a hosted church's admin to accept (docs/gdpr-plan.md, A3). */
function termsBanner(t) {
  const links = t.links || {};
  const doc = (url, label) => (url ? h('a', { href: url, target: '_blank' }, label) : label);
  const btn = h('button', { class: 'small' }, 'Accept for the church');
  btn.addEventListener('click', busy(btn, async () => {
    await POST('/api/terms/accept');
    me.terms_to_accept = null;
    toast('Thank you');
    route();
  }));
  return h('span', {}, 'Please accept the ', doc(links.terms_url, 'terms of service'), ' and ',
    doc(links.dpa_url, 'data processing agreement'), ` (version ${t.version}) on behalf of the church. `, btn);
}

/** Settings → Data protection (docs/gdpr-plan.md, A1). */
async function dataProtectionCard(isAdmin) {
  const p = await GET('/api/settings/data-protection');
  const input = (v, attrs = {}) => h('input', { value: v ?? '', disabled: !isAdmin, ...attrs });
  const f = {
    controller: input(p.controller, { placeholder: churchName }),
    contact_email: input(p.contact_email, { type: 'email', placeholder: 'e.g. office@church.org' }),
    officer: input(p.officer, { placeholder: 'If you have one' }),
    notice_url: input(p.notice_url, { type: 'url', placeholder: 'https://… (leave empty to use the one RoomLog writes)' }),
    notice_text: h('textarea', { disabled: !isAdmin, placeholder: 'e.g. Registered charity number 1234567' }),
    retention_months: input(p.retention_months, { type: 'number', min: 1, max: 72 }),
    audit_months: input(p.audit_months, { type: 'number', min: 6, max: 36 }),
  };
  f.notice_text.value = p.notice_text;
  const save = h('button', { class: 'primary', type: 'submit' }, 'Save');
  const form = h('form', { class: 'card', id: 'data-protection' },
    h('h2', {}, 'Data protection'),
    h('p', { class: 'muted' }, 'The church decides how people\'s details are used, and RoomLog does the rest: a privacy notice, removing details when they\'re no longer needed, and letting people see, correct, download and delete their own.'),
    h('div', { class: 'grid' },
      field('Organisation name', f.controller, { hint: 'Your legal name, if it differs from the church name' }),
      field('Contact email for data questions', f.contact_email, { required: me.hosted, hint: 'Shown in the privacy notice. Whoever hosts RoomLog also uses it to reach you.' }),
      field('Data protection officer', f.officer),
      field('Your own privacy notice', f.notice_url)),
    field('Extra text for the privacy notice', f.notice_text),
    h('div', { class: 'grid' },
      field("Remove organisers' details after (months)", f.retention_months, { hint: 'After the request ends. The record that a room or equipment was used is kept, without anyone\'s details.' }),
      field('Keep the activity log for (months)', f.audit_months)),
    h('p', {}, h('a', { href: '/privacy', target: '_blank' }, 'See the privacy notice'),
      isAdmin ? [' · ', h('a', { href: '/admin/data-requests', 'data-link': true }, 'Data requests'), ' (someone asks what you hold about them, or to delete it)'] : null),
    isAdmin ? save : needsRoleNote('admin'));
  form.addEventListener('submit', busy(save, async () => {
    const body = Object.fromEntries(Object.entries(f).map(([k, el]) => [k, el.type === 'number' ? +el.value : el.value]));
    await PUT('/api/settings/data-protection', body);
    await loadInfo();
    me.needs_dp_contact = false;
    toast('Saved');
  }));
  return form;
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
    return [title, h('p', {}, 'RoomLog can send staff a WhatsApp message about each new request, so they can approve or decline it there, and keep organisers posted.')];
  }
  const s = o.settings;
  const hp = o.helper || {};
  const bp = o.business || {};
  const chosen = o.provider || s.provider || (o.unofficial_available ? 'unofficial' : 'business');

  // --- Unofficial helper status (only shown for that connection) ---
  let helperStatus;
  if (!o.unofficial_available) {
    helperStatus = h('div', { class: 'banner warn' }, "The unofficial helper isn't running on this server. It needs the WhatsApp helper next to a self-hosted RoomLog hosting one church: see whatsapp-helper/README.md. The official connection below works anywhere.");
  } else if (!hp.ok) {
    helperStatus = h('div', { class: 'banner bad' }, `Can't reach the WhatsApp helper: ${hp.error || 'no answer'}`);
  } else if (hp.logged_in) {
    helperStatus = h('div', { class: 'banner ok' }, `Linked to +${hp.phone}, connected.`);
  } else if (hp.linked) {
    helperStatus = h('div', { class: 'banner warn' }, `Linked to +${hp.phone}, but not connected right now. It reconnects by itself; if this lasts, check the phone has internet.`);
  } else if (hp.waiting_for_scan) {
    helperStatus = h('div', { class: 'banner info' },
      h('p', {}, h('strong', {}, "Link RoomLog's WhatsApp number. "),
        'On the phone with that number, open WhatsApp → Settings → Linked devices → Link a device, and scan this code:'),
      h('img', { src: `/api/whatsapp/qr?t=${Date.now()}`, alt: 'Code to scan with WhatsApp', width: 240, height: 240, style: 'background:#fff;padding:8px;border-radius:6px' }),
      h('p', { class: 'small' }, 'The code changes every few seconds; this page keeps up.'));
  } else {
    helperStatus = h('div', { class: 'banner info' }, 'The helper is starting…');
  }

  // --- Official Business Platform status ---
  let businessStatus;
  if (!s.business_phone_number_id) {
    businessStatus = h('div', { class: 'banner info' }, 'Add your Meta credentials below. The step-by-step (Meta app, number, templates, webhook) is in docs/whatsapp-business.md.');
  } else if (bp.ok) {
    businessStatus = h('div', { class: 'banner ok' }, `Connected as ${bp.verified_name || 'your church'} (${bp.display_phone_number || s.business_phone_number_id})${bp.quality_rating ? `, quality ${bp.quality_rating}` : ''}.`);
  } else {
    businessStatus = h('div', { class: 'banner bad' }, `Meta refused those credentials: ${bp.error || 'no answer'}`);
  }

  const box = (checked) => h('input', { type: 'checkbox', checked });
  const providerUnofficial = h('input', { type: 'radio', name: 'wa-provider', value: 'unofficial', checked: chosen === 'unofficial' });
  const providerBusiness = h('input', { type: 'radio', name: 'wa-provider', value: 'business', checked: chosen === 'business' });
  const secret = (isSet, placeholder) => h('input', { type: 'password', value: '', autocomplete: 'off', placeholder: isSet ? 'Saved — leave blank to keep it' : placeholder });
  const f = {
    enabled: box(s.enabled), notify_bookings: box(s.notify_bookings), notify_loans: box(s.notify_loans),
    organiser_updates: box(s.organiser_updates),
    country_code: h('input', { value: s.country_code, inputmode: 'numeric', placeholder: '44', style: 'max-width:6rem' }),
    public_url: h('input', { value: s.public_url || location.origin, type: 'url' }),
    business_phone_number_id: h('input', { value: s.business_phone_number_id || '', inputmode: 'numeric', placeholder: 'e.g. 123456789012345' }),
    business_access_token: secret(s.business_access_token_set, 'System-user access token'),
    business_app_secret: secret(s.business_app_secret_set, 'App secret'),
    business_verify_token: secret(s.business_verify_token_set, 'Make one up; enter it in Meta too'),
    business_language: h('input', { value: s.business_language || 'en_GB', style: 'max-width:8rem' }),
    business_api_version: h('input', { value: s.business_api_version || 'v21.0', style: 'max-width:8rem' }),
    business_template_notification: h('input', { value: s.business_template_notification || 'roomlog_notification' }),
    business_template_approval: h('input', { value: s.business_template_approval || 'roomlog_approval_request' }),
    business_template_ask: h('input', { value: s.business_template_ask || 'roomlog_manage_less_request' }),
    business_clear_secrets: box(false),
  };
  const unofficialSection = h('div', { style: chosen === 'unofficial' ? '' : 'display:none' },
    h('p', { class: 'muted small' }, 'Free, but unofficial: WhatsApp could block the number. Use a number just for RoomLog, never the office\'s main one. Everything can always be decided here as well.'),
    helperStatus);
  const businessSection = h('div', { style: chosen === 'business' ? '' : 'display:none' },
    h('p', { class: 'muted small' }, 'The official connection. Meta charges per template message sent outside a 24-hour window after someone messages your number; replies and approvals work the same. Your credentials are stored in this church\'s database and never shown again.'),
    businessStatus,
    h('div', { class: 'grid', style: 'margin-top:0.7rem' },
      field('Phone number ID', f.business_phone_number_id, { hint: 'Meta\'s ID for the sender number (WhatsApp Manager → Phone numbers), not the number itself' }),
      field('Access token', f.business_access_token, { hint: 'A permanent system-user token with whatsapp_business_messaging' }),
      field('App secret', f.business_app_secret, { hint: 'Meta app → Settings → Basic. Used to check Meta\'s webhooks really come from Meta' }),
      field('Webhook verify token', f.business_verify_token, { hint: 'Any secret you make up, entered the same in Meta' }),
      field('Template language', f.business_language, { hint: 'Exactly as the templates were created, e.g. en_GB' }),
      field('API version', f.business_api_version, { hint: 'e.g. v21.0' }),
      field('Notification template', f.business_template_notification, { hint: 'Utility template with one {{1}} body parameter' }),
      field('Approval template', f.business_template_approval, { hint: 'Utility template, {{1}} plus Approve / Decline quick-reply buttons' }),
      field('“Manage with less” template', f.business_template_ask, { hint: 'Utility template, {{1}} plus “Yes, that\'s fine” / “No, sorry” buttons' })),
    h('p', { class: 'small' }, 'Webhook for Meta (subscribe to “messages”): ', h('code', {}, `${location.origin}/api/whatsapp/business/events`)),
    h('label', { class: 'check' }, f.business_clear_secrets, 'Remove the saved Meta secrets when saving'));
  const showProvider = () => {
    unofficialSection.style.display = providerBusiness.checked ? 'none' : '';
    businessSection.style.display = providerBusiness.checked ? '' : 'none';
  };
  providerUnofficial.addEventListener('change', showProvider);
  providerBusiness.addEventListener('change', showProvider);

  const save = h('button', { class: 'primary', type: 'submit' }, 'Save');
  const form = h('form', {},
    h('p', {}, h('strong', {}, 'How RoomLog sends WhatsApp messages')),
    h('label', { class: 'check' }, providerUnofficial, h('span', {}, h('strong', {}, 'Unofficial helper'), ' — free, links a spare number like WhatsApp Web (this server, one church only)')),
    h('label', { class: 'check' }, providerBusiness, h('span', {}, h('strong', {}, 'WhatsApp Business Platform (official)'), ' — Meta Cloud API with your church\'s own number and credentials')),
    unofficialSection,
    businessSection,
    h('label', { class: 'check', style: 'margin-top:0.7rem' }, f.enabled, h('strong', {}, 'Send WhatsApp messages')),
    h('div', { style: 'margin-left:1.6rem' },
      h('label', { class: 'check' }, f.notify_bookings, 'New room booking requests, to staff with the "Room bookings" role'),
      h('label', { class: 'check' }, f.notify_loans, 'New equipment loan requests, to staff with the "AV & loans" role'),
      h('label', { class: 'check' }, f.organiser_updates, 'Offer organisers updates when their request is decided')),
    h('div', { class: 'grid', style: 'margin-top:0.7rem' },
      field('Country code', f.country_code, { hint: 'Used for numbers written without one, e.g. 44 turns 07700 900123 into +44 7700 900123' }),
      field("RoomLog's address", f.public_url, { hint: 'For links in messages' })),
    h('p', { class: 'muted small' }, 'Staff get messages once they add their number and tick "Message me" under Your account (or an admin does, under Users). ',
      'When a request can simply be approved they get Approve / Decline buttons (a poll with the helper); otherwise a link to decide here.'),
    save);
  form.addEventListener('submit', busy(save, async () => {
    const payload = {
      enabled: f.enabled.checked,
      provider: providerBusiness.checked ? 'business' : 'unofficial',
      notify_bookings: f.notify_bookings.checked,
      notify_loans: f.notify_loans.checked,
      organiser_updates: f.organiser_updates.checked,
      country_code: f.country_code.value.trim(),
      public_url: f.public_url.value.trim(),
      business_phone_number_id: f.business_phone_number_id.value.trim(),
      business_language: f.business_language.value.trim(),
      business_api_version: f.business_api_version.value.trim(),
      business_template_notification: f.business_template_notification.value.trim(),
      business_template_approval: f.business_template_approval.value.trim(),
      business_template_ask: f.business_template_ask.value.trim(),
      business_clear_secrets: f.business_clear_secrets.checked,
    };
    for (const k of ['business_access_token', 'business_app_secret', 'business_verify_token']) {
      if (f[k].value.trim()) payload[k] = f[k].value.trim();
    }
    await PUT('/api/whatsapp/settings', payload);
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
  const unlink = o.unofficial_available && hp.linked ? h('button', { class: 'small danger' }, 'Unlink this number') : null;
  if (unlink) unlink.addEventListener('click', busy(unlink, async () => {
    if (!confirm('Unlink the WhatsApp number from RoomLog? Messages stop until a number is linked again.')) return;
    await POST('/api/whatsapp/unlink');
    toast('Unlinked');
    setTimeout(reload, 3000);
  }));
  const retry = o.failed ? h('button', { class: 'small' }, `Try ${o.failed} failed again`) : null;
  if (retry) retry.addEventListener('click', busy(retry, async () => { await POST('/api/whatsapp/retry', {}); reload(); }));

  const STATUS = { pending: ['pending', 'waiting'], sent: ['approved', 'sent'], failed: ['declined', 'failed'] };
  const PROVIDER = { business: 'official', unofficial: 'unofficial' };
  const recent = o.recent.length ? h('div', { class: 'table-wrap', style: 'margin-top:1rem' },
    h('h3', {}, 'Recent messages'),
    h('table', {},
      h('thead', {}, h('tr', {}, ['When', 'To', 'Message', 'Status'].map((t) => h('th', {}, t)))),
      h('tbody', {}, o.recent.map((m) => {
        const [cls, label] = STATUS[m.status] || ['', m.status];
        return h('tr', {},
          h('td', { class: 'small' }, fmtDT(`${m.sent_at || m.created_at}Z`)),
          h('td', { class: 'small' }, m.to_phone),
          h('td', { class: 'small' }, m.poll ? h('span', { class: 'pill' }, 'buttons') : null,
            m.provider ? h('span', { class: 'pill' }, PROVIDER[m.provider] || m.provider) : null,
            m.body.length > 120 ? `${m.body.slice(0, 120)}…` : m.body,
            m.answer ? h('div', {}, h('strong', {}, `Answer: ${m.answer}`)) : null),
          h('td', {}, h('span', { class: `badge ${cls}` }, label),
            m.last_error ? h('div', { class: 'muted small' }, m.last_error) : null));
      })))) : null;

  return [title,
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
    myDetails(),
    myTwoFactor(),
    myDevices(),
    me.whatsapp_on ? myWhatsApp() : null,
    myInformation());
}

/** Recovery codes, shown once. */
function showRecoveryCodes(codes) {
  return h('div', { class: 'banner info' }, 'Your recovery codes. Keep them somewhere safe: each one gets you in once if you lose your phone.',
    h('p', {}, h('code', {}, codes.join('  '))),
    h('button', { class: 'small', type: 'button', onclick: () => copyText(codes.join('\n')) }, 'Copy'));
}

/** Two-factor sign-in with an authenticator app (docs/gdpr-plan.md, C5). */
function myTwoFactor() {
  const box = h('div', { id: 'two-factor', style: 'margin-top:1rem' });
  const password = () => h('input', { type: 'password', autocomplete: 'current-password' });
  const show = () => {
    if (me.two_factor) {
      const pw = password();
      const code = h('input', { autocomplete: 'one-time-code', inputmode: 'numeric' });
      const off = h('button', { type: 'button', class: 'danger' }, 'Turn off');
      off.addEventListener('click', busy(off, async () => {
        await POST('/api/me/2fa/off', { password: pw.value, code: code.value });
        me.two_factor = false;
        toast('Two-factor sign-in is off');
        show();
      }));
      const fresh = h('button', { type: 'button' }, 'New recovery codes');
      const out = h('div');
      fresh.addEventListener('click', busy(fresh, async () => {
        const r = await POST('/api/me/2fa/recovery', { password: pw.value, code: code.value });
        pw.value = code.value = '';
        out.replaceChildren(showRecoveryCodes(r.recovery_codes));
      }));
      box.replaceChildren(h('h3', {}, 'Two-factor sign-in'),
        h('p', {}, 'On: you log in with your password and a code from your authenticator app.'),
        h('div', { class: 'grid' }, field('Your password (to change this)', pw),
          field('Code from your app', code, { hint: 'Or one of your recovery codes' })),
        h('div', { class: 'row' }, fresh, off), out);
      return;
    }
    const start = h('button', { type: 'button' }, 'Set up two-factor sign-in');
    start.addEventListener('click', busy(start, async () => {
      const s = await POST('/api/me/2fa/setup');
      const code = h('input', { autocomplete: 'one-time-code', inputmode: 'numeric' });
      const confirmBtn = h('button', { class: 'primary', type: 'button' }, 'Turn on');
      const img = h('img', { src: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(s.qr_svg)}`, alt: 'QR code for your authenticator app', width: 200, height: 200 });
      confirmBtn.addEventListener('click', busy(confirmBtn, async () => {
        const r = await POST('/api/me/2fa/confirm', { code: code.value });
        me.two_factor = true;
        me.must_set_up_2fa = false;
        show();
        box.append(showRecoveryCodes(r.recovery_codes));
        showNav(location.pathname);
      }));
      box.replaceChildren(h('h3', {}, 'Two-factor sign-in'),
        h('p', {}, 'Scan this with an authenticator app (e.g. Google Authenticator, Microsoft Authenticator, 1Password), then enter the code it shows.'),
        img, h('p', { class: 'muted small' }, 'Or enter this key: ', h('code', {}, s.secret)),
        h('div', { class: 'grid' }, field('Code', code)), confirmBtn);
      code.focus();
    }));
    box.replaceChildren(h('h3', {}, 'Two-factor sign-in'),
      h('p', { class: 'muted' }, 'Log in with a code from your phone as well as your password, so a stolen password isn\'t enough.'),
      start);
  };
  show();
  return box;
}

/** The devices you're logged in on (docs/gdpr-plan.md, C4). */
function myDevices() {
  const box = h('div', { style: 'margin-top:1rem' });
  const load = async () => {
    const list = await GET('/api/me/sessions');
    const others = h('button', { type: 'button' }, 'Log out everywhere else');
    others.addEventListener('click', busy(others, async () => {
      const r = await POST('/api/me/sessions/others');
      toast(`Logged out ${r.ended} other device${r.ended === 1 ? '' : 's'}`);
      load();
    }));
    box.replaceChildren(h('h3', {}, 'Where you\'re logged in'),
      h('p', { class: 'muted small' }, 'You\'re logged out after a week without using RoomLog on a device, and after 30 days in any case.'),
      h('ul', {}, list.map((s) => h('li', {}, s.device || 'A browser', s.this_device ? h('strong', {}, ' (this device)') : '',
        h('span', { class: 'muted small' }, ` · last used ${fmtDT(s.last_used || s.since)}`),
        s.this_device ? null : h('button', { class: 'small', type: 'button', onclick: busy(null, async () => { await DEL(`/api/me/sessions/${s.id}`); load(); }) }, 'Log out')))),
      list.length > 1 ? others : null);
  };
  load().catch((e) => toast(e.message, true));
  return box;
}

/** Staff correct their own name and email. */
function myDetails() {
  const name = h('input', { autocomplete: 'name', value: me.display_name });
  const email = h('input', { type: 'email', autocomplete: 'email', value: me.email || '' });
  const save = h('button', { type: 'submit' }, 'Save');
  const form = h('form', { style: 'margin-top:1rem' },
    h('h3', {}, 'Your details'),
    h('div', { class: 'grid' }, field('Your name', name, { required: true }), field('Email', email)),
    save);
  form.addEventListener('submit', busy(save, async () => {
    Object.assign(me, await PUT('/api/me', { display_name: name.value, email: email.value }));
    toast('Saved');
  }));
  return form;
}

/** Download your data, or delete your own account (docs/gdpr-plan.md, B3). */
function myInformation() {
  const password = h('input', { type: 'password', autocomplete: 'current-password' });
  const leave = (label, path, text, done) => {
    const b = h('button', { class: 'danger', type: 'button' }, label);
    b.addEventListener('click', busy(b, async () => {
      if (!password.value) throw new Error('Enter your password first');
      if (!confirm(text)) return;
      await POST(path, { password: password.value });
      me = null;
      alert(done);
      navigate('/', true);
    }));
    return b;
  };
  return h('div', { style: 'margin-top:1rem' },
    h('h3', {}, 'Your information'),
    h('p', { class: 'muted' }, "Download a copy of everything RoomLog holds about you: your account, the devices you're logged in on, and the requests you approved or declined."),
    h('a', { class: 'btn', href: '/api/me/data', download: '' }, 'Download my data'),
    h('details', { style: 'margin-top:1rem' },
      h('summary', {}, 'Delete your account'),
      h('p', { class: 'muted' }, 'Deleting removes your account; requests you decided then show "Former staff member". If you only want a break, ask an admin to turn your login off instead.'),
      h('div', { class: 'grid' }, field('Your password', password)),
      h('div', { class: 'row' },
        leave('Delete my account', '/api/me/delete', 'Delete your account for good? This can\'t be undone.', 'Your account has been deleted.'))));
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
    const reset2fa = h('input', { type: 'checkbox' });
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
        h('p', { class: 'muted small' }, 'Everyone can see the whole console and edit rooms, groups and church events.')),
      whatsapp ? h('div', { class: 'field' }, h('label', { class: 'check' }, whatsapp,
        'Message them on WhatsApp about new requests their roles can decide')) : null,
      h('div', { class: 'field' }, h('label', { class: 'check' }, active, 'Account active (untick to block login)')),
      u.two_factor ? h('div', { class: 'field' }, h('label', { class: 'check' }, reset2fa,
        'Turn off their two-factor sign-in (they lost their phone and recovery codes; they can set it up again)')) : null,
      h('div', { class: 'row' }, save, h('button', { type: 'button', onclick: () => editor.replaceChildren() }, 'Cancel'),
        isNew || u.id === me.id ? null : h('span', { class: 'spacer' }),
        isNew || u.id === me.id ? null : h('button', { type: 'button', class: 'danger', onclick: busy(null, async () => {
          if (!confirm(`Delete ${u.display_name}'s account? (Untick "active" instead to keep their name on past decisions.)`)) return;
          await DEL(`/api/users/${u.id}`);
          toast('Deleted');
          route();
        }) }, 'Delete')));
    form.addEventListener('submit', busy(save, async () => {
      const body = {
        username: username.value, display_name: display.value, email: email.value, password: password.value,
        active: active.checked, roles: roleBoxes.filter(([, b]) => b.checked).map(([r]) => r),
        reset_2fa: reset2fa.checked,
        // Kept as they are when WhatsApp is off and the fields aren't shown.
        phone: phone ? phone.value : (u.phone || ''), whatsapp: whatsapp ? whatsapp.checked : !!u.whatsapp,
      };
      if (isNew) await POST('/api/users', body); else await PUT(`/api/users/${u.id}`, body);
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
        h('td', {}, u.active ? '' : h('span', { class: 'badge cancelled' }, 'disabled'),
          u.two_factor ? h('span', { class: 'pill' }, 'two-factor') : null)))))),
    h('p', {}, h('a', { href: '/admin/activity', 'data-link': true }, 'Activity log'), ': logins and changes to accounts and settings.'),
  );
}

/**
 * Settings → Data requests (docs/gdpr-plan.md, B4): for people who can't use
 * the self-service pages (group contacts, lost links, letters).
 */
async function pageDataRequests() {
  const q = h('input', { type: 'search', placeholder: 'Email address, phone number or name', autocomplete: 'off' });
  const results = h('div');
  const find = h('button', { class: 'primary', type: 'submit' }, 'Find');
  const form = h('form', { class: 'row' }, q, find);
  let found = [];
  let boxes = [];
  const chosen = () => boxes.filter(([, b]) => b.checked).map(([f]) => `${f.kind}:${f.id}`);
  const show = () => {
    boxes = found.map((f) => [f, h('input', { type: 'checkbox', checked: true, disabled: !!f.erase_blocked })]);
    const act = (label, cls, fn) => {
      const b = h('button', { class: cls, type: 'button' }, label);
      b.addEventListener('click', busy(b, fn));
      return b;
    };
    const download = act('Download a copy', '', async () => {
      const res = await fetch('/api/data-requests/export', {
        method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ q: q.value, items: chosen() }),
      });
      if (!res.ok) throw new ApiError(res.status, await res.json().catch(() => null));
      saveJson(`roomlog-data-request-${isoDate(new Date())}.json`, await res.json());
      toast('Check it for anything about other people (e.g. in staff notes) before sending it');
    });
    const erase = act('Erase', 'danger', async () => {
      if (!confirm(`Erase the ${chosen().length} records ticked? Requests keep their room and dates but lose everything about the person; accounts are deleted; group contacts are removed. This can't be undone.`)) return;
      const r = await POST('/api/data-requests/erase', { q: q.value, items: chosen() });
      toast(`Erased ${r.erased} records`);
      search();
    });
    const pause = act('Pause', '', async () => { await POST('/api/data-requests/pause', { q: q.value, items: chosen(), paused: true }); search(); });
    const resume = act('Resume', '', async () => { await POST('/api/data-requests/pause', { q: q.value, items: chosen(), paused: false }); search(); });
    const hold = act('Keep past the usual time…', '', async () => {
      const reason = prompt('Why must these be kept longer (e.g. a legal claim)? Leave empty to stop keeping them.');
      if (reason === null) return;
      await POST('/api/data-requests/hold', { q: q.value, items: chosen(), reason });
      search();
    });
    results.replaceChildren(
      found.length === 0 ? h('p', { class: 'muted' }, 'Nothing found.') : [
        h('div', { class: 'card table-wrap' }, h('table', {},
          h('thead', {}, h('tr', {}, ['', 'Record', 'Matched', 'Status'].map((t) => h('th', {}, t)))),
          h('tbody', {}, boxes.map(([f, box]) => h('tr', {},
            h('td', {}, box),
            h('td', {}, f.kind === 'booking' ? h('a', { href: `/admin/bookings/${f.id}`, 'data-link': true }, f.label)
              : f.kind === 'loan' ? h('a', { href: `/admin/loans/${f.id}`, 'data-link': true }, f.label) : f.label,
              f.erase_blocked ? h('div', { class: 'muted small' }, f.erase_blocked) : null),
            h('td', { class: 'small' }, f.matched.join(', ')),
            h('td', { class: 'small' }, [f.status, f.paused ? 'paused' : '', f.held ? `kept: ${f.held}` : ''].filter(Boolean).join(' · '))))))),
        h('div', { class: 'row' }, download, erase, pause, resume, hold)],
    );
  };
  const search = async () => {
    found = await GET(`/api/data-requests?q=${encodeURIComponent(q.value)}`);
    show();
  };
  form.addEventListener('submit', busy(find, search));
  render(
    h('div', { class: 'row' }, h('a', { href: '/admin/settings', 'data-link': true }, '← Settings')),
    h('h1', {}, 'Data requests'),
    h('div', { class: 'card' },
      h('p', {}, 'When someone asks what you hold about them, to correct it or to delete it, you must answer within a month. Organisers can do most of this themselves from their request\'s page; use this for everyone else (group contacts, people who lost their link, requests by letter or email).'),
      h('p', {}, 'Pause when someone asks you to stop using their details for a while without deleting them: while you check a correction, while you consider an objection, or when they need the details kept for a claim. Staff then can\'t see them or decide the request until you resume it. "Keep past the usual time" stops the automatic clean-up removing them, e.g. during a dispute.'),
      h('p', { class: 'muted small' }, 'Check it\'s really them first, e.g. by replying to the email address you hold. Everything done here is recorded in the activity log, without the search.')),
    form, results);
  q.focus();
}

/** Settings → Close this church (hosted only, docs/gdpr-plan.md, B7). */
function closeChurchCard() {
  const password = h('input', { type: 'password', autocomplete: 'current-password' });
  const name = h('input', { autocomplete: 'off', placeholder: churchName });
  const btn = h('button', { class: 'danger', type: 'submit' }, 'Close this church');
  const form = h('form', { class: 'card' },
    h('h2', {}, 'Close this church'),
    h('p', {}, 'Stops your RoomLog straight away, and deletes everything 30 days later: all rooms, bookings, loans, accounts and the copies kept for safety. Download the church\'s data first if you want to keep it. To change your mind within the 30 days, contact whoever hosts RoomLog for you.'),
    h('div', { class: 'grid' }, field(`Type the church's name (${churchName}) to confirm`, name), field('Your password', password)),
    btn);
  form.addEventListener('submit', busy(btn, async () => {
    if (!confirm(`Close ${churchName}? Nobody will be able to use it, and it will be deleted in 30 days.`)) return;
    const r = await POST('/api/church/close', { password: password.value, name: name.value });
    me = null;
    render(h('h1', {}, `${churchName} is closed`),
      h('div', { class: 'card' }, h('p', {}, `It will be deleted on ${fmtDate(r.delete_after)}. Until then, whoever hosts RoomLog for you can reopen it.`)));
  }));
  return form;
}

/** Settings → Activity: what accounts did (docs/gdpr-plan.md, C2). */
async function pageActivity() {
  const rows = [];
  const body = h('tbody');
  const more = h('button', {}, 'Older');
  const load = async () => {
    const before = rows.length ? rows[rows.length - 1].id : null;
    const page = await GET(`/api/audit${before ? `?before=${before}` : ''}`);
    rows.push(...page);
    body.append(...page.map((r) => h('tr', {},
      h('td', { class: 'small' }, new Date(r.at).toLocaleString()),
      h('td', {}, r.who), h('td', {}, r.action),
      h('td', { class: 'small' }, [r.target, r.detail].filter(Boolean).join(' · ')),
      h('td', { class: 'muted small' }, r.client))));
    more.hidden = page.length < 100;
  };
  more.addEventListener('click', busy(more, load));
  await load();
  render(
    h('div', { class: 'row' }, h('a', { href: '/admin/users', 'data-link': true }, '← Staff accounts')),
    h('h1', {}, 'Activity log'),
    h('p', { class: 'muted' }, 'Logins, and changes to accounts, settings and people\'s data. It never records anyone\'s details, only what was done. Addresses are shortened. Entries are removed after the time set under Settings → Data protection.'),
    h('div', { class: 'card table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, ['When', 'Who', 'What', 'About', 'From'].map((t) => h('th', {}, t)))), body)),
    more);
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
