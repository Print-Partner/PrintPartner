'use strict'
const { run, click, button, state, assert } = require('./browser.cjs')
const { once } = require('node:events')
const http = require('node:http')
const dgram = require('node:dgram')
const fs = require('node:fs')
const path = require('node:path')

run(async (p, { restart, root }) => {
  let releaseDns, releaseStatus
  const dns = dgram.createSocket('udp4')
  const names = [],
    reads = []
  dns.on('message', (query, peer) => {
    const name = query.toString('ascii', 13, 13 + query[12]).toLowerCase()
    names.push(name)
    // Echo the original question, including any mixed-case resolver challenge.
    const end = 12 + 1 + query[12] + 1 + 4
    assert.equal(query.readUInt16BE(end - 4), 1)
    const reply = Buffer.from(query.subarray(0, end))
    const addresses =
      name === 'studio'
        ? [
            [192, 168, 4, 21],
            [192, 168, 4, 30],
            [203, 0, 113, 50],
            [127, 0, 0, 1],
          ]
        : []
    reply.writeUInt16BE(addresses.length ? 0x8180 : 0x8183, 2)
    reply.writeUInt16BE(addresses.length, 6)
    reply.writeUInt32BE(0, 8)
    const answers = addresses.map((ip) => Buffer.from([0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4, ...ip]))
    const send = () => dns.send(Buffer.concat([reply, ...answers]), peer.port, peer.address)
    if (name === 'slow') releaseDns = send
    else send()
  })
  const httpServer = http.createServer((req, res) => {
    reads.push([req.method, req.url, Boolean(req.headers.authorization || req.headers['x-api-key'])])
    const answer = () => res.writeHead(401).end()
    if (reads.length === 1) releaseStatus = answer
    else answer()
  })
  dns.bind(0, '127.0.0.1')
  httpServer.listen(0, '127.0.0.1')
  await Promise.all([once(httpServer, 'listening'), once(dns, 'listening')])
  try {
    p = await restart(['--printer-dns', '127.0.0.1:' + dns.address().port])
    const api = async (path, data, code = 200) => {
      const reply = await p.request.fetch(new URL('/api/' + path, p.url()).href, {
        method: data ? 'POST' : 'GET',
        headers: { 'x-print-partner': '1' },
        data,
      })
      assert.equal(reply.status(), code, path)
      return code === 422 ? reply.text() : reply.json()
    }
    const command = async (command) =>
      api('command', { base: (await state(p)).version, request: crypto.randomUUID(), command })
    const add = async (name, driver) =>
      (
        await command({
          op: 'farm',
          action: {
            kind: 'printer',
            printer: { name, driver, model: 'Workshop', width: 250, depth: 250, height: 250, nozzle: 0.4 },
          },
        })
      ).id
    const id = await add('Orchid', 'prusa_link')
    const find = 'nearby/' + id
    await api(find, { hostname: 'studio' }, 409)
    await command({ op: 'settings', settings: { integrations: ['farm'] } })
    await api(find, { hostname: 'https://studio.example' }, 400)
    assert.match(await api(find, { hostname: 'studio', server: '127.0.0.1' }, 422), /unknown field .server./)
    assert.deepEqual(names, [])
    const old = await add('Iris', 'prusa_link')
    await api('connect/' + old, { enabled: false, endpoint: 'http://192.168.4.30:80' })
    const before = await state(p)
    const original = await api('connect/' + id)
    await p.reload()
    await click(p, 'Farm')
    await p.locator('button[data-act="connect ' + id + '"]').click()
    const host = p.locator('#printerHost'),
      address = p.locator('dialog [name=endpoint]'),
      results = p.locator('#foundPrinters')
    const nextDns = () => once(dns, 'message', { signal: AbortSignal.timeout(4000) })
    const slowSearch = async () => {
      const pending = nextDns()
      await host.fill('slow')
      await click(p, 'Find printers')
      await pending
    }
    await slowSearch()
    await host.fill('Studio')
    assert.equal(await results.textContent(), '')
    assert.equal(await address.inputValue(), '')
    await host.press('Enter')
    await button(p, 'Use address').waitFor()
    releaseDns()
    assert.deepEqual(names, ['slow', 'studio'])
    assert.equal(await results.locator('.entry').count(), 2)
    assert.equal(await results.getByText('Local DNS', { exact: true }).count(), 2)
    await results.getByText('Already added · Iris').waitFor()
    assert.equal(await address.inputValue(), '')
    const capture = async (which) => {
      if (process.env.PP_EVIDENCE)
        await p.screenshot({ path: process.env.PP_EVIDENCE + '/' + which + '.png', animations: 'disabled' })
    }
    await p.setViewportSize({ width: 1440, height: 960 })
    await capture('printer-dns')
    await p.setViewportSize({ width: 390, height: 844 })
    assert.equal(await p.locator('dialog').evaluate((el) => el.scrollWidth === el.clientWidth), true)
    await capture('printer-dns-mobile')
    const key = p.locator('dialog [name=secret]')
    await key.fill(crypto.randomUUID())
    await click(p, 'Use address')
    assert.equal(await key.inputValue(), '')
    assert.equal(await address.inputValue(), 'http://192.168.4.21')
    assert.deepEqual(await api('connect/' + id), original)
    assert.deepEqual(await state(p), before)
    assert.deepEqual(reads, [])
    await host.fill('missing')
    await click(p, 'Find printers')
    await results.getByText(/No matching printers/).waitFor()
    assert.equal(await address.inputValue(), 'http://192.168.4.21')
    await address.fill('http://127.0.0.1:' + httpServer.address().port)
    await key.fill(crypto.randomUUID())
    const firstRead = once(httpServer, 'request', { signal: AbortSignal.timeout(4000) })
    await click(p, 'Check address')
    await firstRead
    await address.fill((await address.inputValue()) + '/')
    await click(p, 'Check address')
    await results.getByText(/requires a login/).waitFor()
    releaseStatus()
    assert.deepEqual(reads, Array(2).fill(['GET', '/api/v1/status', false]))
    await click(p, 'Cancel')
    assert.deepEqual(await api('connect/' + id), original)
    assert.deepEqual(await state(p), before)
    for (const [driver, endpoint] of [
      ['moonraker', 'http://192.168.4.21:7125'],
      ['bambu', 'https://192.168.4.21:8883'],
    ]) {
      const printer = await add(driver, driver)
      const result = await api('nearby/' + printer, { hostname: 'studio' })
      assert.equal(result.candidates.length, 2)
      assert.deepEqual(result.candidates[0], {
        label: 'studio',
        endpoint,
        dns: true,
        mdns: false,
        known: null,
      })
    }
    assert.deepEqual(names, ['slow', 'studio', 'missing', 'studio', 'studio'])

    // An unavailable saved connection must not hide the other suggestions.
    const folder = path.join(root, 'secrets')
    const files = fs.readdirSync(folder)
    assert.equal(files.length, 1)
    const [entry] = files
    fs.renameSync(path.join(folder, entry), path.join(folder, 'unavailable'))
    assert.equal((await api('connect/' + old)).unavailable, true)
    const partial = await api(find, { hostname: 'studio' })
    assert.equal(partial.candidates.length, 2)
    assert.deepEqual(partial.warnings, ['Some saved addresses could not be checked.'])

    const pending = nextDns()
    const revoked = api(find, { hostname: 'slow' }, 409)
    await pending
    await command({ op: 'settings', settings: { integrations: [] } })
    releaseDns()
    assert.match((await revoked).error, /Enable Farm/)
    await command({ op: 'settings', settings: { integrations: ['farm'] } })
    await p.reload()
    await click(p, 'Farm')
    const open = () => p.locator('button[data-act="connect ' + id + '"]').click()
    await open()
    const closed = p.waitForEvent('requestfailed', (r) => r.url().endsWith('/api/' + find))
    await slowSearch()
    await click(p, 'Cancel')
    await closed
    await open()
    releaseDns()
    assert.match(await results.textContent(), /Leave blank/)
    assert.equal(await address.inputValue(), '')
    await slowSearch()
    const expired = p.waitForResponse((r) => r.url().endsWith('/api/' + find))
    await api('logout', {})
    releaseDns()
    assert.equal((await expired).status(), 401)
    await button(p, 'Sign in').waitFor()
    assert.equal(await results.count(), 0)
    console.log(
      'PASS local DNS, private results, saved and unavailable printers, cancellation, revoked access, three drivers, login challenge, no connection or queue changes'
    )
  } finally {
    dns.close()
    httpServer.close()
  }
})
