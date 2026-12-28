'use strict'
const { run, click, button, shot, state, assert } = require('./browser.cjs')
function fixture(n) {
  return {
    name: 'clip.stl',
    mimeType: 'application/octet-stream',
    buffer: Buffer.from(`solid clip
facet normal 0 0 1
 outer loop
 vertex 0 0 0
 vertex ${n} 0 0
 vertex 0 12 0
 endloop
endfacet
endsolid clip
`),
  }
}
run(async (p, { restart }) => {
  const b = async () => Object.values((await state(p)).builds)[0]
  const newFiles = async (n) => p.locator('dialog [name=files]').setInputFiles(fixture(n))
  await click(p, 'New build')
  await p.locator('dialog [name=name]').fill('Cardinal')
  await click(p, 'Create draft')
  for (const [label, n] of [
    ['Original', 12],
    ['Workshop mod', 14],
  ]) {
    await click(p, 'Add files')
    await p.locator('dialog [name=name]').fill(label)
    await newFiles(n)
    await click(p, 'Add to plan')
    await p.getByText(label, { exact: true }).first().waitFor()
  }
  assert.equal(await button(p, 'Keep this').count(), 2)
  await click(p.locator('.partrow').filter({ hasText: 'Workshop mod' }), 'Keep this')
  await button(p, 'Keep this').first().waitFor({ state: 'hidden' })
  await p.locator('[data-qty]').fill('2')
  const pending = p.locator('[name=pending]')
  if (!(await pending.isVisible())) await p.getByText('Brief and choices').click()
  await pending.fill('Choose fastener length\nCheck motor clearance')
  await p.getByText('Draft saved').first().waitFor()
  await click(p, 'Review plan')
  await click(p, 'Accept plan')
  await p.getByText('0 of 2 verified').waitFor()
  await p.keyboard.press('1')
  await click(p, 'Check now')
  await click(p, 'Rest good')
  await click(p, 'Save inspection')
  await p.getByText('1 of 2 verified').waitFor()
  const before = await b()
  assert.equal(before.revisions.at(-1).plan.pending.length, 2)
  await click(p, 'Library')
  await click(p, 'Open Workshop mod')
  await click(p, 'Update files')
  await newFiles(16)
  await click(p, 'Save source')
  await button(p, 'Update files').waitFor()
  await click(p, 'Close')
  await click(p, 'Builds')
  await click(p, 'Cardinal')
  await click(p, 'Plan')
  await click(p, 'Compare v2')
  await p.getByText('Suggested replacement · clip.stl').waitFor()
  const decision = p.getByRole('combobox', { name: 'Decision', exact: true })
  assert.equal(await decision.inputValue(), '')
  await shot(p, 'replacement')
  await click(p, 'Cancel')
  assert.deepEqual(await b(), before)
  await click(p, 'Compare v2')
  await decision.selectOption('0')
  await click(p, 'Use this revision')
  await p.locator('dialog').waitFor({ state: 'hidden' })
  assert.deepEqual((await b()).pieces, before.pieces)
  await click(p, 'Review plan')
  const resolved = p.locator('[name^=credit-]')
  await resolved.selectOption('replace')
  await click(p, 'Recalculate')
  await p.getByLabel('Retire verified clip #1').waitFor()
  await shot(p, 'impact')
  await resolved.selectOption('carry')
  const retire = p.getByLabel('Retire verified clip #1')
  assert.equal(await retire.isVisible(), false)
  await click(p, 'Recalculate')
  await p.getByText(/1 verified carried forward/).waitFor()
  await click(p, 'Accept plan')
  await p.getByText('1 of 2 verified').waitFor()
  p = await restart()
  const restored = await b()
  assert.equal(restored.revisions.length, 2)
  const [old, changed] = restored.revisions.map((r) => r.plan.parts[0])
  assert.equal(old.source, changed.source)
  assert.notEqual(old.hash, changed.hash)
  assert.deepEqual(restored.pieces, before.pieces)
  assert.deepEqual(restored.revisions[0], before.revisions[0])
  console.log(
    'PASS overlapping slots, pending choices, cancel, changed-file review, retirement warning, explicit carry and original IDs after restart'
  )
})
