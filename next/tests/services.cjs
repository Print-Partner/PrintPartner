'use strict'
const { run, state, click, button, assert, shot } = require('./browser.cjs')
const http = require('node:http'),
  { once } = require('node:events')
const { setTimeout: delay } = require('node:timers/promises')
run(async (p, { restart, host, other }) => {
  await click(p, 'Try the example')
  await button(p, 'Check pieces').waitFor()
  const s = await state(p),
    [build] = Object.keys(s.builds)
  const plan = s.builds[build].revisions.at(-1).plan
  const color = plan.parts[0].color.slice(1)
  const token = crypto.randomUUID()
  const notices = [],
    charges = []
  let inventoryOffline = false,
    unavailable = !process.env.PP_SOAK_SECONDS
  let reads = 0
  const simulator = http.createServer(async (req, res) => {
    const chunks = []
    for await (const chunk of req) chunks.push(chunk)
    const body = chunks.length ? JSON.parse(Buffer.concat(chunks)) : null
    const spool = {
      id: 31,
      filament: { material: 'ABS', color_hex: color, name: 'Copper' },
      remaining_weight: 120.5,
      archived: false,
    }
    res.setHeader('content-type', 'application/json')
    if (req.headers.authorization !== 'Bearer ' + token) {
      res.writeHead(401)
      res.end('{}')
      return
    }
    switch (req.url) {
      case '/api/states/sensor.petals':
        res.end(
          JSON.stringify({
            entity_id: 'sensor.petals',
            state: 'Printing',
            attributes: { progress: '42%', filename: 'petals.gcode' },
          })
        )
        return
      case '/api/v1/spool':
        reads++
        if (inventoryOffline) {
          res.writeHead(503)
          res.end('{}')
          return
        }
        res.end(
          JSON.stringify([
            spool,
            { ...spool, id: 32, archived: true },
            { ...spool, id: 33, remaining_weight: null },
          ])
        )
        return
      case '/api/v1/spool/31':
        if (unavailable) return res.writeHead(503).end('{}')
        res.end(JSON.stringify(spool))
        return
      case '/api/v1/spool/31/use':
        charges.push([req.method, body])
        req.socket.destroy()
        return
      case '/events':
        notices.push(body)
        res.end('{}')
        return
      default:
        res.writeHead(404)
        res.end('{}')
    }
  })
  simulator.listen(0, '127.0.0.1')
  await once(simulator, 'listening')
  const endpoint = 'http://127.0.0.1:' + simulator.address().port
  async function api(path, data, code = 200) {
    const r = await p.request.fetch(new URL('/api/' + path, p.url()).href, {
      method: data ? 'POST' : 'GET',
      headers: { 'x-print-partner': '1' },
      data,
    })
    assert.equal(r.status(), code, path + ' returned ' + r.status())
    return r.json()
  }
  const command = async (command) =>
    api('command', { command, request: crypto.randomUUID(), base: (await state(p)).version })
  const wait = async (valid) => {
    for (let i = 0; i < 70; i++) {
      const { history } = await api('services')
      if (valid(history)) return history
      await delay(80)
    }
    throw Error('Outbox did not reach expected state')
  }
  try {
    const input = (k) => p.locator('dialog [name="' + k + '"]')
    await api('spoolman', {}, 409)
    assert.equal(reads, 0)
    await click(p, 'Stock')
    await click(p, 'Spoolman')
    await button(p, 'Set up').first().click()
    await input('endpoint').fill(endpoint)
    await input('token').fill(token)
    await input('automatic').check()
    await click(p, 'Save and enable')
    await click(p, 'Refresh inventory')
    await p.getByText('Copper #31', { exact: true }).waitFor()
    await api('spoolman', {})
    const spools = (await state(p)).stock.spools
    assert.equal(Object.keys(spools).length, 2)
    const id = Object.keys(spools).find((k) => spools[k].remote === '31')
    assert.equal(spools[id].grams, 120.5)
    assert.equal(Object.values(spools).find((x) => x.remote === '33').grams, null)
    assert.equal(reads, 2)
    await api('services/webhook', {
      endpoint: endpoint + '/events',
      token,
      enabled: true,
      events: ['inspected'],
    })
    await command({ op: 'settings', settings: { integrations: ['farm'] } })
    const printer = (
      await command({
        op: 'farm',
        action: {
          kind: 'printer',
          printer: {
            name: 'Petals',
            model: 'Mock',
            driver: 'home_assistant',
            nozzle: 0.4,
            width: 220,
            depth: 220,
            height: 220,
          },
        },
      })
    ).id
    await api('connect/' + printer, { enabled: true, endpoint, secret: token, serial: 'sensor.petals' })
    const t = await api('status/' + printer, {})
    assert.deepEqual([t.state, t.percent, t.file], ['Printing', 42, 'petals.gcode'])
    plan.parts[0].spool = id
    await command({ op: 'draft', build, plan })
    await command({ op: 'accept', build })
    const balance = async () => (await api('state')).estimates[build].pinned[id].stock
    assert.equal(await balance(), 120.5)
    let reviewStock
    if (!process.env.PP_SOAK_SECONDS) {
      const { key } = await api('assistant-key', {})
      const tool = async (name, args = {}) => {
        const r = await p.request.post(new URL('/mcp', p.url()).href, {
          headers: { authorization: 'Bearer ' + key },
          data: { jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } },
        })
        assert.equal(r.status(), 200)
        const { result } = await r.json()
        assert.equal(result.isError, false)
        return result.structuredContent.result
      }
      const local = (
        await command({
          op: 'stock',
          change: {
            kind: 'spool',
            spool: { label: 'Local', material: 'ABS', color: '#' + color, grams: 200 },
          },
        })
      ).id
      const profile = (await state(p)).farm.printers[printer]
      await command({
        op: 'farm',
        action: { kind: 'printer', id: printer, printer: { ...profile, slots: { 1: id } } },
      })
      const second = (
        await command({
          op: 'farm',
          action: { kind: 'printer', printer: { ...profile, name: 'Local bed', slots: { 1: local } } },
        })
      ).id
      const stage = async (target, index) => {
        const unit = s.builds[build].pieces[index].id
        const file = {
          name: 'part-' + index + '.gcode',
          mimeType: 'text/plain',
          buffer: Buffer.from('; printing object bracket__' + unit + ' id:0\n'),
        }
        const meta = {
          build,
          base: (await state(p)).version,
          printer: target,
          request: crypto.randomUUID(),
          minutes: 20,
          start: false,
        }
        const upload = async (mode, binding) => {
          const r = await p.request.post(new URL('/api/toolpath/' + mode, p.url()).href, {
            headers: { 'x-print-partner': '1' },
            multipart: { file, meta: JSON.stringify({ ...meta, binding }) },
          })
          assert.equal(r.status(), 200)
          return r.json()
        }
        const { report } = await upload('preview')
        assert.deepEqual(report.units, [unit])
        await upload('stage', report.binding)
        return meta.request
      }
      const free = await stage(printer, 6),
        stuck = await stage(printer, 2),
        move = await stage(second, 3)
      reviewStock = async (current) => {
        const grams = current ? 120.5 : null
        assert.equal((await tool('list_stock')).spools[id].grams, grams)
        assert.equal((await tool('get_plan_review', { build })).estimate.pinned[id].stock, grams)
        assert.equal((await api('review', { build, plan, resolve: {} })).estimate.pinned[id].stock, grams)
        const schedule = (await api('farm')).suggestions
        assert.equal(schedule[free].printer, null)
        assert.equal(schedule[stuck].offset, 20)
        assert.equal(schedule[move].printer, current ? printer : null)
        const match = (await api('targets/' + move)).targets.find((t) => t.printer === printer)
        assert.equal(match.reason, current ? 'Matched material, color, slot and weight' : 'Stock unknown')
        if (!current) {
          assert.equal(schedule[free].reason, 'Refresh inventory before moving this job')
          const base = (await state(p)).version
          await api(
            'command',
            {
              request: crypto.randomUUID(),
              base,
              command: { op: 'farm', action: { kind: 'reflow', moves: { [move]: printer } } },
            },
            409
          )
          assert.equal((await state(p)).version, base)
        }
      }
      await reviewStock(true)
    }
    const watcher = await other()
    await click(watcher, 'Stock')
    const label = watcher.getByText('Last recorded · 120.5 g', { exact: true })
    await watcher.getByText('Copper #31', { exact: true }).waitFor()
    assert.equal(await label.count(), 0)
    inventoryOffline = true
    await api('spoolman', {}, 502)
    assert.equal(await balance(), null)
    assert.equal((await state(p)).stock.spools[id].grams, 120.5)
    await label.waitFor({ timeout: 4000 })
    await shot(watcher, 'stale-inventory')
    if (reviewStock) await reviewStock(false)
    inventoryOffline = false
    await api('spoolman', {})
    assert.equal(await balance(), 120.5)
    await label.waitFor({ state: 'hidden', timeout: 4000 })
    const units = s.builds[build].pieces.slice(0, 2).map((v) => v.id)
    const evidence = (
      await command({
        op: 'farm',
        action: { kind: 'evidence', build, printer, units, grams: 20, name: 'Outside print', failed: false },
      })
    ).id
    const inspect = {
      op: 'check',
      build,
      change: { kind: 'inspect', evidence, good: [units[0]], retry: [units[1]] },
    }
    const burst = await command(inspect)
    if (unavailable) {
      const failed = (rows) => rows.find((r) => r.service === 'spoolman' && r.status === 'failed')
      const attempt = failed(await wait(failed))
      assert.equal(await balance(), null)
      await label.waitFor({ timeout: 4000 })
      assert.deepEqual(charges, [])
      unavailable = false
      await api('spoolman', {})
      await label.waitFor({ state: 'hidden', timeout: 4000 })
      await api('deliveries/' + attempt.id + '/retry', {})
    }
    const rows = await wait(
      (rows) => rows.some((r) => r.status === 'unknown') && rows.some((r) => r.status === 'applied')
    )
    const row = rows.find((r) => r.status === 'unknown')
    assert.equal(row.details.before, 120.5)
    await label.waitFor({ timeout: 4000 })
    await watcher.close()
    assert.equal(await balance(), null)
    assert.deepEqual(charges, [['PUT', { use_weight: 10 }]])
    assert.equal(notices.length, 1)
    assert.equal(notices[0].event, 'inspected')
    assert.deepEqual(Object.keys(notices[0]).sort(), ['at', 'event', 'version'])
    assert.ok(!JSON.stringify(await api('services')).includes(token))
    const verifySoak = process.env.PP_SOAK_SECONDS
      ? await require('./soak.cjs')({
          p,
          host,
          build,
          command,
          api,
          checkCharges: () => assert.deepEqual(charges, [['PUT', { use_weight: 10 }]]),
        })
      : null
    p = await restart()
    if (verifySoak) await verifySoak(p)
    await click(p, 'Settings')
    await click(p, 'Delivery log')
    await button(p, 'Already deducted').waitFor()
    await shot(p, 'deliveries')
    await click(p, 'Already deducted')
    await button(p, 'Already deducted').waitFor({ state: 'hidden' })
    await api('deliveries/' + row.id + '/retry', {}, 409)
    await command({ op: 'check', build, change: { kind: 'undo', burst: burst.id } })
    await command(inspect)
    await wait((rows) => rows.filter((v) => v.service === 'webhook' && v.status === 'applied').length === 2)
    assert.equal(charges.length, 1)
    assert.equal((await state(p)).builds[build].pieces[1].mark, 'retry')
    await api('spoolman', {})
    assert.equal(await balance(), 120.5)
    await api('services/spoolman', { enabled: false })
    assert.equal(await balance(), null)
    await api('spoolman', {}, 409)
    assert.equal(reads, process.env.PP_SOAK_SECONDS ? 5 : 6)
    console.log(
      'PASS Spoolman refresh, open-window stock invalidation, exactly one usage across restart and undo, redacted webhook and Home Assistant' +
        (reviewStock ? ', failed preflight, stale routing, MCP and estimates' : '')
    )
  } finally {
    simulator.closeAllConnections()
    simulator.close()
  }
})
