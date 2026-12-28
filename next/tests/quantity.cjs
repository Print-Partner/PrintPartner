'use strict'
const { click, button, run, shot, state, assert } = require('./browser.cjs')
const fixture = Buffer.from(
  'solid lug\nfacet normal 0 0 1\n outer loop\n vertex 0 0 0\n vertex 12 0 0\n vertex 0 12 0\n endloop\n endfacet\nendsolid lug\n'
)
const set = (p, n, v) => p.locator('dialog [name="' + n + '"]').fill(v)
const save = async (p) => {
  await click(p, 'Review plan')
  await click(p, 'Accept plan')
  await button(p, 'Bench').waitFor()
}
run(async (p, { restart }) => {
  await click(p, 'New build')
  assert.equal(await p.getByText('Customer', { exact: true }).count(), 0)
  await set(p, 'name', 'Blue jay')
  await click(p, 'Create draft')
  await click(p, 'Add files')
  await set(p, 'name', 'Rail pack')
  await p
    .locator('dialog [name=files]')
    .setInputFiles({ name: 'bracket.stl', mimeType: 'application/octet-stream', buffer: fixture })
  await click(p, 'Add to plan')
  await p.locator('[data-qty]').fill('4')
  await p.locator('[name=size]').fill('250 mm')
  await p.locator('[name=variant]').fill('Compact')
  await p.locator('[name=kit]').fill('Jay')
  await p.getByText('Draft saved').first().waitFor()
  await save(p)
  await p.getByText('0 of 4 verified').waitFor()
  const key = Object.keys((await state(p)).builds)[0]
  const build = async () => (await state(p)).builds[key]
  const initial = (await build()).pieces.map((u) => u.id)
  await p.keyboard.press('3')
  await click(p, 'Check now')
  await click(p, 'Rest good')
  await click(p, 'Save inspection')
  await p.getByText('3 of 4 verified').waitFor()
  await click(p, 'Plan')
  await p.locator('[data-qty]').fill('5')
  await p.getByText('Draft saved').first().waitFor()
  await save(p)
  await p.getByText('3 of 5 verified').waitFor()
  await click(p, 'Production')
  await click(p, 'Arrange plates')
  await click(p, 'Arrange')
  await p.locator('.bed').first().waitFor()
  const next = await build()
  assert.deepEqual(
    next.pieces.slice(0, 4).map((u) => u.id),
    initial
  )
  assert.deepEqual(
    next.pieces.map((u) => u.mark),
    ['verified', 'verified', 'verified', 'open', 'open']
  )
  assert.deepEqual(
    next.production.plates
      .flatMap((g) => g.items)
      .map((i) => i.unit)
      .sort(),
    [initial[3], next.pieces[4].id].sort()
  )
  await p.locator('#notice').getByText('Saved 1 plate', { exact: true }).waitFor()
  await click(p.locator('#notice'), 'Dismiss')
  await shot(p, 'quantity')
  p = await restart()
  assert.deepEqual(await build(), next)
  await click(p.locator('header'), 'History')
  await p.locator('#entries').getByText('Saved 1 plate', { exact: true }).first().waitFor()
  console.log('PASS quantity growth carries three verified IDs and arranges only the two outstanding copies')
})
