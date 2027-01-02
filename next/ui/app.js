const paths = {
  grid: 'M3 3h7v7H3z M14 3h7v7h-7z M3 14h7v7H3z M14 14h7v7h-7z',
  clock: 'M3 11a9 9 0 1 1 2 7 M3 4v7h6 M12 7v5l4 2',
  help: 'M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0 M9.5 9a2.5 2.5 0 1 1 4 2c-1 .65-1.5 1.2-1.5 2 M12 16.5h.01',
  plus: 'M12 5v14 M5 12h14',
  minus: 'M5 12h14',
  x: 'M6 6l12 12 M18 6 6 18',
  tick: 'M4.5 12.5 10 18 20 6',
  checked: 'M21 10v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h10 M8 11l4 4L21 4',
  double: 'M2 12l5 5 10-11 M11 16l2 2L23 7',
  cube: 'M12 2 2.7 7v10l9.3 5 9.3-5V7z M3 7l9 5 9-5 M12 12v10',
  search: 'M17 10.5a6.5 6.5 0 1 1-13 0 6.5 6.5 0 0 1 13 0 M16 16l5 5',
  down: 'M6 9l6 6 6-6',
  right: 'M9 6l6 6-6 6',
  arrow: 'M4 12h16 M14 6l6 6-6 6',
  file: 'M14 3H5v18h14V8z M14 3v5h5 M8 12h8 M8 16h5',
  download: 'M12 3v12 M7 10l5 5 5-5 M4 16v5h16v-5',
  turn: 'M3 12a9 9 0 1 1 2 6 M3 5v7h7',
  undo: 'M4 10h10a6 6 0 0 1 6 6v3 M9 5l-5 5 5 5',
  copy: 'M8 8h12v13H8z M15 5V3H4v13h1',
  disk: 'M4 4h13l3 3v13H4z M8 4v6h8V4 M8 20v-6h8v6',
  list: 'M8 6h13 M8 12h13 M8 18h13 M3 6h.5 M3 12h.5 M3 18h.5',
  fit: 'M10 3h4v4h4v4h3v4h-3v6H6v-6H3v-4h3V7h4z',
}
const svg = (k) =>
  `<svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><path d="${paths[k]}"/></svg>`
const icon = (k) => `<i>${svg(k)}</i>`

Object.assign(paths, {
  shelves: 'M3 4h4v16H3z M10 4h3v16h-3z M15 5l4-1 3 15-4 1z',
  stock: 'M12 2L2 7l10 5 10-5z M2 12l10 5 10-5 M2 17l10 5 10-5',
  farm: 'M6 9V3h12v6 M6 17H3V9h18v8h-3 M6 14h12v7H6z M17 11h1',
  today: 'M3 5h18v16H3z M3 10h18 M7 3v4 M17 3v4 M8 15l3 3 5-5',
  sliders: 'M3 6h5m4 0h9M3 17h10m4 0h4 M8 4h4v4H8z M13 15h4v4h-4z',
  pen: 'M3 21l5-1L21 7l-4-4L4 16z M14 6l4 4',
  more: 'M5 12h.4M12 12h.4M19 12h.4',
})
const $ = (s) => document.querySelector(s),
  $$ = (s) => Array.from(document.querySelectorAll(s))
const esc = (s) =>
  String(s ?? '').replace(
    /[&<>"']/g,
    (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]
  )
const clone = structuredClone.bind(window),
  uid = () => crypto.randomUUID(),
  entries = Object.entries,
  values = Object.values
const btn = (action, label, c = 'outline', symbol = '', attrs = '') =>
  `<button type="button" data-act="${esc(action)}" class="${c}" ${attrs}>${symbol ? icon(symbol) : ''}${esc(label)}</button>`
const tool = (action, label, symbol) =>
  btn(action, '', 'icon', symbol, `aria-label="${esc(label)}" title="${esc(label)}"`)
const tick = (name, label, checked = false, attr = '') =>
  `<label class="tick"><input type="checkbox" name="${esc(name)}" ${checked ? 'checked' : ''} ${attr}>${esc(label)}</label>`
const field = (name, label, value = '', type = 'text', attr = '') =>
  `<label class="field">${esc(label)}<input type="${type}" name="${esc(name)}" value="${esc(value)}" ${attr}></label>`
const area = (name, label, value = '', attr = '') =>
  `<label class="field">${esc(label)}<textarea name="${esc(name)}" ${attr}>${esc(value)}</textarea></label>`
const opts = (rows, value) =>
  rows
    .map((o) => {
      const [k, v] = Array.isArray(o) ? o : [o, o]
      return `<option value="${esc(k)}" ${String(k) === String(value) ? 'selected' : ''}>${esc(v)}</option>`
    })
    .join('')
const select = (name, label, rows, value, attr = '') =>
  `<label class="field">${esc(label)}<select name="${esc(name)}" ${attr}>${opts(rows, value)}</select></label>`
// Journal replay checks the original receipt text, including older count labels.
function receiptLabel({ message }) {
  const layout = /^Published (\d+) plates$/.exec(message)
  if (layout)
    return Number(layout[1]) === 0 ? 'Plate layout cleared' : 'Saved ' + plural(Number(layout[1]), 'plate')
  return message.replace(/^Assigned 1 copies to /, 'Assigned 1 copy to ')
}
const plural = (n, word, many = word + 's') => n + ' ' + (n === 1 ? word : many),
  nice = (s) => s.charAt(0).toUpperCase() + s.slice(1).replaceAll('_', ' ')
const badge = (s, c = '') => `<span class="tag ${c}">${esc(s)}</span>`
const title = (name, actions = '', kicker = '') =>
  `<div class="row title"><div class="grow">${kicker ? `<div class="eyebrow">${esc(kicker)}</div>` : ''}<h1>${esc(name)}</h1></div>${actions}</div>`
const block = (heading, body, actions = '', style = '') =>
  `<section class="panel ${style}"><div class="row"><h2 class="grow">${esc(heading)}</h2>${actions}</div>${body}</section>`
const empty = (s, b = '') => `<div class="empty"><p>${esc(s)}</p>${b}</div>`
const logo = `<span class="brand"><svg width="32" height="34" viewBox="0 0 32 34" fill="currentColor" aria-hidden="true"><path d="M16 0 32 8.5 16 17 0 8.5ZM0 12l16 8.5L32 12v6L16 26.5 0 18ZM0 21.5l14 7.4V34L0 27Z"/></svg>Print Partner</span>`
const dialog = $('dialog'),
  main = $('#main'),
  actions = {},
  pages = {},
  local = {}
const model = (p, w = 96, h = w) =>
  `<canvas width="${w}" height="${h}" role="img" aria-label="${esc(p.name)} model" data-hash="${esc(p.hash)}" data-color="${esc(p.color)}"></canvas>`
const date = (ms) => new Date(ms).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })
const today = () => {
  const d = new Date()
  return new Date(+d - d.getTimezoneOffset() * 60000).toISOString().slice(0, 10)
}
const accept = (b) => b?.revisions.at(-1)?.plan,
  working = (b) => b?.draft || accept(b),
  verified = (u) => ['verified', 'fitted'].includes(u.mark)
const bytes = (n) => (n > 1e6 ? (n / 1e6).toFixed(1) + ' MB' : Math.ceil(n / 1024) + ' KB')
const formValues = (f) => Object.fromEntries(new FormData(f))
let S,
  estimates,
  nextSteps,
  me,
  view = 'builds',
  key = '',
  tab = '',
  stream,
  submit,
  versionHint = 0,
  busy = 0,
  toastTimer,
  epoch = 0,
  setup = new URLSearchParams(location.hash.slice(1)).get('setup')
let browserTicket = new URLSearchParams(location.hash.slice(1)).get('open'),
  desktopEvents
const launchedDesktop = new URLSearchParams(location.hash.slice(1)).get('desktop') === '1'
if (setup || browserTicket || launchedDesktop) history.replaceState(null, '', '/')
function notice(message, extra = '', bad = false) {
  clearTimeout(toastTimer)
  $('#notice').innerHTML = message
    ? `<div class="notice row ${bad ? 'bad' : ''}"><span class="grow">${esc(message)}</span>${extra}${tool('clear', 'Dismiss', 'x')}</div>`
    : ''
  if (!bad) toastTimer = setTimeout(() => notice(''), 8000)
}
function fail(err) {
  const msg =
    err instanceof TypeError && /fetch/i.test(err.message)
      ? 'Connection lost. Check the workshop before saving again.'
      : err.message
  if (err.status === 401 && me) {
    clearSession()
    start().catch(fail)
    return
  }
  const saved = err.status === 409 ? btn('reload', 'Review saved copy', 'link', 'turn') : ''
  if (dialog.open && $('#error')) {
    $('#error').innerHTML = esc(msg) + saved
    $('#error').scrollIntoView({ block: 'nearest' })
  } else notice(msg, saved, true)
}
let offline = false
const offlineText = 'Offline. Changes require a connection to your workshop.'
function showConnection() {
  const saved = $('#saved')
  if (saved) {
    if (offline) saved.textContent = 'Offline'
    else if (saved.textContent === 'Offline')
      saved.textContent = local.edits ? 'Unsaved' : owner() ? 'Saved' : 'Read only'
  }
  for (const n of $$('[data-blocked-offline]')) {
    if (offline) continue
    n.disabled = false
    n.removeAttribute('aria-describedby')
    delete n.dataset.blockedOffline
  }
  if (!offline) return
  for (const n of $$(
    'dialog button[type=submit],#editor :is(input:not([name=filter]),textarea,select),[data-online]'
  )) {
    if (n.disabled) continue
    n.disabled = true
    n.dataset.blockedOffline = '1'
    n.setAttribute('aria-describedby', 'connection')
  }
}
function disconnected(isOffline) {
  if (!me || offline === isOffline) return
  offline = isOffline
  if (offline) farmUnavailable('Workshop offline')
  else if (stream && view === 'farm') refreshFarm().catch(fail)
  $('#connection').innerHTML = offline ? esc(offlineText) + ' ' + btn('reconnect', 'Reconnect', 'link') : ''
  $('dialog .offline')?.remove()
  if (dialog.open && offline) $('#error')?.insertAdjacentHTML('beforebegin', offlineWarning())
  showConnection()
}
const offlineWarning = () => (offline ? '<p class="offline" role="status">' + offlineText + '</p>' : '')
window.addEventListener('offline', () => disconnected(true))
window.addEventListener('online', () => {
  if (me && offline) connect()
})
actions.reconnect = () => connect()
async function api(path, body, raw = false, signal) {
  if (offline && body !== undefined) throw Error(offlineText)
  const o = { headers: { 'x-print-partner': '1' }, signal }
  if (body !== undefined) {
    o.method = 'POST'
    if (body instanceof FormData || body instanceof Blob || body instanceof Uint8Array) o.body = body
    else {
      o.headers['content-type'] = 'application/json'
      o.body = JSON.stringify(body)
    }
  }
  const r = await fetch('/api/' + path, o).catch((e) => {
    if (me && !signal?.aborted) disconnected(true)
    throw e
  })
  if (!r.ok) {
    const error = new Error(
      r.headers.get('content-type')?.includes('application/json')
        ? (await r.json()).error
        : (await r.text()).slice(0, 220) || 'Request failed'
    )
    error.status = r.status
    throw error
  }
  if (r.status === 204) return
  return raw ? r : r.json()
}
async function snapshot() {
  const prior = S,
    version = S?.version,
    request = (local.snapshotRequest = uid())
  const result = await api(
    S && local.instance
      ? 'state?since=' +
          version +
          '&instance=' +
          local.instance +
          '&stock=' +
          encodeURIComponent(local.stockAccount)
      : 'state'
  )
  if (result.state) {
    if (S && result.state.version === S.version && request !== local.snapshotRequest) return
    if (!S || result.state.version >= S.version || (prior === S && local.instance !== result.instance)) {
      S = result.state
      local.stockAccount = result.stock_account
      estimates = result.estimates
      nextSteps = result.next_steps
      local.instance = result.instance
    }
  } else if (S && S === prior && S.version === version && result.version === version + 1) {
    S.version = result.version
    S.history.push(result.history)
    Object.defineProperty(S.builds, result.key, {
      value: result.build,
      writable: true,
      configurable: true,
      enumerable: true,
    })
    if (result.estimate) estimates[result.key] = result.estimate
    nextSteps[result.key] = result.next_step
    if (result.farm) S.farm = result.farm
  } else if (S && result.version > S.version) {
    local.instance = null
    return snapshot()
  }
  if (S.version >= versionHint) $('#update').replaceChildren()
}
async function write(command, id = uid(), base = S.version) {
  busy++
  try {
    const rec = await api('command', { base, request: id, command })
    await snapshot()
    return rec
  } finally {
    busy--
    if (!busy && S && versionHint > S.version) pendingUpdate()
    else if (!busy && stockChanged()) refreshFromStream()
  }
}
async function commit(command, after, base = S.version) {
  const r = await write(command, uid(), base)
  closeModal()
  if (after) await after(r)
  else render()
  notice(receiptLabel(r))
  return r
}
function modal(name, content, save = '', fn = null, wide = false) {
  dialog.className = wide ? 'wide' : ''
  dialog.innerHTML = `<form><div class="row"><h2 class="grow" id="dialogTitle">${esc(name)}</h2>${tool('close', 'Close', 'x')}</div><div class="flow">${content}</div>${offlineWarning()}<div id="error" role="alert"></div>${save ? `<footer class="row">${btn('close', 'Cancel', 'plain')}<button type="submit" class="primary">${esc(save)}</button></footer>` : ''}</form>`
  submit = fn
  if (!dialog.open) dialog.showModal()
  if (offline) showConnection()
  dialog.scrollTop = 0
  ;(
    $('dialog [autofocus]') ||
    $('dialog input:not([disabled]), dialog textarea, dialog select,dialog button[type=submit]') ||
    $('dialog button')
  ).focus({ preventScroll: true })
  paint(dialog)
}
function closeModal() {
  dialog.close()
  dialog.replaceChildren()
  submit = null
  local.inspection = null
}
dialog.oncancel = (e) => {
  e.preventDefault()
  closeModal()
}
function ask(name, body, save, fn) {
  modal(name, `<p>${esc(body)}</p>`, save, fn)
}
async function act(node, fn) {
  if (node?.dataset.busy) return
  if (node) node.dataset.busy = 1
  try {
    await fn()
  } catch (e) {
    fail(e)
  } finally {
    if (node) delete node.dataset.busy
  }
}
// A held key or the second click of a double click must not confirm a new dialog.
document.addEventListener(
  'keydown',
  (e) => {
    if (
      e.repeat &&
      (e.key === 'Enter' || e.key === ' ') &&
      !e.target.closest('textarea,[contenteditable],input:not([type=submit])')
    ) {
      e.preventDefault()
      e.stopImmediatePropagation()
    }
  },
  true
)
document.addEventListener(
  'click',
  (e) => {
    if (e.detail > 1 && e.target.closest('button')) {
      e.preventDefault()
      e.stopImmediatePropagation()
    }
  },
  true
)
document.addEventListener('click', (e) => {
  const n = e.target.closest('[data-act]')
  if (!n) return
  const [name, ...args] = n.dataset.act.split(' ')
  act(n, () => actions[name](...args, { event: e, node: n }))
})
document.addEventListener('submit', (e) => {
  e.preventDefault()
  const f = e.target
  if (dialog.open && submit) act(f, () => submit(formValues(f), f))
  else if (f.id === 'signin') act(f, () => signIn(formValues(f)))
})
function clearSession() {
  desktopEvents?.close()
  stream?.close()
  stream = null
  disconnected(false)
  versionHint = 0
  stopCameras()
  me = S = estimates = nextSteps = null
  closeModal()
  notice('')
  $('#update').replaceChildren()
  $('header').replaceChildren()
  meshCache.clear()
  previews.clear()
  Object.keys(local).forEach((k) => delete local[k])
  sessionStorage.clear()
}
async function start() {
  if (browserTicket) {
    sessionStorage.setItem('openedOutsideApp', 'yes')
    const token = browserTicket
    browserTicket = null
    try {
      await api('redeem', token)
    } catch (e) {
      if (e.status !== 401) throw e
      notice('Browser link expired. Sign in to continue.')
    }
  }
  const result = await api('session')
  me = result.device
  local.desktop = !!result.desktop
  local.release = result.release
  if (launchedDesktop && local.desktop) {
    if (navigator.serviceWorker) {
      const registrations = await navigator.serviceWorker.getRegistrations()
      await Promise.all(registrations.map((r) => r.unregister()))
    }
    if (window.caches) {
      const keys = await caches.keys()
      await Promise.all(
        keys
          .filter((k) => k.startsWith('printpartner-') || k.startsWith('pp-next-'))
          .map((k) => caches.delete(k))
      )
    }
  }
  local.notify = localStorage.getItem('bedAlerts') === 'yes'
  if (!me) {
    login(result.setup)
    return
  }
  await snapshot()
  const [name, k, t] = location.hash.slice(1).split('/')
  route(name || S.settings.home || 'builds', k, t, true)
  if (local.desktop && owner() && !sessionStorage.getItem('openedOutsideApp')) {
    desktopEvents?.close()
    desktopEvents = new EventSource('/api/window')
    desktopEvents.onmessage = (e) => {
      if (e.data.startsWith('close-')) {
        const ready = !busy && !dialog.open && !local.edits
        if (ready) document.body.inert = true
        else fail(Error('Finish the current edit before closing.'))
        api('window', [e.data, ready]).catch((err) => {
          document.body.inert = false
          fail(err)
        })
        return
      }
      if (e.data === 'approved' || e.data === 'blocked') return
      if (e.data === 'expired') {
        document.body.inert = false
        return
      }
      window.focus()
      if (dialog.open || busy) return
      if (e.data === 'sharing') actions.sharing().catch(fail)
      if (e.data === 'browser') actions.browserLink().catch(fail)
      if (e.data === 'startup') actions.startup().catch(fail)
    }
  }
  connect()
}
function stockChanged() {
  return S && local.stockHint !== undefined && local.stockHint !== local.stockAccount
}
function pendingUpdate() {
  const message = stockChanged() ? 'Stock availability changed.' : 'New work was saved on another device.'
  $('#update').innerHTML = message + ' ' + btn('reload', 'Review saved copy', 'link')
}
function refreshFromStream() {
  if (!S || busy || (S.version >= versionHint && !stockChanged())) return
  if (dialog.open || local.edits || $('input:focus,textarea:focus,select:focus')) {
    pendingUpdate()
    return
  }
  snapshot().then(render).catch(fail)
}
dialog.addEventListener('close', () => {
  if (stockChanged() && !offline) refreshFromStream()
})
function connect() {
  stream?.close()
  stream = new EventSource('/api/changes')
  stream.onmessage = (e) => {
    versionHint = Number(e.data)
    if (e.lastEventId.startsWith('stock/')) local.stockHint = e.lastEventId.slice(6)
    refreshFromStream()
  }
  stream.onerror = async () => {
    if (!me) return
    disconnected(true)
    try {
      if (!(await api('session')).device) {
        clearSession()
        await start()
      }
    } catch (e) {
      if (e.status) fail(e)
    }
  }
  stream.onopen = () => {
    disconnected(false)
    if (S?.version >= versionHint) $('#update').replaceChildren()
  }
}
function login(first, pair = false) {
  main.innerHTML = `<section class="signin panel flow">${logo}<div><h1>${first ? 'Set up your workshop' : pair ? 'Pair this device' : 'Welcome back'}</h1><p>${first ? 'Your password protects this local library.' : pair ? 'Enter a code from Settings on the owner device.' : 'Sign in to continue your builds.'}</p></div>${first && !setup ? '<p class="warn">Open the private Open.html file in your data folder on the host to finish setup.</p>' : `<form class="flow" id="signin">${field('name', 'Device name', matchMedia('(max-width:640px)').matches ? 'Phone' : 'Desktop', 'text', 'required maxlength="64" autocomplete="off"')}${pair ? field('pair', 'Pairing code', '', 'text', 'required maxlength="6" pattern="[0-9]{6}" inputmode="numeric"') : field('password', first ? 'Choose a password (12 or more characters)' : 'Password', '', 'password', `required autocomplete="${first ? 'new' : 'current'}-password" minlength="12"`)}<button class="primary">${first ? 'Create workshop' : pair ? 'Connect' : 'Sign in'}</button></form>`}${first ? '' : btn(pair ? 'password' : 'pairLogin', pair ? 'Use a password' : 'Use a pairing code', 'link')}</section>`
}
async function signIn(data) {
  await api('login', setup ? { ...data, setup } : data)
  setup = null
  await start()
}
Object.assign(actions, {
  close: closeModal,
  clear: () => notice(''),
  password: () => login(false),
  pairLogin: () => login(false, true),
  logout: async () => {
    await api('logout', {})
    clearSession()
    history.replaceState(null, '', '/')
    await start()
  },
  reload: () =>
    ask(
      'Reopen saved copy?',
      'This closes the editor and replaces unsaved changes on this device.',
      'Reopen',
      () => location.reload()
    ),
  go: (v, k, t) => go(v, typeof k === 'string' ? k : '', typeof t === 'string' ? t : ''),
})

const nav = {
  builds: 'grid',
  today: 'today',
  all_production: 'cube',
  library: 'shelves',
  stock: 'stock',
  farm: 'farm',
  history: 'clock',
}
const enabled = (name, has = false) => S.settings.modules[name] ?? has
const owner = () => me?.access === 'owner'
function route(v, k = '', t = '', replace = false) {
  view = Object.hasOwn(pages, v) ? v : 'builds'
  key = k
  tab = t
  if (view === 'build' && !Object.hasOwn(S.builds, k)) {
    view = 'builds'
    key = tab = ''
  }
  if (view === 'build' && !tab) tab = accept(S.builds[k]) ? 'bench' : 'plan'
  closeModal()
  notice('')
  local.edits = null
  history[replace ? 'replaceState' : 'pushState'](
    null,
    '',
    '#' + [view, key, tab].map((s) => encodeURIComponent(s)).join('/')
  )
  render()
  scrollTo(0, 0)
  main.focus({ preventScroll: true })
  if (view === 'builds' && local.focus) {
    const row = $('[data-row="' + CSS.escape(local.focus) + '"] button')
    if (row) {
      scrollTo(0, local.y || 0)
      row.focus({ preventScroll: true })
      row.scrollIntoView({ block: 'nearest' })
    }
  }
}
async function go(...args) {
  if (view === 'builds' && args[0] === 'build') {
    local.focus = args[1]
    local.y = scrollY
  }
  await flushDraft()
  route(...args)
}
window.onpopstate = () => {
  if (me) go(...location.hash.slice(1).split('/')).catch(fail)
}
function render() {
  if (!S || !me) return
  stopCameras()
  epoch++
  document.documentElement.dataset.theme = S.settings.theme || 'system'
  $('header').innerHTML = `<div class="wrap bar">${logo}<nav aria-label="Workshop">${entries(nav)
    .map(([v, s]) =>
      btn(
        'go ' + v,
        nice(v),
        view === v || (v === 'builds' && view === 'build') || (v === 'history' && view === 'notes')
          ? 'on'
          : 'plain',
        s
      )
    )
    .join(
      ''
    )}</nav><div class="grow"></div><span class="connect" id="saved">${owner() ? 'Saved' : 'Read only'}</span>${tool('search', 'Quick find (Ctrl K)', 'search')}${tool('help', 'Help and shortcuts', 'help')}${btn('go settings', 'Settings', view === 'settings' ? 'on' : 'plain', 'sliders')}</div>`
  observer.disconnect()
  document.title =
    (view === 'build' ? working(S.builds[key]).name + ' · ' + nice(tab) : nice(view)) + ' | Print Partner'
  main.innerHTML = pages[view]()
  if (view === 'build' && tab === 'plan') bindPlan()
  if (view === 'builds') bindBuilds()
  if (view === 'all_production') bindWork()
  if (view === 'profiles') bindProfiles()
  if (!offline && view === 'library') monitorReport().catch(fail)
  if (
    !offline &&
    (view === 'farm' ||
      view === 'all_production' ||
      view === 'today' ||
      (view === 'build' && tab === 'production'))
  )
    refreshFarm().catch(fail)
  if (matchMedia('(max-width: 1040px)').matches)
    for (const n of $$('nav .on')) n.scrollIntoView({ block: 'nearest', inline: 'nearest' })
  if (view === 'build' && tab === 'bench') bindBench()
  if (offline) {
    showConnection()
    farmUnavailable('Workshop offline')
  }
  paint(main)
}
const meshCache = new Map(),
  previews = new Map()
async function mesh(hash) {
  if (!meshCache.has(hash)) {
    const task = api('file/' + hash, undefined, true)
      .then((r) => r.arrayBuffer())
      .then((b) => readSTL(new Uint8Array(b)))
    meshCache.set(hash, task)
    try {
      const m = await task
      if (meshCache.size > 20 || m.byteLength > 4000000)
        meshCache.delete(m.byteLength > 4000000 ? hash : meshCache.keys().next().value)
    } catch (e) {
      meshCache.delete(hash)
      throw e
    }
    return task
  }
  return meshCache.get(hash)
}
const observer = new IntersectionObserver((records) => {
  for (const entry of records)
    if (entry.isIntersecting) {
      const c = entry.target
      observer.unobserve(c)
      draw(c).catch(() => {
        if (c.isConnected) c.replaceWith(document.createTextNode('Preview unavailable'))
      })
    }
})
async function draw(c) {
  const cacheKey = [c.dataset.hash, c.dataset.color, c.width, c.height].join('/')
  const stored = previews.get(cacheKey)
  if (stored) {
    c.getContext('2d').drawImage(stored, 0, 0)
    if (c.width < 300) return
  }
  const shape = await mesh(c.dataset.hash)
  if (!c.isConnected) return
  let angle = -0.68
  const redraw = () => drawPart(c, shape, c.dataset.color, angle)
  if (!stored) {
    redraw()
    const view = document.createElement('canvas')
    view.width = c.width
    view.height = c.height
    view.getContext('2d').drawImage(c, 0, 0)
    previews.set(cacheKey, view)
    if (previews.size > 48) previews.delete(previews.keys().next().value)
  }
  if (c.width >= 300) {
    c.onpointerdown = (e) => c.setPointerCapture(e.pointerId)
    c.onpointermove = (e) => {
      if (c.hasPointerCapture(e.pointerId)) {
        angle += e.movementX / 70
        redraw()
      }
    }
    c.ondblclick = () => {
      angle = -0.68
      redraw()
    }
  }
}
function paint(root) {
  root.querySelectorAll('canvas[data-hash]').forEach((c) => observer.observe(c))
}
function search() {
  modal(
    'Quick find',
    field('find', 'Build, order, source or command', '', 'search', 'autofocus') +
      '<div class="flow" id="results"></div>'
  )
  const input = $('dialog input')
  input.oninput = () => {
    const filter = input.value.toLowerCase()
    const rows = [
      ...entries(S.builds).map(([k, b]) => ['go build ' + k, working(b).name, orderLine(working(b))]),
      ...entries(S.sources).map(([k, s]) => ['source ' + k, s.name, s.category]),
      ...Object.keys(nav)
        .concat('settings', 'notes')
        .map((k) => ['go ' + k, k === 'notes' ? 'All build notes' : nice(k), '']),
      ...(owner()
        ? [
            ['create', 'New build', ''],
            ['go profiles', 'Slicer profiles', ''],
            ['upload', 'Add source', ''],
          ]
        : []),
    ]
    $('#results').innerHTML =
      rows
        .filter((r) => r.slice(1).join(' ').toLowerCase().includes(filter))
        .slice(0, 30)
        .map(([a, l, d]) => btn(a, l + (d ? ' · ' + d : ''), 'result', 'arrow'))
        .join('') || empty('No matches.')
  }
  input.oninput()
}
actions.search = search
actions.help = () =>
  modal(
    'Using Print Partner',
    `<h3>Start with a kit</h3><p>Add a folder, ZIP or repository in Library. A build uses a specific revision. Add layers, resolve duplicate slots and review the impact before accepting a plan.</p><h3>From the bench</h3><p>Choose individual copies or shift-click a range. Group them in print batches or prepare a plate. Check the physical prints, record failed copies, then fit verified pieces in Assembly. Downloading or sending a file never marks a piece good.</p><h3>Shortcuts</h3><p>Ctrl or ⌘ K opens search. G then B, T, L, S, F or H changes pages. G then N finds notes across builds. G then comma opens Settings. N starts a build. On the bench use F for a part, P for a plate and digits to select quantities. Escape closes a dialog.</p>${btn('go settings', 'Settings and backup', 'outline', 'sliders')}`
  )
let chord = 0
document.addEventListener('keydown', (e) => {
  if (!me || e.defaultPrevented || e.repeat) return
  const k = e.key.toLowerCase()
  if (k === 'k' && (e.ctrlKey || e.metaKey)) {
    e.preventDefault()
    if (!dialog.open) search()
    else {
      const find = $('dialog [name=find]')
      find?.focus()
      find?.select()
    }
    return
  }
  if (e.altKey || e.ctrlKey || e.metaKey || e.target.closest('input,textarea,select,[contenteditable]'))
    return
  if (dialog.open) {
    if (local.inspection) inspectionKey(e)
    return
  }
  if (performance.now() < chord) {
    chord = 0
    const name = k === 'n' ? 'notes' : k === ',' ? 'settings' : Object.keys(nav).find((v) => v[0] === k)
    if (name) {
      go(name).catch(fail)
      return
    }
  }
  if (k === 'g') chord = performance.now() + 1200
  else if (k === '?' || k === 'f1') {
    e.preventDefault()
    actions.help()
  } else if (k === 'n' && owner()) actions.create()
  else if (k === 'f' && view === 'farm' && owner()) actions.reflow().catch(fail)
  else if (view === 'build' && tab === 'bench') benchKey(e)
})
window.onbeforeunload = (e) => {
  if (local.edits || busy) {
    e.preventDefault()
    e.returnValue = ''
  }
}
