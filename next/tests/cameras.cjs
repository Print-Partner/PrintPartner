'use strict'
const { run, click, button, shot, state, assert } = require('./browser.cjs')
const { once } = require('node:events')
const http = require('node:http')
run(async (p) => {
  const requests = []
  const image = Buffer.from(
    await p.evaluate(() => {
      const canvas = document.createElement('canvas')
      canvas.width = 600
      canvas.height = 375
      const ctx = canvas.getContext('2d')
      ctx.fillStyle = '#18385a'
      ctx.fillRect(0, 0, 600, 375)
      ctx.fillStyle = '#c7f4e5'
      ctx.font = 'bold 30px sans-serif'
      ctx.fillText('Camera test pattern', 35, 80)
      for (let i = 0; i < 8; i++) {
        ctx.fillStyle = `hsl(${i * 42}, 60%, 65%)`
        ctx.fillRect(35 + i * 66, 135, 66, 148)
      }
      return canvas.toDataURL().split(',')[1]
    }),
    'base64'
  )
  const server = http.createServer((req, res) => {
    requests.push(req.method + ' ' + req.url)
    res.setHeader('content-type', 'image/png')
    if (req.url === '/lost') {
      res.writeHead(503)
      res.end()
      return
    }
    res.end(req.url === '/bad' ? image.subarray(0, 10) : image)
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  const api = async (path, data, code = 200) => {
    const r = await p.request.post(new URL('/api/' + path, p.url()).href, {
      headers: { 'x-print-partner': '1' },
      data,
    })
    assert.equal(r.status(), code)
    return r.json()
  }
  const command = async (command) =>
    api('command', { request: crypto.randomUUID(), base: (await state(p)).version, command })
  try {
    await p.clock.install()
    const devices = {}
    for (const [name, path] of [
      ['Iris', '/good'],
      ['Finch', '/lost'],
      ['Oriole', '/bad'],
      ['Kite', '/offline'],
      ['Lark', ''],
      ['Rook', '/second'],
    ]) {
      const { id } = await command({
        op: 'farm',
        action: {
          kind: 'printer',
          printer: {
            name,
            model: 'Mock',
            width: 250,
            height: 250,
            depth: 250,
            nozzle: 0.4,
            driver: 'manual',
            offline: name === 'Kite',
          },
        },
      })
      devices[name] = id
      if (path) await api('watch/' + id, { camera: 'http://127.0.0.1:' + server.address().port + path })
    }
    await api('photo/' + devices.Iris, {}, 409)
    await command({ op: 'settings', settings: { integrations: ['farm'] } })
    await api('photo/' + devices.Kite, {}, 409)
    const before = await state(p)
    await p.reload()
    await click(p, 'Farm')
    await click(p, 'Cameras')
    await p.getByText('Ready for snapshots').first().waitFor()
    assert.deepEqual(requests, [])
    await click(p, 'Start cameras')
    await p.waitForFunction(() => document.querySelectorAll('[data-camera] img').length === 2)
    await p
      .getByText(/Snapshot unavailable/)
      .nth(1)
      .waitFor()
    await p.getByText(/No camera/).waitFor()
    await p.getByText(/Printer offline/).waitFor()
    assert.equal(
      await p
        .locator('main')
        .innerText()
        .then((text) => text.includes('127.0.0.1')),
      false
    )
    assert.deepEqual(requests.slice().sort(), ['GET /bad', 'GET /good', 'GET /lost', 'GET /second'])
    await shot(p, 'cameras')
    await click(p, 'Enlarge Iris')
    await p.waitForFunction(() => document.querySelector('dialog img')?.naturalWidth === 600)
    await click(p, 'Close')
    await Promise.all([
      ...['Iris', 'Finch', 'Oriole', 'Rook'].map((name) =>
        p.waitForResponse((r) => r.url().endsWith('/api/photo/' + devices[name]))
      ),
      p.clock.fastForward(11000),
    ])
    await p.waitForFunction(
      () => !document.querySelector('#cameraGrid').textContent.includes('Reading snapshot')
    )
    await p.waitForFunction(() => document.querySelectorAll('[data-camera] img').length === 2)
    await p
      .getByText(/Snapshot unavailable/)
      .nth(1)
      .waitFor()
    assert.equal(requests.length, 8)
    await click(p, 'Stop cameras')
    assert.equal(await p.locator('.viewfinder img').count(), 0)
    await p.setViewportSize({ width: 390, height: 870 })
    await click(p, 'Start cameras')
    await button(p, 'Enlarge Rook').waitFor()
    assert.equal(await p.evaluate(() => document.documentElement.scrollWidth), 390)
    await p.context().setOffline(true)
    await button(p, 'Reconnect').waitFor({ timeout: 4000 })
    assert.equal(await p.locator('.viewfinder img').count(), 0)
    const paused = requests.length
    await p.context().setOffline(false)
    await p.waitForFunction(
      () => document.querySelector('[data-act=startCameras]')?.disabled === false,
      null,
      { timeout: 4000 }
    )
    assert.equal(requests.length, paused)
    await p.context().setOffline(true)
    await button(p, 'Reconnect').waitFor()
    await click(p, 'Activity report')
    await p
      .locator('#activityResults')
      .getByText(/offline/i)
      .waitFor({ timeout: 4000 })
    assert.ok(await button(p, 'Export CSV').isDisabled())
    await click(p, 'Cameras')
    await p
      .locator('#cameraControls')
      .getByText(/offline/i)
      .waitFor({ timeout: 4000 })
    await p.context().setOffline(false)
    await p.getByText('Ready for snapshots').first().waitFor()
    assert.equal(requests.length, paused)
    await p.route('**/api/farm', async (route) => {
      const response = await route.fetch()
      await route.fulfill({ response, json: { ...(await response.json()), base: -1 } })
    })
    await click(p, 'Activity report')
    await button(p, 'Refresh workshop').waitFor({ timeout: 4000 })
    assert.ok(await button(p, 'Export CSV').isDisabled())
    await click(p, 'Cameras')
    await p.locator('#cameraControls').getByText('Refresh workshop').waitFor({ timeout: 4000 })
    assert.equal(requests.length, paused)
    await p.unroute('**/api/farm')
    await click(p, 'Back to farm')
    await button(p, 'Add printer').waitFor()
    const stopped = requests.length
    await p.clock.fastForward(25000)
    assert.equal(requests.length, stopped)
    assert.deepEqual(await state(p), before)
    console.log(
      'PASS owner camera console, two simultaneous snapshots, unreachable, invalid image, zoom, stop, reconnect and changed workshop'
    )
  } finally {
    server.closeAllConnections()
    server.close()
  }
})
