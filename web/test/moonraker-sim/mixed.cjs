'use strict'
const { chromium } = require('playwright')
const assert = require('node:assert/strict')
const { once } = require('node:events')
const path = require('node:path'),
  fs = require('node:fs')
const { spawn } = require('node:child_process')
assert.ok(process.env.PP_OUTER_NET && fs.readlinkSync('/proc/self/ns/net') !== process.env.PP_OUTER_NET)
assert.deepEqual(Object.keys(require('node:os').networkInterfaces()), ['lo'])
const lost = process.argv.includes('--lost')
const panel = 'http://127.0.0.1:17144',
  workshop = 'http://127.0.0.4:17148'
const runtime = fs.mkdtempSync('/tmp/pp-lab-')
const child = spawn(process.execPath, [path.join(__dirname, 'workshop.mjs'), '--mixed'], {
  env: { ...process.env, RUNTIME_DIRECTORY: runtime },
  stdio: ['ignore', 'pipe', 'inherit'],
})
let browser, page, lab
const errors = []
const screenshot = async (p, name) => {
  if (process.env.PP_EVIDENCE)
    await p.screenshot({
      path: path.join(process.env.PP_EVIDENCE, name + '.png'),
      animations: 'disabled',
      fullPage: true,
    })
}
const click = (p, name) => p.getByRole('button', { name, exact: true }).click()
const observed = async () =>
  (await fetch(panel + '/api/printers', { headers: { 'x-pp-simulator': '1' } })).json()
async function run() {
  await Promise.race([
    once(child.stdout, 'data'),
    once(child, 'exit').then(() => {
      throw Error('lab failed to start')
    }),
  ])
  browser = await chromium.launch({
    executablePath: process.env.PP_CHROME,
    args: ['--disable-background-networking', '--disable-sync'],
  })
  const context = await browser.newContext({
    timezoneId: 'America/New_York',
    viewport: { width: 1360, height: 890 },
  })
  context.setDefaultTimeout(6000)
  page = await context.newPage()
  lab = await context.newPage()
  for (const p of [page, lab]) p.on('pageerror', (e) => errors.push(e.message))
  await lab.goto(panel)
  await lab.locator('article').nth(2).waitFor()
  await screenshot(lab, 'controls')
  await lab.setViewportSize({ width: 390, height: 844 })
  assert.ok(await lab.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
  await screenshot(lab, 'phone')
  await lab.setViewportSize({ width: 1360, height: 890 })
  await page.goto(workshop + '/#farm')
  assert.equal((await page.request.get(workshop + '/api/state')).status(), 401)
  await page
    .locator('[name=password]')
    .fill(fs.readFileSync(path.join(runtime, 'workshop/login.txt'), 'utf-8').trim())
  await click(page, 'Sign in')
  await page.getByText('Sim Aspen', { exact: true }).first().waitFor()
  const api = async (name, data) => {
    const r = await page.request.fetch(workshop + '/api/' + name, {
      method: data ? 'POST' : 'GET',
      data,
      headers: { 'x-print-partner': '1' },
    })
    assert.equal(r.status(), 200, name)
    return r.json()
  }
  const state = async () => (await api('state')).state
  const start = await state()
  const ids = Object.fromEntries(Object.entries(start.farm.printers).map(([id, p]) => [p.name, id]))
  const sims = await observed()
  assert.deepEqual(Object.keys(ids).sort(), ['Sim Aspen', 'Sim CORE One', 'Sim H2D'])
  const id = (i) => ids[sims[i].name]
  const status = (i) => page.locator('[data-status="' + id(i) + '"]')
  async function change(i, action, next) {
    const card = lab.locator('article').nth(i)
    const [r] = await Promise.all([
      lab.waitForResponse((r) => r.request().method() === 'POST'),
      click(card, action),
    ])
    assert.equal(r.status(), 200, action)
    await card.getByText(next, { exact: true }).waitFor()
  }
  const refresh = async (i, name) => {
    const [r] = await Promise.all([
      page.waitForResponse((r) => r.url() === workshop + '/api/status/' + id(i)),
      page.locator('[data-act="refreshPrinter ' + id(i) + '"]').click(),
    ])
    assert.equal(r.ok(), name !== 'unreachable')
    await status(i).getByText(name, { exact: true }).waitFor()
  }
  const device = async (i) => (await api('farm')).devices[id(i)]
  for (const [i, m] of sims.entries()) {
    assert.equal(m.driver, ['moonraker', 'prusa_link', 'bambu'][i])
    assert.equal((await api('connect/' + id(i))).endpoint, m.endpoint)
    assert.equal((await device(i)).enabled, true)
    await status(i).getByText(['standby', 'PRINTING', 'PAUSE'][i], { exact: true }).waitFor()
  }
  assert.match(await status(1).innerText(), /38%.*Gantry corner.*60.*215/)
  assert.match(await status(2).innerText(), /64%.*Cable saddle/)
  for (const tray of ['PLA', 'PETG']) assert.ok((await status(2).innerText()).includes(tray))
  await screenshot(page, 'farm')
  await page.setViewportSize({ width: 390, height: 844 })
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
  await screenshot(page, 'phone-farm')
  await page.setViewportSize({ width: 1360, height: 890 })
  console.log(
    'PASS enabled Moonraker, PrusaLink split status and job response, H2D MQTT report and both AMS materials'
  )
  await lab.locator('article').nth(2).locator('summary').click()
  await change(2, 'Resume', 'printing')
  await change(2, 'Simulate spaghetti', 'printing')
  await refresh(2, 'RUNNING')
  const warning = status(2).getByText(/Spaghetti detected.*Bambu HMS.*0300-8003/)
  await warning.waitFor()
  await screenshot(page, 'hms')
  await change(2, 'Omit HMS', 'printing')
  await change(2, 'Clear warning', 'printing')
  await refresh(2, 'RUNNING')
  await status(2)
    .getByText(/HMS not reported/)
    .waitFor()
  assert.ok(await warning.isVisible())
  await change(2, 'Restore HMS', 'printing')
  await refresh(2, 'RUNNING')
  await warning.waitFor({ state: 'hidden' })
  await change(2, 'Go offline', 'offline')
  await refresh(2, 'unreachable')
  await change(2, 'Reconnect', 'printing')
  await refresh(2, 'RUNNING')
  assert.equal((await observed())[2].publishes, 0)
  console.log(
    'PASS H2D health alert retained on partial report, explicit clear, disconnect, reconnect and zero client publishes'
  )
  await lab.locator('article').nth(1).locator('summary').click()
  await change(1, 'Pause', 'paused')
  await refresh(1, 'PAUSED')
  await change(1, 'Resume', 'printing')
  await change(1, '+10%', 'printing')
  await refresh(1, 'PRINTING')
  assert.equal((await device(1)).status.percent, 48)
  await change(1, 'Omit job details', 'printing')
  await change(1, 'Finish', 'complete')
  await refresh(1, 'FINISHED')
  await screenshot(page, 'incomplete-job')
  const partial = (await device(1)).status
  const reviews = async () => (await api('farm')).reviews.filter((r) => r.printer === id(1))
  assert.equal(partial.job_detail_unavailable, true)
  assert.equal(partial.can_check, false)
  assert.equal((await reviews()).length, 0)
  await status(1)
    .getByText(/Job details unavailable/)
    .waitFor()
  await change(1, 'Restore job details', 'complete')
  await refresh(1, 'FINISHED')
  assert.deepEqual(
    (await reviews()).map((r) => [r.file, r.outcome]),
    [['Gantry corner.gcode', 'complete']]
  )
  console.log(
    'PASS missing Prusa job detail prevents bed check and completion until the filename is confirmed'
  )
  await change(1, 'Return to standby', 'standby')
  await refresh(1, 'IDLE')
  if (lost) {
    await change(1, 'Drop next upload reply', 'standby')
    assert.equal((await observed())[1].armed, true)
  }
  await click(page, 'Builds')
  await click(page, 'Try the example')
  await page.getByText('8 of 24 verified').waitFor()
  const initial = Object.values((await state()).builds)[0]
  await click(page, 'Production')
  await click(page, 'Add to queue')
  const dialog = page.locator('dialog[open]')
  const synthetic = Buffer.from('; simulated manual handoff only\n')
  await dialog.locator('[name=printer]').selectOption(id(1))
  await dialog.locator('[name=intent]').selectOption('start')
  await dialog.locator('[name=printer]').selectOption(id(2))
  assert.ok(await dialog.locator('[name=intent]').isHidden())
  assert.ok(await dialog.locator('[name=intent]').isDisabled())
  await dialog.getByText(/Manual handoff/).waitFor()
  await dialog
    .locator('[name=file]')
    .setInputFiles({ name: 'H2D test.gcode', mimeType: 'text/plain', buffer: synthetic })
  await dialog.locator('button[type=submit]').click()
  const download = page.getByRole('button', { name: 'Download file', exact: true })
  await download.waitFor()
  await screenshot(page, 'handoff')
  const before = (await state()).farm.queue
  const [manual] = Object.values(before.jobs)
  assert.equal(manual.start, false)
  assert.equal(manual.printer, id(2))
  assert.equal(await page.getByRole('button', { name: 'Send now', exact: true }).count(), 0)
  const [file] = await Promise.all([page.waitForEvent('download'), download.click()])
  assert.equal(file.suggestedFilename(), 'H2D test.gcode')
  assert.deepEqual(fs.readFileSync(await file.path()), synthetic)
  assert.deepEqual((await state()).farm.queue, before)
  assert.equal((await observed())[2].publishes, 0)
  console.log(
    'PASS manual download matches bytes and filename with no start, send, queue change or H2D publish'
  )
  await click(page, 'Add to queue')
  await dialog.locator('[name=printer]').selectOption(id(2))
  await dialog.locator('[name=printer]').selectOption(id(1))
  await dialog.locator('[name=intent]').selectOption('start')
  await dialog.locator('[name=printer]').selectOption(id(2))
  await dialog.locator('[name=printer]').selectOption(id(1))
  assert.equal(await dialog.locator('[name=intent]').inputValue(), 'upload')
  await dialog.locator('[name=file]').setInputFiles({
    name: 'Core plate.gcode',
    mimeType: 'text/plain',
    buffer: Buffer.from(
      '; printing object Gantry corner__' +
        initial.pieces[0].id +
        ' id:0 copy 0\n; simulation comments only\n'
    ),
  })
  await page.getByText(/1 linked/).waitFor()
  await dialog.locator('[name=intent]').selectOption('start')
  await dialog.locator('button[type=submit]').click()
  await click(page, 'Send now')
  await click(dialog, 'Confirm clear bed')
  await dialog.getByLabel('I checked this printer and file').check()
  assert.equal((await observed())[1].uploads, 0)
  const [request] = await Promise.all([
    page.waitForRequest((r) => r.url() === workshop + '/api/dispatch'),
    dialog.getByRole('button', { name: 'Hold to start print' }).click({ delay: 1200 }),
  ])
  const claim = request.postDataJSON()
  if (lost) {
    await page.getByRole('button', { name: 'Reconcile', exact: true }).first().waitFor()
    await page.reload()
    await page.getByRole('button', { name: 'Reconcile', exact: true }).first().waitFor()
    assert.equal(await page.getByRole('button', { name: 'Send now', exact: true }).count(), 0)
    await screenshot(page, 'lost-reply')
  } else {
    await page.getByText('Printer acknowledged the request').first().waitFor()
  }
  const job = (await state()).farm.queue.jobs[claim.job]
  assert.equal(job.printer, id(1))
  assert.equal(job.phase, lost ? 'unknown' : 'sent')
  const sent = (await observed())[1]
  assert.equal(sent.uploads, 1)
  assert.equal(sent.starts, 1)
  assert.equal(sent.filename, 'Core plate.gcode')
  await click(page, 'Farm')
  await refresh(1, 'PRINTING')
  await lab.reload()
  await change(1, 'Finish', 'complete')
  await refresh(1, 'FINISHED')
  if (lost) {
    const entry = page.locator('#recognition .entry').filter({ hasText: 'Core plate.gcode' })
    await entry.getByRole('button', { name: 'Resolve send' }).waitFor()
    assert.equal(await entry.getByRole('button', { name: 'Review print' }).count(), 0)
    const retry = await page.request.post(workshop + '/api/dispatch', {
      headers: { 'x-print-partner': '1' },
      data: { ...claim, base: (await state()).version },
    })
    assert.equal(retry.status(), 409)
    assert.match(await retry.text(), /Only an unsent queue item/)
    assert.deepEqual((await state()).farm.queue.jobs[claim.job], job)
  }
  assert.deepEqual(Object.values((await state()).builds)[0].pieces, initial.pieces)
  assert.equal((await observed())[1].uploads, 1)
  assert.equal((await observed())[2].publishes, 0)
  assert.equal((await observed())[0].uploads, 0)
  await screenshot(page, lost ? 'reconcile' : 'completed')
  if (lost)
    console.log(
      'PASS lost reply, one start, reconciliation after reload, review held and duplicate dispatch refused'
    )
  assert.deepEqual(errors, [])
  console.log(
    'PASS inert file via real Next queue, clear bed, hold to confirm, one simulated upload/start, finish and no automatic inspection credit'
  )
}
run()
  .catch(async (e) => {
    console.error(
      e.message.split('Call log:')[0],
      e.stack
        ?.split('\n')
        .filter((l) => l.includes('    at '))
        .slice(-3)
    )
    if (page && !(await page.locator('[name=password]').count())) await screenshot(page, 'failure')
    process.exitCode = 1
  })
  .finally(async () => {
    if (browser) await browser.close()
    if (child.exitCode === null && child.signalCode === null) {
      child.kill('SIGINT')
      await once(child, 'exit')
    }
  })
