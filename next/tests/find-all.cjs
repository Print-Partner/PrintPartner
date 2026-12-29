'use strict'
const { run, click, state, assert } = require('./browser.cjs')
const printerDns = require('./printer-dns.cjs')
const fs = require('node:fs')
const dgram = require('node:dgram')
const { once } = require('node:events')
const wait = require('node:timers/promises').setTimeout
const interfaces = require('node:os').networkInterfaces()
assert.ok(process.env.PP_OUTER_NET && process.env.PP_OUTER_NET !== fs.readlinkSync('/proc/self/ns/net'))
assert.deepEqual(Object.keys(interfaces), ['lo'], 'Run tools/verify-discovery.sh in a private network')

async function listeners(expected) {
  for (let i = 0; i < 150; i++) {
    const lines = fs.readFileSync('/proc/self/net/udp', 'utf8').split('\n')
    const active = lines.filter((line) => /^\s*\d+:\s+\w+:(07C6|07E5) /.test(line))
    if (active.length === expected) return
    await wait(20)
  }
  assert.fail('Expected ' + expected + ' Bambu listeners')
}

async function announce(ip, name, ports, model) {
  const socket = dgram.createSocket('udp4')
  socket.bind(0, ip)
  await once(socket, 'listening')
  try {
    socket.setBroadcast(true)
    socket.setMulticastInterface(ip)
    for (const port of ports) {
      const msg = Buffer.from(
        [
          'NOTIFY * HTTP/1.1',
          'Host: 239.255.255.250:' + port,
          'Location: ' + ip,
          'NT: urn:bambulab-com:device:3dprinter:1',
          'NTS: ssdp:alive',
          'USN: MOCK-SERIAL',
          ...(model ? ['DevModel.bambu.com: ' + model] : []),
          'DevName.bambu.com: ' + name,
          '',
          '',
        ].join('\r\n')
      )
      await new Promise((resolve, reject) =>
        socket.send(msg, port, port === 1990 ? '192.168.4.255' : '239.255.255.250', (error) =>
          error ? reject(error) : resolve()
        )
      )
    }
  } finally {
    socket.close()
  }
}

run(async (p, { restart }) => {
  const dns = printerDns((name) => {
    const ip = { 'prusa-core-one': 21, 'prusa-xl': 22, studio: 23, desk: 29 }[name]
    return ip ? [[192, 168, 4, ip]] : []
  })
  await once(dns, 'listening')
  try {
    p = await restart([
      '--printer-dns',
      '127.0.0.1:' + dns.address().port,
      '--printer-name',
      'moonraker=studio,bambu=desk',
    ])
    await p.setViewportSize({ width: 1440, height: 960 })
    await click(p, 'Settings')
    await click(p, 'Enable Farm')
    await p.getByRole('button', { name: 'Disable Farm', exact: true }).waitFor()
    await click(p, 'Farm')
    const before = await state(p)
    const calls = []
    p.on('request', (r) => {
      if (r.method() === 'POST') calls.push(new URL(r.url()).pathname)
    })
    const group = (key) => p.locator('[data-kind="' + key + '"]')
    const dialog = p.getByRole('dialog')
    const shot = async (label) => {
      assert.equal(await dialog.evaluate((d) => d.scrollWidth <= d.clientWidth), true)
      if (process.env.PP_EVIDENCE)
        await p.screenshot({ path: process.env.PP_EVIDENCE + '/' + label + '.png', animations: 'disabled' })
    }
    await listeners(0)
    await click(p, 'Find all printers')
    await listeners(2)
    await click(p, 'Close search')
    await listeners(0)
    const response = p.waitForResponse(
      (r) => r.url().endsWith('/api/nearby/by-driver/bambu') && r.status() === 200,
      { timeout: 18000 }
    )
    await click(p, 'Find all printers')
    await listeners(2)
    await announce('192.168.4.29', 'Studio <Mini>', [1990, 1990, 2021], 'O1D')
    await announce('192.168.4.30', 'Workshop XL', [2021], 'unrecognized')
    await group('prusa_link').getByText('2 found').waitFor({ timeout: 8000 })
    await group('moonraker').getByText('http://192.168.4.23:7125').waitFor()
    assert.match(await group('bambu').getByRole('status').textContent(), /Listening/)
    const reply = await (await response).json()
    assert.equal(reply.driver, 'bambu')
    assert.deepEqual(reply.warnings, [])
    assert.deepEqual(reply.candidates, [
      {
        label: 'Studio <Mini>',
        endpoint: 'https://192.168.4.29:8883',
        ssdp: true,
        dns: true,
        dns_name: 'desk',
        bambu_model: 'H2D',
        mdns: false,
        known: null,
      },
      {
        label: 'Workshop XL',
        endpoint: 'https://192.168.4.30:8883',
        ssdp: true,
        dns: false,
        dns_name: null,
        mdns: false,
        known: null,
      },
    ])
    await group('bambu').getByText('2 found').waitFor()
    await listeners(0)
    assert.equal(await group('bambu').locator('.entry').count(), 2)
    assert.equal(await dialog.locator('mini').count(), 0)
    assert.equal((await dialog.textContent()).includes('MOCK-SERIAL'), false)
    await group('bambu').getByText('Bambu Lab H2D', { exact: true }).waitFor()
    await shot('all-printers')
    await p.setViewportSize({ width: 390, height: 844 })
    await dialog.evaluate((d) => (d.scrollTop = d.scrollHeight))
    await shot('all-printers-mobile')
    await click(group('bambu').locator('.entry').first(), 'Use address')
    assert.equal(await dialog.locator('[name=endpoint]').inputValue(), 'https://192.168.4.29:8883')
    assert.equal(await dialog.locator('[name=driver]').inputValue(), 'bambu')
    assert.equal(await dialog.getByRole('button', { name: 'Check address' }).count(), 0)
    await click(dialog, 'Review printer')
    const field = (name) => dialog.locator('[name="' + name + '"]')
    const size = () => Promise.all(['width', 'depth', 'height', 'nozzle'].map((k) => field(k).inputValue()))
    assert.equal(await field('name').inputValue(), 'Studio <Mini>')
    assert.equal(await field('model').inputValue(), 'Bambu Lab H2D')
    assert.deepEqual(await size(), ['300', '320', '320', '0.4'])
    await shot('h2d-mobile')
    await p.setViewportSize({ width: 320, height: 700 })
    assert.ok(await dialog.evaluate((d) => d.scrollWidth <= d.clientWidth))
    await field('nozzle').fill('0.6')
    const volume = dialog.getByLabel('Planning volume')
    assert.deepEqual(await volume.locator('option').allTextContents(), [
      'Dual nozzle',
      'Single nozzle',
      'Custom dimensions',
    ])
    await volume.selectOption({ label: 'Single nozzle' })
    assert.deepEqual(await size(), ['325', '320', '325', '0.6'])
    await dialog.evaluate((d) => (d.scrollTop = d.scrollHeight))
    await field('height').click({ trial: true })
    await shot('h2d-single-narrow')
    await field('width').fill('310')
    assert.equal(await volume.inputValue(), 'custom')
    await volume.selectOption({ label: 'Dual nozzle' })
    assert.deepEqual(await size(), ['300', '320', '320', '0.6'])
    await p.setViewportSize({ width: 1440, height: 960 })
    await shot('h2d-review')
    await click(dialog, 'Cancel')
    assert.deepEqual(await state(p), before)
    const occupied = dgram.createSocket('udp4')
    occupied.bind(1990, '0.0.0.0')
    await once(occupied, 'listening')
    try {
      await click(p, 'Find by name or address')
      await dialog.locator('[name=driver]').selectOption('bambu')
      await click(dialog, 'Search')
      await listeners(2)
      await announce('192.168.4.30', 'H2D in name only', [2021])
      await dialog.getByText('Bambu discovery could not listen on UDP 1990.').waitFor({ timeout: 16000 })
      await dialog.getByText('H2D in name only', { exact: true }).waitFor()
      await click(dialog.locator('.entry').filter({ hasText: 'H2D in name only' }), 'Use address')
      await click(dialog, 'Review printer')
      assert.equal(await field('name').inputValue(), 'H2D in name only')
      assert.equal(await field('model').inputValue(), '')
      assert.deepEqual(await size(), ['', '', '', '0.4'])
      assert.equal(await volume.count(), 0)
      await click(dialog, 'Cancel')
    } finally {
      occupied.close()
    }
    await listeners(0)
    assert.deepEqual(await state(p), before)
    assert.ok(
      calls.every((path) => path.startsWith('/api/nearby/by-driver/') || path === '/api/printer-address'),
      JSON.stringify(calls)
    )
    await click(p, 'Find by name or address')
    await field('driver').selectOption('bambu')
    await click(dialog, 'Search')
    await listeners(2)
    await announce('192.168.4.30', 'Studio Duo', [2021], 'O1D')
    const duo = dialog.locator('.entry').filter({ hasText: 'Studio Duo' })
    await duo.waitFor({ timeout: 16000 })
    await click(duo, 'Use address')
    await click(dialog, 'Review printer')
    await volume.selectOption('single')
    await field('depth').fill('305')
    await click(dialog, 'Save printer')
    await click(dialog, 'Save address only')
    await p.getByText('Communication off', { exact: true }).waitFor()
    p = await restart()
    const saved = await state(p)
    assert.deepEqual(saved.farm.queue, before.farm.queue)
    assert.equal(Object.keys(saved.farm.printers).length, 1)
    const [[id, printer]] = Object.entries(saved.farm.printers)
    assert.deepEqual(
      [
        printer.driver,
        printer.name,
        printer.model,
        printer.width,
        printer.depth,
        printer.height,
        printer.nozzle,
      ],
      ['bambu', 'Studio Duo', 'Bambu Lab H2D', 325, 305, 325, 0.4]
    )
    const device = await p.evaluate(async (id) => (await (await fetch('/api/farm')).json()).devices[id], id)
    assert.equal(device.configured, true)
    assert.equal(device.enabled, false)
    assert.equal(device.status, null)
    console.log(
      'PASS concurrent results, Bambu broadcast and multicast, H2D volumes and disabled restart, DNS merge, private fields, cancel, port conflict and no device actions'
    )
  } finally {
    dns.close()
  }
})
