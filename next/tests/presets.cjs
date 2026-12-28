'use strict'
const { run, state, click, button, shot, assert } = require('./browser.cjs')
run(async (p, { restart }) => {
  const input = (n) => p.locator('dialog [name="' + n + '"]')
  const submit = () => p.locator('dialog button[type=submit]').click()
  const closed = () => p.locator('dialog').waitFor({ state: 'hidden' })
  await click(p, 'Try the example')
  await click(p, 'Plan')
  await click(p, 'Save preset')
  await input('name').fill('Oriole')
  await input('color0').fill('#112233')
  await input('keepmaterial0').uncheck()
  await input('keepcolor1').uncheck()
  await input('material1').fill('PETG')
  await click(p, 'Preview preset')
  await p.getByRole('heading', { name: 'Preview Oriole' }).waitFor()
  await shot(p, 'preset')
  await submit()
  await closed()
  const [saved] = Object.values((await state(p)).presets)
  assert.deepEqual(
    saved.plan.parts.map((a) => (a.role === 'Accent' ? [a.color, a.material] : [a.material, a.color])),
    [
      ['#112233', ''],
      ['PETG', ''],
      ['#112233', ''],
      ['PETG', ''],
      ['PETG', ''],
      ['PETG', ''],
    ]
  )
  await click(p, 'Library')
  await click(p, 'Edit preset')
  await input('size').fill('Custom 245 mm')
  await input('material1').fill('ASA')
  await click(p, 'Preview preset')
  await click(p, 'Replace preset')
  await closed()
  p = await restart()
  await click(p, 'New build from preset')
  await input('name').fill('Oriole 2')
  await click(p, 'Create draft')
  await button(p, 'Review plan').waitFor()
  await click(p, 'Review plan')
  await click(p, 'Accept plan')
  await button(p, 'Check pieces').waitFor()
  const builds = Object.values((await state(p)).builds)
  const old = builds.find((b) => b.revisions[0].plan.name === 'Kestrel CoreXY')
  const copy = builds.find((b) => b.revisions[0].plan.name === 'Oriole 2')
  assert.equal(copy.pieces.length, 24)
  assert.equal(copy.batches[0].ids.length, 4)
  assert.ok(copy.pieces.every((u) => u.mark === 'open'))
  assert.equal(copy.revisions[0].plan.size, 'Custom 245 mm')
  assert.equal(copy.revisions[0].plan.parts[1].material, 'ASA')
  assert.equal(old.revisions[0].plan.parts[1].material, 'ABS')
  assert.equal(old.pieces.filter((u) => u.mark === 'fitted').length, 2)
  console.log('PASS per-role selective preview, catalog edit and restart, independent layout and progress')
})
