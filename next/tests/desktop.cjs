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
const data = path.join(base, 'desktop')
const wrapper = path.join(base, 'browser')
const slicer = path.join(base, 'OrcaSlicer')
const password = crypto.randomUUID()
let remote = process.env.PP_TEST_REMOTE,
  service,
  offline = false
const ownRemote = !!process.env.PP_TEST_CONNECTED
const click = (p, n) => p.getByRole('button', { name: n, exact: true }).first().click()
fs.writeFileSync(
  wrapper,
  '#!/bin/sh\nexec "$PP_CHROME" --headless=new --disable-extensions --disable-sync --disable-background-networking --disable-component-update --remote-debugging-port=0 "$@" 2>/dev/null\n',
  { mode: 0o700 }
)
fs.writeFileSync(slicer, '#!/bin/sh\n[ "$#" = 1 ] && [ -f "$1" ] && printf "accepted\\n" >>"$1.seen"\n', {
  mode: 0o700,
})
let child, browser
async function launch(saved = false) {
  child = spawn(
    binary,
    [
      '--desktop',
      '--browser',
      wrapper,
      '--data',
      data,
      ...(remote ? (saved ? [] : ['--connect', remote]) : ['--slicer', slicer]),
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
  const profile = remote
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
      .find((p) => p.url().startsWith(offline ? 'http://127.0.0.1:' : remote || 'http://127.0.0.1:'))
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
  let p = await launch()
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
  if (process.env.PP_EVIDENCE)
    await p.screenshot({ path: path.join(process.env.PP_EVIDENCE, remote ? 'connected.png' : 'desktop.png') })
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
  }
  await close()
  p = await launch(true)
  await click(p, 'Kestrel CoreXY')
  await p.getByText('8 of 24 verified').waitFor()
  await close()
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
    console.log('PASS stopped remote, saved address, no local writer, retry returned to the original workshop')
  }
  console.log(
    remote
      ? 'PASS connected desktop, no extra database, browser profile and reopen'
      : 'PASS standalone desktop lifecycle, authenticated reopen and one native slicer handoff'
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
    if (browser?.isConnected()) await (await browser.newBrowserCDPSession()).send('Browser.close').catch(() => {})
    if (child?.exitCode == null && child) {
      child.kill()
      await once(child, 'exit')
    }
    fs.rmSync(base, { force: true, recursive: true, maxRetries: 4 })
  })
