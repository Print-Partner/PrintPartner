'use strict'
const { run, click, button, shot, state, assert } = require('./browser.cjs')
const printerDns = require('./printer-dns.cjs')
const { once } = require('node:events')
const http = require('node:http')

run(async (p, { restart }) => {
  const names = [],
    reads = []
  const dns = printerDns((name) => {
    names.push(name)
    if (name === 'prusa-core-one') return [[192, 168, 4, 27]]
    if (name === 'studio') return [[192, 168, 4, 28]]
    return []
  })
  const stats = '/printer/objects/query?print_stats&configfile=settings'
  const routes = {
    '/api/v1/status': { printer: { state: 'PRINTING' }, job: { id: 13 } },
    '/api/version': { firmware: '6.1.3', api: '0.1' },
    '/api/v1/info': { nozzle_diameter: 0.6, name: 'private' },
    [stats]: {
      result: {
        status: {
          print_stats: { state: 'standby' },
          configfile: { settings: { extruder: { nozzle_diameter: '0.25' } } },
        },
      },
    },
    '/printer/info': { result: { software_version: 'v0.13', hostname: 'private' } },
  }
  const server = http.createServer((req, res) => {
    reads.push(req.url)
    assert.equal(req.method, 'GET')
    assert.equal(req.headers.authorization || req.headers['x-api-key'] || req.headers.cookie, undefined)
    const value = routes[req.url]
    if (value === 'disconnect') return req.socket.destroy()
    if (value === 'stall') return
    if (typeof value === 'number') return res.writeHead(value, { Location: '/unexpected' }).end()
    res.end(JSON.stringify(value))
  })
  server.listen(0, '127.0.0.1')
  await Promise.all([once(server, 'listening'), once(dns, 'listening')])
  try {
    const args = ['--printer-dns', '127.0.0.1:' + dns.address().port]
    p = await restart(args)
    await p.setViewportSize({ width: 1440, height: 960 })
    const endpoint = 'http://127.0.0.1:' + server.address().port
    const api = async (path, data, code = 200) => {
      const r = await p.request.fetch(new URL('/api/' + path, p.url()).href, {
        method: data ? 'POST' : 'GET',
        headers: { 'x-print-partner': '1' },
        data,
      })
      assert.equal(r.status(), code, path)
      if (code === 200) return r.json()
    }
    const search = 'nearby/by-driver/prusa_link'
    const probe = 'identify/by-driver/'
    const field = (k) => p.locator('dialog [name="' + k + '"]')
    const host = () => p.locator('#printerHost')
    const find = async (name) => {
      await click(p, 'Find by name or address')
      await host().fill(name)
      await host().press('Enter')
    }
    await click(p, 'Farm')
    await click(p, 'Find all printers')
    await api(search, { hostname: 'studio' }, 409)
    await api(probe + 'prusa_link', { endpoint }, 409)
    assert.deepEqual(names, [])
    await click(p.getByRole('dialog'), 'Open Settings')
    await click(p, 'Enable Farm')
    await button(p, 'Disable Farm').waitFor()
    await click(p, 'Farm')
    const before = await state(p)
    assert.deepEqual(before.farm.printers, {})
    await find('prusa-core-one')
    await button(p, 'Use address').waitFor()
    await shot(p, 'find-printers')
    await click(p, 'Use address')
    await click(p, 'Review printer')
    await field('name').waitFor()
    const values = () =>
      Promise.all(['name', 'model', 'width', 'depth', 'height', 'nozzle'].map((k) => field(k).inputValue()))
    assert.deepEqual(await values(), ['Prusa CORE One', 'Prusa CORE One', '250', '220', '270', '0.4'])
    await shot(p, 'review-printer')
    await click(p, 'Cancel')
    assert.deepEqual(await state(p), before)
    assert.deepEqual(reads, [])
    await click(p, 'Find by name or address')
    for (const url of ['http://203.0.113.4', 'http://127.0.0.1:0', 'http://127.0.0.1/path']) {
      await field('endpoint').fill(url)
      await click(p, 'Review printer')
      await p
        .locator('#error')
        .getByText(/private LAN/)
        .waitFor()
    }
    await field('endpoint').fill(endpoint)
    await click(p, 'Check address')
    await p.getByText(/Status received · PrusaLink · PRINTING · Version 6.1.3 · Nozzle 0.6 mm/).waitFor()
    await shot(p, 'check-address')
    await click(p, 'Review printer')
    assert.deepEqual(await values(), ['', '', '', '', '', '0.6'])
    await click(p, 'Cancel')
    assert.deepEqual(reads.sort(), ['/api/v1/info', '/api/v1/status', '/api/version'])
    reads.length = 0
    assert.deepEqual(await api(probe + 'moonraker', { endpoint }), {
      driver: 'moonraker',
      endpoint,
      outcome: 'status',
      state: 'standby',
      version: 'v0.13',
      nozzle_mm: 0.25,
    })
    assert.deepEqual(reads, [stats, '/printer/info'])
    reads.length = 0
    for (const [body, outcome] of [
      [401, 'login_required'],
      [403, 'login_required'],
      [404, 'mismatch'],
      [{}, 'mismatch'],
      [302, 'unavailable'],
      [503, 'unavailable'],
      ['disconnect', 'unreachable'],
      ['stall', 'unreachable'],
    ]) {
      routes['/api/v1/status'] = body
      assert.deepEqual(await api(probe + 'prusa_link', { endpoint }), {
        driver: 'prusa_link',
        endpoint,
        outcome,
      })
      assert.deepEqual(reads.splice(0), ['/api/v1/status'])
    }
    routes['/api/v1/status'] = { printer: { state: 'IDLE' } }
    routes['/api/v1/info'] = { nozzle_diameter: 500 }
    routes['/api/version'] = 404
    assert.deepEqual(await api(probe + 'prusa_link', { endpoint }), {
      driver: 'prusa_link',
      endpoint,
      outcome: 'status',
      state: 'IDLE',
      version: null,
      nozzle_mm: null,
    })
    assert.deepEqual(reads.splice(0).sort(), ['/api/v1/info', '/api/v1/status', '/api/version'])
    await api(probe + 'bambu', { endpoint }, 400)
    await api(probe + 'prusa_link', { endpoint, secret: 'unused' }, 422)
    assert.deepEqual(reads, [])
    assert.deepEqual(await state(p), before)

    await p.setViewportSize({ width: 390, height: 844 })
    await find('prusa-core-one')
    await click(p, 'Use address')
    await click(p, 'Review printer')
    await field('name').fill('Studio')
    await field('height').fill('263')
    const mobileShot = async (name) => {
      if (process.env.PP_EVIDENCE)
        await p.screenshot({ path: process.env.PP_EVIDENCE + '/' + name + '.png', animations: 'disabled' })
    }
    await mobileShot('review-printer-mobile')
    await click(p, 'Save printer')
    const selected = 'http://192.168.4.27'
    assert.equal(await field('endpoint').inputValue(), selected)
    const profile = await state(p)
    const [[id, printer]] = Object.entries(profile.farm.printers)
    assert.equal(printer.driver, 'prusa_link')
    assert.equal(printer.height, 263)
    assert.equal(JSON.stringify(profile).includes(selected), false)
    const config = 'connect/' + id
    assert.equal((await api(config)).endpoint, '')
    await mobileShot('save-address-mobile')
    await field('user').press('Enter')
    assert.equal((await api(config)).endpoint, '')
    await field('secret').fill(crypto.randomUUID())
    await click(p, 'Save address only')
    await p.getByText(/Clear the sign-in/).waitFor()
    await field('secret').fill('')
    assert.equal(await p.locator('dialog').evaluate((d) => d.scrollWidth === d.clientWidth), true)
    await click(p, 'Save address only')
    await p.getByText('Communication off', { exact: true }).waitFor()
    await api(config, { enabled: false, endpoint }, 409)
    p = await restart(args)
    assert.equal((await api(config)).endpoint, selected)
    assert.deepEqual(await state(p), profile)
    const saved = (await api('farm')).devices[id]
    assert.equal(saved.enabled, false)
    assert.equal(saved.configured, true)
    assert.equal(saved.status, null)
    await click(p, 'Farm')
    await find('prusa-core-one')
    await p.getByText('Already added · Studio').waitFor()
    assert.equal(await button(p, 'Use address').count(), 0)
    await field('driver').selectOption('bambu')
    assert.equal(await button(p, 'Check address').count(), 0)
    await host().fill('studio')
    await click(p.getByRole('dialog'), 'Search')
    await click(p, 'Use address')
    assert.equal(await field('endpoint').inputValue(), 'https://192.168.4.28:8883')
    await click(p, 'Review printer')
    assert.deepEqual(await values(), ['studio', '', '', '', '', '0.4'])
    for (const key of ['model', 'width', 'height', 'depth'])
      await field(key).fill(key === 'model' ? 'Workshop' : '200')
    await click(p, 'Save printer')
    await field('endpoint').fill('https://192.168.4.28')
    await click(p, 'Save address only')
    await p.getByText('Communication off', { exact: true }).nth(1).waitFor()
    const farm = await api('farm')
    const bambu = Object.keys(farm.devices).find((k) => k !== id)
    assert.equal(farm.devices[bambu].enabled, false)
    assert.equal((await api('connect/' + bambu)).endpoint, 'https://192.168.4.28')
    await click(p, 'Find by name or address')
    await field('driver').selectOption('bambu')
    await host().fill('studio')
    await host().press('Enter')
    await p.getByText('Already added · studio', { exact: true }).waitFor()
    assert.equal(await button(p, 'Use address').count(), 0)
    await click(p, 'Cancel')
    assert.deepEqual(reads, [])
    assert.deepEqual(names, ['prusa-core-one', 'prusa-core-one', 'prusa-core-one', 'studio', 'studio'])
    console.log(
      'PASS empty Farm discovery, reviewed profile, private disabled address after restart, read-only PrusaLink and Moonraker checks'
    )
  } finally {
    server.close()
    server.closeAllConnections()
    dns.close()
  }
})
