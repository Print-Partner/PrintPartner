'use strict'
const { run, click, button, shot, state, assert } = require('./browser.cjs')
const { once } = require('node:events')
const http = require('node:http')
run(async (p, { restart }) => {
  let reading = { state: 'standby' },
    uploads = 0
  const server = http.createServer(async (req, res) => {
    res.setHeader('content-type', 'application/json')
    if (req.method === 'GET') {
      if (reading.state === 'offline') {
        res.writeHead(503)
        res.end('{}')
        return
      }
      if (req.url === '/api/v1/status')
        return res.end(JSON.stringify({ printer: { state: reading.state }, job: { id: 18, progress: 45 } }))
      if (req.url === '/api/v1/job')
        return res.end(
          JSON.stringify({
            id: 18,
            state: reading.state,
            file: { display_name: 'Frame holder.bgcode', name: 'FRAME~1.BGC' },
          })
        )
      res.end(JSON.stringify({ result: { status: { print_stats: reading } } }))
      return
    }
    for await (const _ of req) {
    }
    if (++uploads === 2) {
      req.socket.destroy()
      return
    }
    res.end(JSON.stringify({ item: { path: 'bracket.gcode' } }))
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  const api = async (path, data, status = 200) => {
    const options = { headers: { 'x-print-partner': '1' } }
    if (data?.file) options.multipart = data
    else if (data) options.data = data
    const res = await p.request.fetch(new URL('/api/' + path, p.url()).href, {
      ...options,
      method: data ? 'POST' : 'GET',
    })
    assert.equal(res.status(), status, path)
    return res.json()
  }
  try {
    await click(p, 'Try the example')
    await button(p, 'Check pieces').waitFor()
    const [build, b] = Object.entries((await state(p)).builds)[0]
    const unit = b.pieces[0].id
    const base = async () => (await state(p)).version
    const command = async (command) =>
      api('command', { base: await base(), request: crypto.randomUUID(), command })
    await command({ op: 'settings', settings: { integrations: ['farm'] } })
    const { id: printer } = await command({
      op: 'farm',
      action: {
        kind: 'printer',
        printer: {
          name: 'Orchid',
          model: 'Core',
          driver: 'moonraker',
          width: 250,
          depth: 250,
          height: 250,
          nozzle: 0.4,
        },
      },
    })
    await api('connect/' + printer, { endpoint: 'http://127.0.0.1:' + server.address().port, enabled: true })
    const sample = async (state, filename = 'prints/bracket.gcode', status = 200) => {
      reading = { state, filename }
      return api('status/' + printer, {}, status)
    }
    const stage = async () => {
      const file = {
        name: 'bracket.gcode',
        mimeType: 'text/plain',
        buffer: Buffer.from('; printing object corner__' + unit + ' id:0\n'),
      }
      const meta = {
        build,
        base: await base(),
        request: crypto.randomUUID(),
        printer,
        minutes: 10,
        start: false,
      }
      const { report } = await api('toolpath/preview', { file, meta: JSON.stringify(meta) })
      assert.deepEqual(report.units, [unit])
      const { id: job } = await api('toolpath/stage', {
        file,
        meta: JSON.stringify({ ...meta, binding: report.binding }),
      })
      await api('dispatch', {
        base: await base(),
        job,
        binding: (await api('farm')).devices[printer].binding,
        confirm: true,
        start: false,
      })
      return job
    }
    const reviews = async () => (await api('farm')).reviews
    const job = await stage()
    const before = await base()
    await sample('printing')
    await sample('paused')
    await sample('offline', '', 502)
    assert.deepEqual(await reviews(), [])
    reading = { state: 'printing', filename: 'bracket.gcode' }
    p = await restart()
    await button(p, 'Check pieces').waitFor()
    await sample('complete', '')
    await sample('complete')
    const [r] = await reviews()
    assert.equal((await reviews()).length, 1)
    assert.equal(r.file, 'bracket.gcode')
    assert.deepEqual(r.jobs, [job])
    assert.equal(await base(), before)
    assert.deepEqual((await state(p)).farm.evidence, {})
    p = await restart()
    await click(p, 'All production')
    await button(p, 'Review print').waitFor()
    assert.equal((await reviews())[0].id, r.id)
    await button(p, 'Needs attention · 1').waitFor()
    await shot(p, 'print-inbox')
    await click(p, 'Review print')
    assert.equal(await p.locator('dialog [name=match]').inputValue(), 'job/' + job)
    await click(p, 'Save print record')
    await button(p, 'Inspect now').waitFor()
    assert.deepEqual(await reviews(), [])
    await api('observations/' + r.id, { kind: 'record', job, failed: false, base: before }, 409)
    const saved = await state(p)
    assert.equal(saved.farm.queue.jobs[job].phase, 'finished')
    assert.deepEqual(saved.farm.evidence[r.id].units, [unit])
    assert.deepEqual(saved.builds[build].pieces, b.pieces)
    assert.deepEqual(Object.keys(saved.farm.evidence), [r.id])
    await sample('printing', 'external__' + unit + '.gcode')
    await sample('error', '')
    const [failed] = await reviews()
    assert.equal(failed.outcome, 'failed')
    assert.equal(failed.hint.unit, unit)
    await click(p, 'Today')
    await click(p, 'Review print')
    assert.equal(await p.locator('dialog [name=outcome]').inputValue(), 'failed')
    await click(p, 'Save print record')
    await p.waitForFunction(() => !document.querySelector('dialog').open)
    assert.equal((await state(p)).farm.evidence[failed.id].failed, true)
    await sample('printing', 'strange.gcode')
    await sample('standby', 'previous.gcode')
    await sample('standby', 'previous.gcode')
    assert.equal((await reviews()).length, 1)
    assert.equal((await reviews())[0].outcome, 'uncertain')
    await click(p, 'Farm')
    await click(p, 'Review print')
    assert.equal(await p.locator('dialog [name=outcome]').inputValue(), '')
    await click(p, 'Close')
    await click(p, 'Dismiss report for strange.gcode')
    await click(p, 'Dismiss report')
    await p.locator('#recognition').getByText('Detected prints').waitFor({ state: 'hidden' })
    const uncertain = await stage()
    await sample('printing')
    await sample('cancelled')
    const [blocked] = await reviews()
    assert.equal(blocked.unknown, uncertain)
    await api(
      'observations/' + blocked.id,
      { kind: 'record', base: await base(), job: uncertain, failed: true },
      409
    )
    const pending = (await state(p)).farm.queue.jobs[uncertain]
    assert.equal(pending.phase, 'unknown')
    await api('reconcile', { base: await base(), job: uncertain, attempt: pending.attempt, sent: true })
    assert.deepEqual((await reviews())[0].jobs, [uncertain])
    await command({ op: 'farm', action: { kind: 'finish', job: uncertain, failed: true } })
    assert.equal((await reviews())[0].recorded, true)
    await api('observations/' + blocked.id, { kind: 'record', base: await base(), failed: true, build }, 409)
    await api('observations/' + blocked.id, { kind: 'dismiss' })
    await sample('printing')
    await sample('complete')
    assert.equal((await reviews()).length, 1)
    assert.deepEqual((await reviews())[0].jobs, [])
    await api('observations/' + (await reviews())[0].id, { kind: 'dismiss' })
    const again = await stage()
    await sample('printing')
    await sample('cancelled')
    await sample('printing')
    await sample('complete')
    const pair = await reviews()
    assert.deepEqual(
      pair.map((r) => r.outcome),
      ['failed', 'complete']
    )
    await api('observations/' + pair[0].id, { kind: 'record', base: await base(), failed: true, job: again })
    p = await restart()
    await button(p, 'Farm').waitFor()
    const [retry] = await reviews()
    assert.equal(retry.recorded, false)
    assert.deepEqual(retry.jobs, [again])
    await api('observations/' + retry.id, { kind: 'record', base: await base(), failed: false, job: again })
    const done = (await state(p)).farm
    assert.equal(done.evidence[pair[0].id].failed, true)
    assert.equal(done.evidence[retry.id].failed, false)
    assert.deepEqual(done.evidence[retry.id].units, [unit])
    assert.equal(uploads, 3)
    const { id: prusa } = await command({
      op: 'farm',
      action: {
        kind: 'printer',
        printer: {
          name: 'Mini',
          model: 'Mini',
          driver: 'prusa_link',
          width: 180,
          depth: 180,
          height: 180,
          nozzle: 0.4,
        },
      },
    })
    await api('connect/' + prusa, { endpoint: 'http://127.0.0.1:' + server.address().port, enabled: true })
    reading = { state: 'FINISHED', filename: 'bracket.gcode' }
    await api('status/' + prusa, {})
    assert.deepEqual(await reviews(), [])
    reading = { state: 'PRINTING' }
    const live = await api('status/' + prusa, {})
    assert.equal(live.file, 'Frame holder.bgcode')
    reading = { state: 'FINISHED' }
    await api('status/' + prusa, {})
    const [prusaRun] = await reviews()
    assert.equal(prusaRun.file, 'Frame holder.bgcode')
    assert.equal(prusaRun.outcome, 'complete')
    assert.deepEqual((await state(p)).builds[build].pieces, b.pieces)
    console.log(
      'PASS print detection, restart, duplicate samples, outcomes, outside match, manual finish and unknown send'
    )
  } finally {
    server.closeAllConnections()
    server.close()
  }
})
