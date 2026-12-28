'use strict'
const { click, button, run, shot, state, assert } = require('./browser.cjs')
const dialog = (p, n) => p.locator('dialog [name="' + n + '"]')
const set = (p, n, v) => dialog(p, n).fill(v)
run(async (p, { restart }) => {
  await click(p, 'Try the example')
  await click(p, 'Production')
  await click(p, 'Arrange plates')
  await click(p, 'Arrange')
  await p.locator('.bed').first().waitFor()
  await shot(p, 'plates')
  const k = Object.keys((await state(p)).builds)[0]
  const build = async () => (await state(p)).builds[k]
  const prod = (await build()).production
  assert.equal(prod.plates.length, 3)
  assert.equal(prod.plates.flatMap((g) => g.items).length, 16)
  await button(p, '3D view').first().click()
  await button(p, 'Full bed').waitFor()
  const scene = () =>
    p.locator('canvas.plateView').evaluate((c) => {
      const pixels = c.getContext('2d').getImageData(0, 0, c.width, c.height).data
      let orange = 0,
        mask = 0
      for (let i = 0; i < pixels.length; i += 4) {
        if (pixels[i] > 160 && pixels[i] > pixels[i + 1] * 1.5) orange++
        if (pixels[i + 3]) mask++
      }
      return { orange, mask }
    })
  const close = await scene()
  assert.ok(close.orange > 4000 && close.mask > close.orange)
  await p.evaluate(() => scrollTo(0, 0))
  await shot(p, 'plate-3d')
  await click(p, 'Turn right')
  assert.notDeepEqual(await scene(), close)
  await click(p, 'Turn left')
  assert.deepEqual(await scene(), close)
  await click(p, 'Full bed')
  const full = await scene()
  assert.ok(full.orange < close.orange && full.mask > close.mask)
  await click(p, 'Fit copies')
  assert.deepEqual(await scene(), close)
  await click(p, 'Close')
  assert.deepEqual((await build()).production, prod)
  const data = await Promise.all([p.waitForEvent('download'), click(p, 'Download plate bundle')])
  assert.equal(data[0].suggestedFilename(), 'plates.zip')
  assert.equal(await data[0].failure(), null)
  await p.locator('.pieceBox').first().click()
  await p.getByLabel('Pin when arranging').check()
  await click(p, 'Save position')
  await button(p, 'Earlier layouts').waitFor()
  const pinned = (await build()).production
  await click(p, 'Clear layout')
  await click(p, 'Clear positions')
  await p.getByText(/15 unplaced/).waitFor()
  const remain = (await build()).production.plates.flatMap((plate) => plate.items)
  assert.deepEqual(
    remain,
    pinned.plates.flatMap((plate) => plate.items).filter((i) => i.pinned)
  )
  await click(p, 'Earlier layouts')
  await p.locator('[data-act="restoreLayout ' + pinned.revision + '"]').click()
  await p.getByText(/0 unplaced/).waitFor()
  assert.deepEqual((await build()).production.plates, pinned.plates)
  await click(p, 'Assembly')
  await click(p, 'Add step')
  await set(p, 'name', 'Gantry')
  await p.getByLabel('Kestrel models / Gantry corner').check()
  await click(p, 'Save step')
  await p.getByText('Gantry', { exact: true }).waitFor()
  await click(p, 'Batches')
  await click(p, 'New batch')
  await set(p, 'name', 'Belts')
  await p.getByLabel('Belt tensioner #1', { exact: true }).check()
  await p.getByLabel('Belt tensioner #2', { exact: true }).check()
  await click(p, 'Save batch')
  await p.getByText('2. Belts', { exact: true }).waitFor()
  await button(p, 'Move up').first().click()
  await p.getByText('1. Belts', { exact: true }).waitFor()
  assert.equal((await build()).steps[0].name, 'Gantry')
  assert.equal((await build()).production.plates.length, 3)
  await click(p, 'Plan')
  await click(p, 'Import BOM')
  await dialog(p, 'file').setInputFiles({
    name: 'Hardware.csv',
    mimeType: 'text/csv',
    buffer: Buffer.from('Item,Specification,Qty\nScrew,M3 x 8,10\n'),
  })
  await click(p, 'Compare')
  await click(p, 'Apply selected')
  await p.getByText(/Screw × 10/).waitFor()
  await click(p, 'Review plan')
  await click(p, 'Accept plan')
  await click(p, 'Hardware')
  const record = async (mode, n) => {
    await click(p, 'Record')
    await dialog(p, 'mode').selectOption(mode)
    await set(p, 'amount', String(n))
    await click(p, 'Record quantity')
    await p.locator('dialog').waitFor({ state: 'hidden' })
  }
  await record('kit', 4)
  await click(p, 'Stock')
  await click(p, 'Adjust')
  await set(p, 'amount', '10')
  await click(p, 'Record quantity')
  await p.getByText(/10 pcs on hand/).waitFor()
  await click(p, 'Builds')
  await click(p, 'Kestrel CoreXY')
  await click(p, 'Hardware')
  await record('reserve', 3)
  await record('order', 2)
  await p.getByText('3 short in hand').waitFor()
  await p.getByText('1 left to source').waitFor()
  await shot(p, 'hardware')
  p = await restart()
  await p.getByText('1 left to source').waitFor()
  assert.equal((await build()).batches[0].name, 'Belts')
  assert.equal((await build()).steps[0].name, 'Gantry')
  console.log(
    'PASS browser plates, pin, 3MF download, independent step and batch sequences, BOM, kit delivery, reservation and order after restart'
  )
})
