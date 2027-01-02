'use strict'
const http = require('node:http'),
  { once } = require('node:events')
const { run, state, click, button, assert } = require('./browser.cjs')
run(async (p, { restart }) => {
  await click(p, 'Try the example')
  await button(p, 'Check pieces').waitFor()
  const build = Object.keys((await state(p)).builds)[0]
  const model = (await state(p)).builds[build].pieces[0]
  const code = Buffer.from(
    '; printing object Gantry corner__' +
      model.id +
      ' id:0 copy 0\n; total filament used [g] = 23.4\n; synthetic metadata only\n'
  )
  let uploads = [],
    probes = 0,
    machine = 'IDLE',
    timeout = false
  const printer = http.createServer(async (req, res) => {
    const parts = []
    for await (const chunk of req) parts.push(chunk)
    const data = Buffer.concat(parts)
    res.setHeader('content-type', 'application/json')
    if (req.method === 'GET') {
      probes++
      res.end(
        JSON.stringify({
          result: { status: { print_stats: { state: 'standby' }, display_status: { progress: 0 } } },
          printer: { state: machine },
        })
      )
    } else {
      uploads.push({ path: req.url, method: req.method, data, start: req.headers['print-after-upload'] })
      if (timeout) {
        res.writeHead(408)
        res.end('{}')
      } else if (uploads.length === 1) req.socket.destroy()
      else if (uploads.length === 2) res.end(JSON.stringify({ item: { path: 'model.gcode' } }))
      else res.end('{}')
    }
  })
  printer.listen(0, '127.0.0.1')
  await once(printer, 'listening')
  const endpoint = 'http://127.0.0.1:' + printer.address().port
  async function request(path, data, status = 200) {
    const opt = { headers: { 'x-print-partner': '1' } }
    if (data instanceof Buffer || data?.file) opt.multipart = data
    else if (data) opt.data = data
    const r = await p.request.fetch(new URL('/api/' + path, p.url()).href, {
      ...opt,
      method: data ? 'POST' : 'GET',
    })
    assert.equal(r.status(), status, 'Expected ' + status + ' for ' + path + ' received ' + r.status())
    return r.json()
  }
  const base = async () => (await state(p)).version
  const command = async (command, status) =>
    request('command', { command, base: await base(), request: crypto.randomUUID() }, status)
  const farm = async (action, status) => command({ op: 'farm', action }, status)
  async function add(name, driver, nozzle = 0.4) {
    const r = await farm({
      kind: 'printer',
      printer: { name, model: 'Mock', driver, nozzle, width: 200, depth: 200, height: 200 },
    })
    await request('connect/' + r.id, { enabled: true, endpoint })
    return r.id
  }
  async function queue(printer, start) {
    const meta = { base: await base(), request: crypto.randomUUID(), printer, build, minutes: 37, start }
    const file = { name: 'model.gcode', mimeType: 'text/plain', buffer: code }
    const { report } = await request('toolpath/preview', { file, meta: JSON.stringify(meta) })
    assert.deepEqual(report.units, [model.id])
    assert.equal(report.grams, 23.4)
    meta.binding = report.binding
    await request(
      'toolpath/stage',
      { file: { ...file, buffer: Buffer.from('; changed') }, meta: JSON.stringify(meta) },
      409
    )
    const rec = await request('toolpath/stage', { file, meta: JSON.stringify(meta) })
    return rec.id
  }
  const send = async (job, target, start = false, status = 200) => {
    const { devices } = await request('farm')
    return request(
      'dispatch',
      { base: await base(), job, binding: devices[target].binding, confirm: true, start },
      status
    )
  }
  try {
    await command({ op: 'settings', settings: { integrations: ['farm'] } })
    const m = await add('Moon', 'moonraker'),
      prusa = await add('Prusa', 'prusa_link'),
      other = await add('Mismatch', 'moonraker', 0.6)
    const caTarget = await farm({
      kind: 'printer',
      printer: {
        name: 'Status only',
        model: 'Mock',
        driver: 'bambu',
        nozzle: 0.4,
        width: 200,
        depth: 200,
        height: 200,
      },
    })
    const caPath = 'connect/' + caTarget.id
    const publicCa = require('node:tls').rootCertificates[0]
    const settings = { enabled: false, endpoint, serial: 'mock', certificate: publicCa }
    await request(caPath, { ...settings, certificate: 'invalid' }, 400)
    await request(caPath, { ...settings, certificate: publicCa + '\n-----BEGIN PRIVATE KEY-----\n' }, 400)
    await request(caPath, { ...settings, enabled: true }, 400)
    await request(caPath, settings)
    assert.equal((await request(caPath)).certificate, publicCa)
    await request('connect/' + m, { enabled: true, endpoint, certificate: publicCa })
    assert.equal((await request('connect/' + m)).certificate, '')
    const id = await queue(m, false)
    assert.equal(uploads.length, 0)
    await farm({ kind: 'move', jobs: [id], printer: other }, 409)
    let r = await farm({ kind: 'move', jobs: [id], printer: prusa })
    assert.equal((await state(p)).farm.queue.jobs[id].printer, prusa)
    await farm({ kind: 'undo_queue', receipt: r.id })
    await request('connect/' + m, { enabled: false })
    await send(id, m, false, 409)
    assert.equal(uploads.length, 0)
    await request('connect/' + m, { enabled: true, endpoint })
    await send(id, m)
    assert.equal(uploads.length, 1)
    assert.ok(uploads[0].data.includes(code))
    assert.equal(uploads[0].path, '/server/files/upload')
    assert.ok(!uploads[0].data.includes(Buffer.from('\r\ntrue\r\n')))
    const job = (await state(p)).farm.queue.jobs[id]
    assert.equal(job.phase, 'unknown')
    await send(id, m, false, 409)
    p = await restart()
    await button(p, 'Check pieces').waitFor()
    assert.equal((await state(p)).farm.queue.jobs[id].phase, 'unknown')
    await send(id, m, false, 409)
    await request('reconcile', { base: await base(), job: id, attempt: 'other', sent: true }, 409)
    assert.equal(uploads.length, 1)
    await request('reconcile', { base: await base(), job: id, attempt: job.attempt, sent: false })
    assert.equal(uploads.length, 1)
    await p.reload()
    await click(p, 'Farm')
    await p.locator('[data-job="' + id + '"]').focus()
    await p.keyboard.press('q')
    await button(p, 'Send now').waitFor()
    const focused = () => p.evaluate(() => document.activeElement.dataset.job)
    const next = { id: await focused() }
    assert.ok(next.id && next.id !== id)
    assert.equal((await state(p)).farm.queue.jobs[next.id].start, false)
    assert.equal(uploads.length, 1)
    await send(next.id, m)
    assert.equal(uploads.length, 2)
    await send(next.id, m, false, 409)
    const started = await queue(prusa, true)
    await send(started, prusa, false, 409)
    const config = await request('connect/' + prusa)
    assert.equal(config.endpoint, endpoint)
    assert.equal('secret' in config, false)
    await send(started, prusa, true, 409)
    const info = await request('status/' + prusa, {})
    const clear = await request('bed/' + prusa, { observed: info.observed, clear: true })
    machine = 'STOPPED'
    const devices = (await request('farm')).devices
    await request(
      'dispatch',
      {
        job: started,
        binding: devices[prusa].binding,
        start: true,
        base: await base(),
        confirm: true,
        observed: clear.observed,
      },
      409
    )
    assert.equal((await request('farm')).devices[prusa].status.can_check, false)
    machine = 'IDLE'
    assert.equal(uploads.length, 2)
    await p.reload()
    await click(p, 'Send now')
    await click(p.locator('dialog'), 'Confirm clear bed')
    await p.getByLabel('I checked this printer and file').check()
    await click(p, 'Hold to start print')
    await p.getByText(/Released early/).waitFor()
    assert.equal(uploads.length, 2)
    await button(p, 'Hold to start print').focus()
    await p.keyboard.down('Space')
    await p.waitForTimeout(1060)
    await p.keyboard.up('Space')
    await p
      .locator('[data-job="' + started + '"]')
      .getByText('Sent', { exact: true })
      .waitFor()
    assert.equal(uploads.length, 3)
    const last = uploads[2]
    assert.equal(last.method, 'PUT')
    assert.equal(last.path, '/api/v1/files/usb/model.gcode')
    assert.deepEqual(last.data, code)
    assert.equal(last.start, '?1')
    const evidence = await farm({ kind: 'finish', job: started, failed: false })
    assert.equal((await state(p)).builds[build].pieces[0].mark, 'open')
    const inspect = await command({
      op: 'check',
      build,
      change: { kind: 'inspect', good: [model.id], retry: [], evidence: evidence.id },
    })
    assert.equal((await state(p)).builds[build].pieces[0].mark, 'verified')
    await command({ op: 'check', build, change: { kind: 'undo', burst: inspect.id } })
    assert.equal((await state(p)).farm.evidence[evidence.id].verified, null)
    assert.equal((await state(p)).builds[build].pieces[0].mark, 'open')
    assert.equal(uploads.length, 3)
    const a = await queue(m, false),
      b = await queue(m, false)
    await p.reload()
    await p.setViewportSize({ width: 390, height: 844 })
    const grid = p.getByRole('grid', { name: 'Print queue' })
    for (const width of [1440, 390]) {
      await p.setViewportSize({ width, height: 844 })
      await grid.waitFor()
      assert.ok((await grid.getByRole('row').count()) >= 2)
      assert.ok(await p.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1))
    }
    const logCount = async () => Object.keys((await state(p)).farm.queue_records).length
    const oldCount = await logCount()
    for (const id of [a, b]) await p.locator('[data-job="' + id + '"] input[name=moveJob]').check()
    await click(p, 'Move selected')
    await p.locator('dialog [name=printer]').selectOption(prusa)
    await click(p, 'Move files')
    await p.locator('dialog').waitFor({ state: 'hidden' })
    for (const job of [a, b]) assert.equal((await state(p)).farm.queue.jobs[job].printer, prusa)
    assert.equal(await logCount(), oldCount + 1)
    await p.keyboard.press('Control+z')
    await button(p, 'Undo').waitFor({ state: 'hidden' })
    for (const job of [a, b]) assert.equal((await state(p)).farm.queue.jobs[job].printer, m)
    assert.equal(await logCount(), oldCount + 2)
    await p.locator('[data-job="' + a + '"]').focus()
    await p.keyboard.press('Alt+ArrowDown')
    await button(p, 'Undo').waitFor()
    assert.equal(await focused(), a)
    assert.equal(await logCount(), oldCount + 3)
    assert.equal(uploads.length, 3)
    timeout = true
    await send(b, m)
    await send(b, m, false, 409)
    assert.equal((await state(p)).farm.queue.jobs[b].phase, 'unknown')
    assert.equal(uploads.length, 4)
    const manual = await queue(caTarget.id, true)
    await p.reload()
    const entry = p.locator('[data-job="' + manual + '"]')
    await entry.getByText(/Manual handoff/).waitFor()
    assert.equal(await button(entry, 'Send now').count(), 0)
    const [download] = await Promise.all([p.waitForEvent('download'), click(entry, 'Download file')])
    assert.equal(download.suggestedFilename(), 'model.gcode')
    assert.deepEqual(require('node:fs').readFileSync(await download.path()), code)
    assert.equal((await state(p)).farm.queue.jobs[manual].phase, 'queued')
    await click(entry, 'Remove')
    await entry.getByText('Removed', { exact: true }).waitFor()
    assert.match(await entry.innerText(), /Manual handoff/)
    assert.doesNotMatch(await entry.innerText(), /Upload only|Upload and start|After handoff/)
    assert.equal(await button(entry, 'Download file').count(), 0)
    assert.equal((await state(p)).farm.queue.jobs[manual].start, false)
    assert.equal(uploads.length, 4)
    console.log(
      'PASS simulated Moonraker drop, repeat and restart blocked, explicit reconciliation, successful upload-only, Prusa single start, evidence and undo. Uploads ' +
        uploads.length +
        ', status reads ' +
        probes
    )
  } finally {
    printer.closeAllConnections()
    printer.close()
  }
})
