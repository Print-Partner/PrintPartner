'use strict'
const { run, click, button, shot, state, assert } = require('./browser.cjs')
const http = require('node:http')
const { once } = require('node:events')
run(async (p) => {
  let uploads = 0,
    operating = 'standby'
  const server = http.createServer(async (req, res) => {
    res.setHeader('content-type', 'application/json')
    if (req.url === '/snapshot.png')
      return res.end(
        Buffer.from(
          'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jR7cAAAAASUVORK5CYII=',
          'base64'
        )
      )
    if (req.method === 'GET')
      return res.end(JSON.stringify({ result: { status: { print_stats: { state: operating } } } }))
    for await (const _ of req) {
    }
    uploads++
    res.end(JSON.stringify({ item: { path: 'bench.gcode' } }))
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  const input = (k) => p.locator('dialog [name="' + k + '"]')
  try {
    await click(p, 'Try the example')
    await button(p, 'Check pieces').waitFor()
    await click(p, 'Settings')
    await click(p, 'Enable Farm')
    await button(p, 'Disable Farm').waitFor()
    await click(p, 'Farm')
    await click(p, 'Add printer')
    await input('name').fill('Orchid simulator')
    await input('model').fill('Workshop 250')
    await input('driver').selectOption('moonraker')
    await click(p, 'Save printer')
    await click(p, 'Connection')
    await input('endpoint').fill('http://127.0.0.1:' + server.address().port)
    await click(p, 'Check address')
    await p.getByText(/Status received/).waitFor()
    assert.equal(uploads, 0)
    await click(p, 'Save and enable')
    await click(p, 'Refresh')
    await p.getByText('standby', { exact: true }).waitFor()
    const read = async () => (await p.context().request.get(new URL('/api/farm', p.url()).href)).json()
    const [printer, before] = Object.entries((await read()).devices)[0]
    const beforeVersion = (await state(p)).version
    await click(p, 'Confirm clear bed')
    await button(p, 'Mark occupied').waitFor()
    assert.equal((await read()).devices[printer].status.clear, true)
    const old = await p.context().request.post(new URL('/api/bed/' + printer, p.url()).href, {
      headers: { 'x-print-partner': '1' },
      data: { observed: before.status.observed, clear: false },
    })
    assert.equal(old.status(), 409)
    operating = 'printing'
    await click(p, 'Refresh')
    await p.getByText('printing', { exact: true }).waitFor()
    assert.equal(await button(p, 'Mark occupied').count(), 0)
    operating = 'standby'
    await click(p, 'Refresh')
    await button(p, 'Confirm clear bed').waitFor()
    assert.equal((await read()).devices[printer].status.clear, false)
    assert.equal((await state(p)).version, beforeVersion)
    assert.equal(uploads, 0)
    await click(p, 'Service')
    await input('note').fill('Replaced nozzle')
    await input('next').fill('2027-04-20')
    await click(p, 'Record service')
    await p.getByText('Service 2027-04-20').waitFor()
    await click(p, 'Service')
    await click(p, 'Edit location')
    await input('room').fill('Bay 2')
    await click(p, 'Save location')
    await p.getByText('Bay 2').waitFor()
    await click(p, 'Activity')
    await input('camera').fill('http://127.0.0.1:' + server.address().port + '/snapshot.png')
    await click(p, 'Save monitoring')
    await click(p, 'Activity')
    await button(p, 'Acknowledge').waitFor()
    await shot(p, 'activity')
    await click(p, 'Acknowledge')
    await p.getByText('Seen', { exact: true }).waitFor()
    await click(p, 'View snapshot')
    await p.waitForFunction(() => document.querySelector('img.frame')?.naturalWidth === 1)
    await click(p, 'Close')
    assert.equal((await state(p)).farm.service[printer].length, 1)
    assert.equal(uploads, 0)
    await click(p, 'Builds')
    await click(p, 'Kestrel CoreXY')
    await click(p, 'Production')
    await click(p, 'Add to queue')
    const longName = 'gantry-corner-'.repeat(8) + 'bracket.gcode'
    const [picker] = await Promise.all([p.waitForEvent('filechooser'), input('file').press('Enter')])
    await picker.setFiles({
      name: longName,
      mimeType: 'text/plain',
      buffer: Buffer.from('; printing object Motor mount id:0 copy 0\n'),
    })
    await p
      .locator('#preview')
      .getByText(/linked ·/)
      .waitFor()
    await input('intent').selectOption('start')
    for (const width of [390, 1280]) {
      await p.setViewportSize({ width, height: 920 })
      const name = p.getByText(longName, { exact: true })
      assert.equal(await name.count(), 1)
      assert.ok(await name.evaluate((n) => n.scrollWidth <= n.clientWidth))
      const gaps = await p.locator('.toolpath-picker').evaluate((n) => {
        const next = n.nextElementSibling
        return [
          next.getBoundingClientRect().top - n.getBoundingClientRect().bottom,
          next.nextElementSibling.getBoundingClientRect().top - next.getBoundingClientRect().bottom,
        ]
      })
      assert.ok(gaps[0] >= 12 && Math.abs(gaps[0] - gaps[1]) < 1)
      await shot(p, 'file-picker-' + width)
    }
    await click(p, 'Cancel')
    assert.equal(uploads, 0)
    assert.deepEqual((await state(p)).farm.queue.jobs, {})
    await click(p, 'Add to queue')
    assert.equal(await input('intent').inputValue(), 'upload')
    await input('file').setInputFiles({
      name: 'bench.gcode',
      mimeType: 'text/plain',
      buffer: Buffer.from(
        '; printing object Motor mount id:0 copy 0\n; printing object belt tensioner id:1 copy 0\n; total filament used [g] = 17.2\n'
      ),
    })
    await p.getByText(/1 linked/).waitFor()
    await p.locator('dialog button[type=submit]').click()
    await button(p, 'Send now').waitFor()
    await click(p, 'Farm')
    await click(p, 'Reflow')
    await button(p, 'Keep the plan').waitFor()
    assert.equal(await p.evaluate(() => document.activeElement.textContent), 'Keep the plan')
    await click(p, 'Keep the plan')
    await click(p, 'Send now')
    await p.getByText('Upload this file?', { exact: true }).waitFor()
    await shot(p, 'confirm')
    await click(p, 'Cancel')
    assert.equal(uploads, 0)
    await click(p, 'Send now')
    await p.getByLabel('I checked this printer and file').check()
    await click(p, 'Upload only')
    await button(p, 'Record outcome').waitFor()
    assert.equal(uploads, 1)
    await click(p, 'Record outcome')
    await click(p, 'Record')
    await button(p, 'Inspect').waitFor()
    await shot(p, 'farm')
    const b = Object.values((await state(p)).builds)[0]
    assert.equal(b.pieces.filter((u) => u.mark === 'verified' || u.mark === 'fitted').length, 8)
    await click(p, 'Inspect')
    await click(p, 'Review pieces')
    await click(p, 'Rest good')
    await click(p, 'Save inspection')
    await p.getByText('9 of 24 verified').waitFor()
    assert.equal(uploads, 1)
    console.log(
      'PASS default upload-only, no dispatch from preview, Reflow or cancel, single simulated send and separate physical credit'
    )
  } finally {
    server.closeAllConnections()
    server.close()
  }
})
