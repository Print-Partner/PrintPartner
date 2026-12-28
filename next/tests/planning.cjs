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
run(async (p, { other, restart }) => {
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
  await shot(p, 'plan')
  await save(p)
  await p.getByText('0 of 4 verified').waitFor()
  await click(p, 'Builds')
  await click(p, 'Rename')
  await set(p, 'name', 'Red jay')
  await click(p, 'Cancel')
  await click(p, 'Settings')
  await click(p, 'Preferences')
  await p.getByLabel('Enable Orders').check()
  await click(p, 'Save settings')
  await click(p, 'Builds')
  await click(p, 'Edit build and order')
  for (const [name, value] of Object.entries({
    name: 'Red jay',
    customer: 'Ada',
    number: '00072',
    due: '2027-03-14',
  }))
    await set(p, name, value)
  await click(p, 'Review changes')
  await click(p, 'Accept plan')
  await p.getByText('0 of 4 verified').waitFor()
  await click(p, 'Builds')
  for (const t of ['Red jay', 'Ada', '#00072', 'Due 2027-03-14']) await p.getByText(t, { exact: true }).waitFor()
  await shot(p, 'orders')
  const k = Object.keys((await state(p)).builds)[0]
  await click(p, 'Edit build and order')
  await set(p, 'name', 'Red jay 2')
  const second = await other()
  await click(second, 'Red jay')
  await click(second, 'Plan')
  await second.locator('[data-qty]').fill('7')
  await second.getByText('Draft saved').first().waitFor()
  await click(p, 'Review changes')
  await button(p, 'Use my entries').waitFor()
  let b = (await state(p)).builds[k]
  assert.equal(b.draft.name, 'Red jay')
  assert.equal(b.draft.parts[0].quantity, 7)
  assert.equal(b.pieces.length, 4)
  await click(p, 'Use my entries')
  await p.locator('[name=name][value="Red jay 2"]').waitFor()
  await click(p, 'Builds')
  const mark = (await state(p)).version
  await click(p, 'Edit build and order')
  await p.locator('[data-qty]').waitFor()
  assert.equal((await state(p)).version, mark)
  await save(p)
  await p.getByText('0 of 7 verified').waitFor()
  await second.close()
  p = await restart()
  await p.getByText('0 of 7 verified').waitFor()
  b = (await state(p)).builds[k]
  assert.equal(b.revisions.at(-1).plan.order.number, '00072')
  assert.equal(b.revisions.at(-1).plan.name, 'Red jay 2')
  assert.deepEqual(b.revisions[0].ids, b.revisions[2].ids.slice(0, 4))
  console.log(
    'PASS local STL, autosave, revision review, combined order edit, concurrent draft preserved and reopened before writing, stable copy IDs after restart'
  )
})
