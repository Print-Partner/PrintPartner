'use strict'
const { run, click, button, shot, state, assert } = require('./browser.cjs')
const { once } = require('node:events')
const http = require('node:http')
run(async (p, { restart }) => {
  let reading = { state: 'standby' },
    printerState = 'PRINTING',
    job = 'ATTENTION'
  const writes = [],
    messages = []
  const server = http.createServer((req, res) => {
    if (req.method === 'POST' && req.url === '/events') {
      let payload = ''
      req.on('data', (chunk) => {
        payload += chunk
      })
      req.on('end', () => {
        messages.push(JSON.parse(payload))
        res.end('{}')
      })
      return
    }
    if (req.method !== 'GET') writes.push(req.method)
    res.setHeader('content-type', 'application/json')
    if (req.url === '/api/v1/status')
      return res.end(
        JSON.stringify({ printer: { state: printerState }, job: { id: 4, filename: 'test.gcode' } })
      )
    if (req.url === '/api/v1/job' && typeof job === 'number') return res.writeHead(job).end()
    if (req.url === '/api/v1/job' && job === null) return res.writeHead(503).end('{}')
    if (req.url === '/api/v1/job') return res.end(JSON.stringify({ id: 4, state: job }))
    if (!reading) {
      res.writeHead(503)
      res.end('{}')
      return
    }
    res.end(JSON.stringify({ result: { status: { print_stats: reading } } }))
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  const api = async (path, data, code = 200) => {
    const config = { headers: { 'x-print-partner': '1' }, method: data ? 'POST' : 'GET' }
    if (data?.file) config.multipart = data
    else if (data) config.data = data
    const r = await p.request.fetch(new URL('/api/' + path, p.url()).href, config)
    assert.equal(r.status(), code, path)
    return r.json()
  }
  const base = async () => (await state(p)).version
  const command = async (command) =>
    (await api('command', { base: await base(), request: crypto.randomUUID(), command })).id
  const printer = async (name, driver, slots = {}) => {
    const id = await command({
      op: 'farm',
      action: {
        kind: 'printer',
        printer: { name, driver, slots, model: 'Core', width: 250, height: 250, depth: 250, nozzle: 0.4 },
      },
    })
    await api('connect/' + id, { enabled: true, endpoint: 'http://127.0.0.1:' + server.address().port })
    return id
  }
  try {
    await click(p, 'Try the example')
    await button(p, 'Check pieces').waitFor()
    const [build, b] = Object.entries((await state(p)).builds)[0]
    const { material, color } = b.revisions[0].plan.parts[0]
    const unit = b.pieces[0].id
    await command({ op: 'settings', settings: { integrations: ['farm'] } })
    const spool = await command({
      op: 'stock',
      change: { kind: 'spool', spool: { label: 'Poppy', material, color, grams: 250 } },
    })
    const moon = await printer('Orchid', 'moonraker', { 1: spool })
    const mini = await printer('Mini', 'prusa_link')
    const sample = async () => api('status/' + moon, {}, reading ? 200 : 502)
    const alerts = async (k) => (await api('watch/' + k)).alerts
    const report = async () => (await api('activity?range=day')).devices[moon]
    const file = {
      name: 'frame.gcode',
      mimeType: 'text/plain',
      buffer: Buffer.from('; printing object bracket__' + unit + ' id:0\n'),
    }
    const meta = {
      build,
      base: await base(),
      request: crypto.randomUUID(),
      printer: moon,
      minutes: 10,
      start: false,
    }
    const preview = await api('toolpath/preview', { file, meta: JSON.stringify(meta) })
    assert.deepEqual(preview.report.units, [unit])
    await api('toolpath/stage', { file, meta: JSON.stringify({ ...meta, binding: preview.report.binding }) })
    const start = await sample()
    assert.equal((await report()).waiting, false)
    await api('bed/' + moon, { observed: start.observed, clear: true })
    assert.equal((await report()).waiting, true)
    const profile = (await state(p)).farm.printers[moon]
    const update = (printer) => command({ op: 'farm', action: { kind: 'printer', id: moon, printer } })
    await update({ ...profile, slots: { 1: null } })
    assert.equal((await report()).waiting, false)
    await update({ ...profile, maintenance: true })
    assert.equal((await report()).waiting, false)
    await update(profile)
    assert.equal((await report()).waiting, true)
    const prior = await state(p)
    await api('services/webhook', {
      enabled: true,
      endpoint: 'http://127.0.0.1:' + server.address().port + '/events',
      events: ['attention'],
    })
    reading = { state: 'error', message: 'Filament runout at test fixture, private detail' }
    await sample()
    await sample()
    assert.equal((await report()).waiting, false)
    const [fault] = await alerts(moon)
    assert.deepEqual(fault.signal, {
      kind: 'failure',
      source: 'Moonraker',
      code: 'error',
      message: 'Filament ran out',
    })
    assert.equal((await alerts(moon)).length, 1)
    assert.ok(!JSON.stringify(await api('farm')).includes('private detail'))
    for (let i = 0; i < 75 && !messages.length; i++) await require('node:timers/promises').setTimeout(80)
    assert.equal(messages.length, 1)
    assert.deepEqual(Object.keys(messages[0]).sort(), ['at', 'event', 'version'])
    assert.equal(messages[0].event, 'attention')
    await api('services/webhook', { enabled: false })
    reading = null
    await sample()
    assert.deepEqual(await alerts(moon), [fault])
    reading = { state: 'error', message: 'Filament runout' }
    p = await restart()
    await sample()
    assert.deepEqual(await alerts(moon), [fault])
    const detail = await api('status/' + mini, {})
    assert.equal(detail.signals[0].kind, 'attention')
    assert.equal((await alerts(mini))[0].signal.source, 'PrusaLink')
    await p.evaluate(() => {
      window.alertsShown = []
      window.Notification = class {
        static permission = 'granted'
        static async requestPermission() {
          return this.permission
        }
        constructor(_, data) {
          this.body = data.body
          alertsShown.push(this)
        }
        close() {
          this.closed = true
        }
      }
    })
    await click(p, 'Settings')
    await click(p, 'Enable bed alerts')
    await button(p, 'Disable bed alerts').waitFor()
    await click(p, 'Farm')
    await p.getByText(/Filament ran out/).waitFor()
    await p.getByText(/Check the printer · PrusaLink/).waitFor()
    await shot(p, 'device-alerts')
    await api('services/webhook', {
      enabled: true,
      endpoint: 'http://127.0.0.1:' + server.address().port + '/events',
      events: ['attention'],
    })
    reading = { state: 'standby' }
    await sample()
    await sample()
    assert.deepEqual(
      (await alerts(moon)).map((a) => a.signal.kind),
      ['cleared', 'failure']
    )
    assert.equal((await report()).ready, false)
    printerState = 'FINISHED'
    for (job of [null, 204, 404, '', '   ', {}]) {
      const gap = await api('status/' + mini, {})
      assert.equal(gap.job_detail_unavailable, true)
      assert.equal(gap.can_check, false)
      await api('bed/' + mini, { observed: gap.observed, clear: true }, 409)
      assert.deepEqual(gap.signals, detail.signals)
    }
    assert.deepEqual(
      (await api('farm')).reviews.filter((r) => r.printer === mini),
      []
    )
    assert.equal((await api('activity?range=day')).devices[mini].ready, false)
    assert.deepEqual(
      (await alerts(mini)).map((a) => a.signal?.kind),
      ['attention']
    )
    printerState = 'PRINTING'
    job = 'PRINTING'
    await api('status/' + mini, {})
    assert.deepEqual(
      (await alerts(mini)).map((a) => a.signal.kind),
      ['cleared', 'attention']
    )
    await click(p, 'Builds')
    await click(p, 'Farm')
    await p.waitForFunction(() => alertsShown.length >= 2)
    assert.deepEqual((await p.evaluate(() => alertsShown.map((n) => n.body))).sort(), [
      'Mini · Cleared · Check the printer',
      'Orchid · Cleared · Filament ran out',
    ])
    await p.evaluate(() => alertsShown[0].onclick())
    await p.getByRole('heading', { name: 'Today', exact: true }).waitFor()
    assert.equal(messages.length, 1)
    assert.equal((await api('services')).history.filter((n) => n.service === 'webhook').length, 1)
    await api('services/webhook', { enabled: false })
    printerState = job = 'FINISHED'
    const finish = await api('status/' + mini, {})
    assert.equal(finish.can_check, true)
    await api('status/' + mini, {})
    const closed = (await api('farm')).reviews.filter((r) => r.printer === mini)
    assert.deepEqual(
      closed.map((r) => [r.outcome, r.file, r.recorded]),
      [['complete', 'test.gcode', false]]
    )
    reading = { state: 'paused' }
    await sample()
    const beforeReset = await alerts(moon)
    assert.equal(beforeReset[0].signal.kind, 'attention')
    await api('connect/' + moon, { enabled: false })
    assert.deepEqual((await api('farm')).devices[moon].watch.signals, [])
    await api('connect/' + moon, { enabled: true, endpoint: 'http://127.0.0.1:' + server.address().port })
    reading = { state: 'standby' }
    await sample()
    assert.deepEqual(await alerts(moon), beforeReset)
    assert.deepEqual(await state(p), prior)
    assert.deepEqual(writes, [])
    console.log(
      'PASS clear-bed queue match with loaded spool, missing stock and maintenance, printer errors, sparse job attention, bed rejection, rebind and recovery without credit'
    )
  } finally {
    server.closeAllConnections()
    server.close()
  }
})
