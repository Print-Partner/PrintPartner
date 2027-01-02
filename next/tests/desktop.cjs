'use strict'
const { chromium } = require('playwright')
const fs = require('node:fs'),
  path = require('node:path'),
  os = require('node:os')
const { spawn } = require('node:child_process'),
  { once } = require('node:events')
const assert = require('node:assert/strict')
const delay = (ms) => new Promise((r) => setTimeout(r, ms))
const binary =
  process.env.PP_BINARY || path.join(process.env.CARGO_TARGET_DIR || 'target', 'debug/printpartner-next')
const base = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-window-'))
let data = path.join(base, 'desktop')
const wrapper = path.join(base, 'browser')
const slicer = path.join(base, 'OrcaSlicer')
const prusa = path.join(base, 'PrusaSlicer')
const profiles = path.join(base, 'profiles')
fs.mkdirSync(path.join(profiles, 'print'), { recursive: true })
fs.writeFileSync(
  path.join(profiles, 'print', 'Trial.ini'),
  'layer_height = 0.21\nfill_density = 16%\npost_process = excluded'
)
fs.writeFileSync(prusa, '#!/bin/sh\n[ "$#" = 1 ] && [ -f "$1" ] && printf "opened" > "$1.prusa"\n', {
  mode: 0o700,
})
const password = crypto.randomUUID()
let remote = process.env.PP_TEST_REMOTE,
  service,
  offline = false
const ownRemote = !!process.env.PP_TEST_CONNECTED
const click = (p, n) => p.getByRole('button', { name: n, exact: true }).first().click()
fs.writeFileSync(
  wrapper,
  '#!/bin/sh\nexec "$PP_CHROME" ' +
    (process.env.PP_TEST_DISPLAY ? '--disable-gpu --disable-webgl' : '--headless=new') +
    ' --disable-extensions --disable-sync --disable-background-networking --disable-component-update --remote-debugging-port=0 "$@" 2>/dev/null\n',
  { mode: 0o700 }
)
fs.writeFileSync(slicer, '#!/bin/sh\n[ "$#" = 1 ] && [ -f "$1" ] && printf "accepted\\n" >>"$1.seen"\n', {
  mode: 0o700,
})
const external = path.join(base, 'external.html')
if (process.env.PP_TEST_TRAY) {
  fs.writeFileSync(path.join(base, 'gio'), '#!/bin/sh\n[ "$1" = open ] && cp -- "$2" "$PP_TEST_OPEN"\n', {
    mode: 0o700,
  })
  process.env.PATH = base + path.delimiter + process.env.PATH
  process.env.PP_TEST_OPEN = external
}
let child, browser
async function launch(saved = false, choose = false) {
  child = spawn(
    binary,
    [
      '--desktop',
      '--browser',
      wrapper,
      '--data',
      data,
      ...(choose
        ? ['--choose']
        : remote
          ? saved
            ? []
            : ['--connect', remote]
          : [
              '--slicer',
              slicer,
              '--slicer',
              prusa,
              '--slicer-profiles',
              'prusa=' + profiles,
              '--printer-dns',
              '127.0.0.1:5354',
              '--printer-name',
              'moonraker=studio',
            ]),
    ],
    {
      env: {
        ...process.env,
        XDG_CONFIG_HOME: path.join(base, 'config'),
        PP_CHROME: process.env.PP_CHROME || '/opt/google/chrome/chrome',
      },
      stdio: ['ignore', 'ignore', 'inherit'],
    }
  )
  return attached(choose)
}
async function attached(choose) {
  browser = null
  const profile = choose
    ? path.join(data, 'connected/choose')
    : remote
      ? path.join(data, 'connected', require('node:crypto').createHash('sha256').update(remote).digest('hex'))
      : data
  const debug = path.join(profile, 'window', 'DevToolsActivePort')
  for (let i = 0; i < 125; i++) {
    if (child.exitCode != null) throw Error('Desktop exited')
    if (fs.existsSync(debug)) {
      const port = Number(fs.readFileSync(debug, 'utf8').split('\n')[0])
      try {
        browser = await chromium.connectOverCDP('http://127.0.0.1:' + port, { timeout: 1000 })
        break
      } catch (e) {
        if (i === 124) throw e
      }
    }
    await delay(80)
  }
  assert.ok(browser, 'Chrome did not start')
  const ctx = browser.contexts()[0]
  for (let i = 0; i < 120; i++) {
    const p = ctx
      .pages()
      .find((p) =>
        p.url().startsWith(choose || offline ? 'http://127.0.0.1:' : remote || 'http://127.0.0.1:')
      )
    if (p) {
      p.setDefaultTimeout(6000)
      return p
    }
    await delay(60)
  }
  throw Error('The desktop did not navigate to the workshop')
}
async function close() {
  const c = child
  const session = await browser.newBrowserCDPSession()
  await session.send('Browser.close').catch((e) => {
    if (!e.message.includes('closed')) throw e
  })
  for (let i = 0; i < 100 && c.exitCode == null; i++) await delay(60)
  assert.equal(c.exitCode, 0)
  child = browser = null
}
async function remoteHost() {
  const file = path.join(base, 'init')
  fs.writeFileSync(file, password, { mode: 0o600 })
  service = spawn(
    binary,
    [
      '--data',
      path.join(base, 'server'),
      '--password-file',
      file,
      ...(remote ? ['--listen', new URL(remote).host] : []),
    ],
    { stdio: ['ignore', 'pipe', 'inherit'] }
  )
  const [data] = await once(service.stdout, 'data')
  remote = data.toString().split('\n')[0].split(' ').at(-1)
}
async function main() {
  if (ownRemote) await remoteHost()
  let p = await launch(false, ownRemote)
  if (ownRemote) {
    const chooser = p.url()
    await p.getByLabel('Workshop address').fill(remote)
    await click(p, 'Connect')
    p = await attached(false)
    await assert.rejects(fetch(chooser))
  }
  if (!remote) {
    await p.locator('[name=password]').waitFor()
    child.kill('SIGINT')
    for (let i = 0; i < 100 && child.exitCode == null; i++) await delay(60)
    assert.equal(child.exitCode, 0)
    assert.equal(browser.isConnected(), false)
    p = await launch()
  }
  if (remote) {
    assert.equal(fs.existsSync(path.join(data, 'next.sqlite3')), false)
    await p
      .locator('[name=password]')
      .fill(ownRemote ? password : fs.readFileSync(process.env.PP_TEST_PASSWORD_FILE, 'utf8').trim())
    await click(p, 'Sign in')
  } else {
    await p.locator('[name=password]').fill(password)
    await click(p, 'Create workshop')
  }
  await click(p, 'Try the example')
  await p.getByText('8 of 24 verified').waitFor()
  if (process.env.PP_TEST_CODEX) {
    await require('./codex.cjs')(p, click)
    return close()
  }
  if (process.env.PP_EVIDENCE)
    await p.screenshot({ path: path.join(process.env.PP_EVIDENCE, remote ? 'connected.png' : 'desktop.png') })
  if (process.env.PP_TEST_LIFECYCLE) {
    const origin = new URL(p.url()).origin
    const state = (await (await p.request.get(origin + '/api/state')).json()).state
    let fixture
    if (process.env.PP_TEST_PRIVATE_VAULT) {
      assert.equal(fs.realpathSync(process.env.HOME), fs.realpathSync(process.env.PP_TEST_PRIVATE_VAULT))
      assert.ok(process.env.DBUS_SESSION_BUS_ADDRESS)
      const { createServer } = require('node:http')
      const token = crypto.randomUUID()
      let requests = 0
      const api = createServer((request, response) => {
        assert.equal(request.headers.authorization, 'Bearer ' + token)
        assert.equal(request.url, '/api/v1/spool')
        requests++
        response.writeHead(200, { 'content-type': 'application/json' })
        response.end('[]')
      })
      api.listen(0, '127.0.0.1')
      api.unref()
      await once(api, 'listening')
      const post = async (path, data) => {
        const r = await p.request.post(origin + '/api/' + path, { headers: { 'x-print-partner': '1' }, data })
        assert.equal(r.status(), 200, path)
      }
      await post('services/spoolman', {
        endpoint: 'http://127.0.0.1:' + api.address().port,
        enabled: true,
        token,
      })
      assert.equal(fs.existsSync(path.join(data, 'secrets')), false)
      fixture = async () => {
        await post('spoolman', {})
        assert.equal(requests, 1)
        await post('services/spoolman', { enabled: false })
        api.close()
        console.log('PASS private desktop Secret Service, authenticated inventory refresh after restart')
      }
    }
    if (process.platform === 'linux') {
      const processes = []
      function descendants(pid) {
        const root = '/proc/' + pid
        try {
          processes.push(path.basename(fs.readlinkSync(root + '/exe')))
          for (const thread of fs.readdirSync(root + '/task')) {
            const entries = fs.readFileSync(root + '/task/' + thread + '/children', 'utf8')
            for (const item of entries.trim().split(/\s+/).filter(Boolean)) descendants(item)
          }
        } catch (error) {
          if (error.code !== 'ENOENT') throw error
        }
      }
      descendants(child.pid)
      const names = [...new Set(processes)].sort()
      assert.ok(names.includes('printpartner-next') && names.some((name) => /chrom(e|ium)/i.test(name)))
      assert.ok(!names.some((name) => /^(node(js)?|chromedriver|geckodriver)$/i.test(name)))
      console.log('Desktop process names', names.join(', '))
    }
    await p.evaluate(async () => {
      // The fixture geometry script is valid, inert worker code with no fetch handler.
      await navigator.serviceWorker.register('/models.js', { scope: '/retired/' })
      localStorage.setItem('keep-workshop-setting', 'on')
      await caches.open('unrelated')
      const cache = await caches.open('printpartner-ui-old')
      await cache.put('/app.js', new Response('prior version'))
    })
    await p.waitForFunction(async () =>
      (await navigator.serviceWorker.getRegistrations()).some((r) => r.active)
    )
    await close()
    p = await launch()
    await p.locator('header button').first().waitFor()
    assert.equal(await p.evaluate(() => localStorage.getItem('keep-workshop-setting')), 'on')
    assert.deepEqual(await p.evaluate(() => caches.keys()), ['unrelated'])
    assert.equal(await p.evaluate(async () => (await navigator.serviceWorker.getRegistrations()).length), 0)
    const kill = once(child, 'exit')
    child.kill('SIGKILL')
    await kill
    child = null
    for (let i = 0; i < 80 && browser.isConnected(); i++) await delay(75)
    assert.equal(browser.isConnected(), false, 'Desktop browser survived termination of its Rust host')
    p = await launch()
    assert.equal(new URL(p.url()).origin, origin)
    await p.locator('[name=password], header button').first().waitFor()
    if (await p.locator('[name=password]').isVisible()) {
      await p.locator('[name=password]').fill(password)
      await click(p, 'Sign in')
    }
    await click(p, 'Settings')
    const meta = JSON.parse(require('node:child_process').execFileSync(binary, ['--identity']))
    await p.getByText(meta.tag, { exact: true }).waitFor()
    assert.deepEqual((await (await p.request.get(origin + '/api/state')).json()).state, state)
    assert.deepEqual(
      await p.evaluate(async () => [await caches.keys(), localStorage.getItem('keep-workshop-setting')]),
      [['unrelated'], 'on']
    )
    if (fixture) await fixture()
    const version = await (await p.request.get(origin + '/health/version')).json()
    assert.deepEqual(version, meta)
    if (process.env.PP_EVIDENCE)
      await p.screenshot({ path: path.join(process.env.PP_EVIDENCE, 'release.png'), fullPage: true })
    await close()
    console.log(
      'PASS parent death, desktop cache retirement, saved preferences, identity and exact workshop after reopening'
    )
    return
  }
  if (!remote) {
    const second = spawn(binary, ['--desktop', '--browser', wrapper, '--data', data])
    assert.equal((await once(second, 'exit'))[0], 0)
    await click(p, 'Settings')
    await click(p, 'Network sharing')
    assert.equal((await (await p.request.get(new URL('/api/sharing', p.url()).href)).json()).origin, null)
    if (process.env.PP_EVIDENCE)
      await p.screenshot({ path: path.join(process.env.PP_EVIDENCE, 'sharing-off.png') })
    await click(p, 'Close')
    await click(p, 'Launch options')
    await p.getByLabel('Launch this workshop at login').check()
    await click(p, 'Save options')
    await p.getByText('Launch options saved.').waitFor()
    await click(p, 'Launch options')
    assert.equal(await p.getByLabel('Launch this workshop at login').isChecked(), true)
    await p.getByLabel('Launch this workshop at login').uncheck()
    await click(p, 'Save options')
    await p.locator('dialog').waitFor({ state: 'hidden' })
    await click(p, 'Builds')
    await click(p, 'Kestrel CoreXY')
    await click(p, 'Production')
    await click(p, 'Arrange plates')
    await click(p, 'Arrange')
    await click(p, 'Slice')
    const [msg] = await Promise.all([
      p.waitForRequest((r) => r.url().endsWith('/slicer/handoff')),
      click(p, 'Open in desktop slicer'),
    ])
    await p.getByText('Launched', { exact: true }).waitFor()
    const retry = await p.request.post(msg.url(), {
      data: msg.postDataJSON(),
      headers: { 'x-print-partner': '1' },
    })
    assert.equal(retry.status(), 200)
    const staging = path.join(data, 'slicer-plates')
    const entries = fs.readdirSync(staging)
    assert.equal(entries.length, 2)
    const file = entries.find((n) => n.endsWith('.3mf'))
    assert.equal(fs.readFileSync(path.join(staging, file + '.seen'), 'utf8'), 'accepted\n')
    assert.equal(fs.readFileSync(path.join(staging, file)).subarray(0, 2).toString(), 'PK')
    await p.locator('dialog [name=desktopApp]').selectOption({ index: 1 })
    assert.equal(await p.locator('dialog [name=processId]').count(), 0)
    await click(p, 'Open in desktop slicer')
    await p.getByText('Launched', { exact: true }).nth(1).waitFor()
    const outputs = fs.readdirSync(staging)
    assert.equal(outputs.filter((n) => n.endsWith('.prusa')).length, 1)
    assert.equal(outputs.filter((n) => n.endsWith('.ini')).length, 0)
    assert.equal(fs.readdirSync(staging).filter((n) => n.endsWith('.seen')).length, 1)
  }
  if (process.env.PP_TEST_TRAY) {
    const tray = (label) =>
      require('node:child_process').execFileSync('python3', [
        path.join(__dirname, 'tray.py'),
        '--click',
        label,
      ])
    await click(p, 'Close')
    tray('Open in browser')
    for (let i = 0; i < 100 && !fs.existsSync(external); i++) await delay(50)
    assert.ok(fs.existsSync(external))
    const link = require('node:url').pathToFileURL(external).href
    const normal = await chromium.launch({
      executablePath: process.env.PP_CHROME || '/opt/google/chrome/chrome',
    })
    try {
      const first = await normal.newPage()
      await first.goto(link)
      await first.getByText('Kestrel CoreXY', { exact: true }).first().waitFor({ timeout: 5000 })
      assert.equal(new URL(first.url()).hash.includes('open='), false)
      const other = await normal.newPage()
      await other.goto(link)
      await other.getByRole('button', { name: 'Sign in', exact: true }).waitFor({ timeout: 5000 })
      assert.equal((await other.request.get(new URL('/api/state', other.url()).href)).status(), 401)
    } finally {
      await normal.close()
    }
    const hide = async () => {
      const closed = once(browser, 'disconnected')
      tray('Hide to tray')
      await Promise.race([closed, delay(4400)])
      assert.ok(!browser.isConnected(), 'app window did not hide')
      assert.equal(child.exitCode, null)
    }
    const signIn = async () => {
      assert.equal((await p.request.get(new URL('/api/state', p.url()).href)).status(), 401)
      assert.equal(await p.locator('dialog[open]').count(), 0)
      await p.locator('[name=password]').fill(password)
      await click(p, 'Sign in')
    }
    let sharingRequests = 0
    const reopen = async (action) => {
      tray(action)
      p = await attached()
      p.on('request', (r) => {
        if (new URL(r.url()).pathname === '/api/sharing') sharingRequests++
      })
      const login = p.locator('[name=password]')
      await login
        .or(p.getByText('Kestrel CoreXY', { exact: true }))
        .first()
        .waitFor()
      if (await login.isVisible()) await signIn()
    }
    await hide()
    await reopen('Launch options…')
    await p.getByLabel('Keep monitoring after closing the window').waitFor()
    await click(p, 'Cancel')
    await click(p, 'Settings')
    await click(p, 'Sign out')
    await p.locator('[name=password]').waitFor()
    tray('Share on network…')
    await hide()
    await reopen('Show Print Partner')
    await click(p, 'Settings')
    assert.equal(sharingRequests, 0)
    assert.equal((await (await p.request.get(new URL('/api/sharing', p.url()).href)).json()).origin, null)
    await click(p, 'Sign out')
    await p.locator('[name=password]').waitFor()
    await hide()
    tray('Launch options…')
    p = await attached()
    await p.locator('[name=password]').waitFor()
    // An owner taking longer than the old four-second wait must still get this page.
    await delay(4500)
    await signIn()
    await p.getByLabel('Keep monitoring after closing the window').waitFor()
    tray('Quit Print Partner')
    await p.getByText('Finish the current edit before closing.').waitFor()
    await p.getByLabel('Keep monitoring after closing the window').check()
    await p.getByLabel('Launch this workshop at login').check()
    await click(p, 'Save options')
    await p.getByText('Launch options saved.').waitFor()
    await delay(300)
    tray('Quit Print Partner')
    for (let i = 0; i < 100 && child.exitCode == null; i++) await delay(60)
    assert.equal(child.exitCode, 0)
    assert.equal(browser.isConnected(), false)
    const login = path.join(base, 'config/autostart/com.poitee.printpartner.next.desktop')
    const args = JSON.parse(
      require('node:child_process').execFileSync('python3', [
        '-c',
        'import json,sys,shlex;print(json.dumps(shlex.split(next(s[5:] for s in open(sys.argv[1]) if s.startswith("Exec=")))))',
        login,
      ])
    )
    assert.ok(
      args.includes('--login-launch') &&
        args.includes(wrapper) &&
        args.includes(slicer) &&
        args.includes(prusa) &&
        args.includes('prusa=' + profiles) &&
        args[args.indexOf('--printer-dns') + 1] === '127.0.0.1:5354' &&
        args[args.indexOf('--printer-name') + 1] === 'moonraker=studio' &&
        args.includes(data)
    )
    const previous = fs.readFileSync(process.env.PP_TEST_TRAY, 'utf8')
    child = spawn(args.shift(), args, {
      env: {
        ...process.env,
        XDG_CONFIG_HOME: path.join(base, 'config'),
        PP_CHROME: process.env.PP_CHROME || '/opt/google/chrome/chrome',
      },
      stdio: ['ignore', 'pipe', 'inherit'],
    })
    await once(child.stdout, 'data')
    for (let i = 0; i < 60 && fs.readFileSync(process.env.PP_TEST_TRAY, 'utf8') === previous; i++)
      await delay(50)
    assert.notEqual(fs.readFileSync(process.env.PP_TEST_TRAY, 'utf8'), previous)
    await delay(640)
    assert.equal(
      fs.readFileSync('/proc/' + child.pid + '/task/' + child.pid + '/children', 'utf8').trim(),
      ''
    )
    await reopen('Show Print Partner')
    await click(p, 'Kestrel CoreXY')
    await p.getByText('8 of 24 verified').waitFor()
    tray('Quit Print Partner')
    for (let i = 0; i < 100 && child.exitCode == null; i++) await delay(60)
    assert.equal(child.exitCode, 0)
    console.log(
      'PASS private D-Bus tray registration, single-use browser sign-in, hide, canceled sharing request, Launch options after delayed sign-in, edit protection, quit, login entry, background start and reopen'
    )
    return
  }
  const firstOrigin = new URL(p.url()).origin
  await close()
  p = await launch(true)
  assert.equal(new URL(p.url()).origin, firstOrigin)
  await click(p, 'Kestrel CoreXY')
  await p.getByText('8 of 24 verified').waitFor()
  await close()
  if (!remote) {
    data = path.join(base, 'import')
    const scratch = path.join(base, 'fixture')
    require('node:child_process').execFileSync('python3', [
      path.join(process.env.PP_TEST_DIR || __dirname, 'legacy-fixture.py'),
      scratch,
    ])
    p = await launch()
    await p.locator('[name=password]').fill(password)
    await click(p, 'Create workshop')
    await click(p, 'Settings')
    await click(p, 'Import previous workshop')
    const choose = async (n) =>
      p.locator('dialog input[type=file]').setInputFiles(path.join(scratch, n + '.tar.gz'))
    await choose('missing')
    await click(p, 'Inspect copy')
    await p.getByText(/missing a promised file/).waitFor()
    assert.equal(await p.getByRole('button', { name: 'Import into empty workshop' }).count(), 0)
    await choose('good')
    await click(p, 'Inspect copy')
    await p.getByText('1 build · 1 accepted plan · 1 draft').waitFor()
    await click(p, 'Import into empty workshop')
    await p.getByText('Tool rail', { exact: true }).first().waitFor()
    await close()
    p = await launch()
    await p.getByText('Tool rail', { exact: true }).first().waitFor()
    const state = (await (await p.request.get(new URL('/api/state', p.url()).href)).json()).state
    assert.deepEqual(
      state.builds['42'].pieces.map((x) => x.mark),
      ['fitted', 'open']
    )
    assert.equal(state.builds['42'].production.plates[0].items[0].angle, 90)
    await close()
    console.log(
      'PASS packaged desktop refused the incomplete source and reopened an imported workshop with a rotated plate'
    )
  }
  if (ownRemote) {
    service.kill('SIGKILL')
    await once(service, 'exit')
    offline = true
    p = await launch(true)
    await p.getByText(/Nothing answered at/).waitFor()
    assert.equal(await p.getByLabel('Workshop address').inputValue(), remote)
    assert.equal(fs.existsSync(path.join(data, 'next.sqlite3')), false)
    assert.deepEqual(JSON.parse(fs.readFileSync(path.join(data, 'connected-app.json'))), {
      version: 1,
      address: remote,
    })
    if (process.env.PP_EVIDENCE)
      await p.screenshot({ path: path.join(process.env.PP_EVIDENCE, 'remote-recovery.png') })
    await remoteHost()
    await click(p, 'Connect')
    await click(p, 'Kestrel CoreXY')
    await p.getByText('8 of 24 verified').waitFor()
    await close()
    assert.equal(fs.existsSync(path.join(data, 'next.sqlite3')), false)
    console.log(
      'PASS stopped remote, saved address, no local writer, retry returned to the original workshop'
    )
  }
  console.log(
    remote
      ? 'PASS connected desktop, no extra database, browser profile and reopen'
      : 'PASS standalone desktop lifecycle, authenticated reopen and two selected native slicer handoffs'
  )
}
main()
  .catch((e) => {
    console.error(
      e.message.split('Call log')[0],
      e.stack
        ?.split('\n')
        .filter((s) => s.includes(' at '))
        .slice(-2)
    )
    process.exitCode = 1
  })
  .finally(async () => {
    if (service && service.exitCode == null && service.signalCode == null) {
      service.kill('SIGKILL')
      await once(service, 'exit')
    }
    if (browser?.isConnected())
      await (await browser.newBrowserCDPSession()).send('Browser.close').catch(() => {})
    if (child?.exitCode == null && child && child.signalCode == null) {
      child.kill()
      await once(child, 'exit')
    }
    fs.rmSync(base, { force: true, recursive: true, maxRetries: 4 })
  })
