'use strict'
const { chromium } = require('playwright')
const fs = require('node:fs'),
  os = require('node:os'),
  path = require('node:path')
const { pathToFileURL } = require('node:url')
const { spawn } = require('node:child_process')
const { once } = require('node:events')
const assert = require('node:assert/strict')
const binary =
  process.env.PP_BINARY || path.join(process.env.CARGO_TARGET_DIR || 'target', 'debug/printpartner-next')
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ppnext-'))
const password = require('node:crypto').randomUUID()
const dir = process.env.PP_EVIDENCE
const errors = []
let service, url
async function start(args = [], program = binary) {
  service = spawn(program, ['--data', root, ...args], { stdio: ['ignore', 'pipe', 'inherit'] })
  await Promise.race([
    once(service.stdout, 'data').then(([b]) => {
      url = b.toString().split('\n')[0].split(' ').at(-1)
    }),
    once(service, 'exit').then(() => {
      throw Error('Host exited')
    }),
  ])
}
async function stop() {
  if (service?.exitCode == null && service?.signalCode == null) {
    service.kill('SIGKILL')
    await once(service, 'exit')
  }
}
const button = (p, name) => p.getByRole('button', { name, exact: true })
const click = (p, name) => button(p, name).click()
const shot = async (p, name) => {
  if (!dir) return
  await p.waitForLoadState('domcontentloaded')
  await p.evaluate(() => document.fonts.ready)
  await p.waitForTimeout(180)
  await p.screenshot({ path: path.join(dir, name + '.png'), fullPage: true, animations: 'disabled' })
}
async function open(context, first) {
  const p = await context.newPage()
  const session = await context.newCDPSession(p)
  await session.send('Emulation.setTimezoneOverride', { timezoneId: 'America/New_York' })
  p.setDefaultTimeout(5500)
  p.on('pageerror', (e) => {
    errors.push(e.message)
    console.error(e.message)
  })
  p.on('response', (r) => {
    if (r.status() >= 400) console.log(r.status(), new URL(r.url()).pathname)
  })
  if (first) await p.goto(pathToFileURL(path.join(root, 'Open.html')).href)
  else await p.goto(url)
  await p.locator('[name=password]').fill(password)
  await click(p, first ? 'Create workshop' : 'Sign in')
  await button(p, 'Builds').waitFor()
  return p
}
const state = (p) => p.evaluate(async () => (await (await fetch('/api/state')).json()).state)
async function run(test, firstProgram = binary) {
  const browser = await chromium.launch({
    executablePath: process.env.PP_CHROME || '/opt/google/chrome/chrome',
    args: [
      ...(process.env.PP_NO_WEBGL ? ['--disable-gpu', '--disable-webgl'] : []),
      '--disable-background-networking',
      '--disable-extensions',
      '--disable-sync',
      '--no-first-run',
      '--disable-component-update',
    ],
  })
  let page
  try {
    await start([], firstProgram)
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 } })
    page = await open(context, true)
    await test(page, {
      restart: async (args = []) => {
        const hash = new URL(page.url()).hash
        await page.close()
        await stop()
        await start(args)
        page = await open(await browser.newContext(), false)
        await page.goto(url + '/' + hash)
        await page.reload()
        return page
      },
      root,
      host: () => ({ pid: service.pid, binary }),
      stop,
      other: async () => open(await browser.newContext(), false),
      password,
    })
    assert.deepEqual(errors, [])
  } catch (e) {
    if (page && !page.isClosed()) {
      const text = await page.locator('body').innerText()
      console.log(text.slice(0, 550), text.slice(-320))
      await shot(page, 'failure')
    }
    console.error(
      e.message.split('Call log:')[0],
      e.stack
        ?.split('\n')
        .filter((s) => s.includes(' at '))
        .slice(-3)
        .join('\n')
    )
    process.exitCode = 1
  } finally {
    await browser.close()
    await stop()
    fs.rmSync(root, { recursive: true, force: true })
  }
}
module.exports = { click, button, shot, state, run, assert }
if (require.main === module)
  run(async (p, { restart }) => {
    await shot(p, 'welcome')
    await p.evaluate(async () => {
      await caches.open('printpartner-browser')
      await navigator.serviceWorker.register('/models.js', { scope: '/browser/' })
    })
    await p.waitForFunction(async () =>
      (await navigator.serviceWorker.getRegistrations()).some((r) => r.active)
    )
    await p.reload()
    await click(p, 'Try the example')
    assert.deepEqual(await p.evaluate(() => caches.keys()), ['printpartner-browser'])
    assert.equal(await p.evaluate(async () => (await navigator.serviceWorker.getRegistrations()).length), 1)
    await button(p, 'Check pieces').waitFor()
    const build = Object.keys((await state(p)).builds)[0]
    const kit = async () => (await state(p)).builds[build]
    const before = await kit(),
      ids = before.pieces.map((u) => u.id)
    assert.equal(ids.length, 24)
    assert.equal(before.pieces.filter((u) => u.mark === 'verified' || u.mark === 'fitted').length, 8)
    await shot(p, 'bench')
    for (const width of [1024, 390, 320, 1440]) {
      await p.setViewportSize({ width, height: 930 })
      const size = await p.evaluate(() => document.documentElement.scrollWidth)
      assert.equal(size, width)
      if (width === 390) await shot(p, 'phone')
    }
    await click(p, 'Check pieces')
    await p.getByRole('dialog').getByRole('button', { name: 'Reprint', exact: true }).nth(1).click()
    await click(p, 'Rest good')
    await shot(p, 'inspection')
    await click(p, 'Save inspection')
    await p.getByText('11 of 24 verified').waitFor()
    assert.deepEqual(
      (await kit()).pieces.filter((u) => u.mark === 'retry').map((u) => u.id),
      [ids[1]]
    )
    p = await restart()
    await p.getByText('11 of 24 verified').waitFor()
    await p.getByText('Reprint Gantry corner #2', { exact: true }).waitFor()
    await click(p, 'Undo')
    await p.getByText('8 of 24 verified').waitFor()
    assert.deepEqual((await kit()).pieces, before.pieces)
    console.log(
      'PASS first run, responsive bench, mixed inspection, process kill, exact reprint identity, undo'
    )
  })
