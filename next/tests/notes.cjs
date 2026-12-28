'use strict'
const { click, button, run, shot, state, assert } = require('./browser.cjs')
run(async (p, { restart }) => {
  const add = async (text) => {
    await click(p, 'Add note')
    await p.locator('dialog [name=text]').fill(text)
    await click(p, 'Save note')
    await p.getByText(text, { exact: true }).waitFor()
  }
  await click(p, 'Try the example')
  await click(p, 'Notes')
  await add('Check the <left> corner & tighten screws.')
  await add('The idler fits.')
  await click(p, 'Builds')
  const preview = p.locator('[data-row] canvas')
  await preview.waitFor({ timeout: 2000 })
  const showsModel = () =>
    p.waitForFunction(() => {
      const c = document.querySelector('[data-row] canvas')
      return (
        c &&
        new Set(new Uint32Array(c.getContext('2d').getImageData(0, 0, c.width, c.height).data.buffer)).size > 2
      )
    })
  await showsModel()
  await p.getByRole('searchbox').fill('empty')
  assert.equal(await preview.count(), 0)
  await p.getByRole('searchbox').fill('')
  await showsModel()
  await click(p, 'New build')
  await p.locator('dialog [name=name]').fill('Heron jig')
  await click(p, 'Create draft')
  await click(p, 'Notes')
  await add('Use the spare rail.')
  await click(p, 'All build notes')
  const rows = () => p.locator('#notes article .text').allTextContents()
  const expected = ['Use the spare rail.', 'The idler fits.', 'Check the <left> corner & tighten screws.']
  assert.deepEqual(await rows(), expected)
  await shot(p, 'workshop-notes')
  await p.getByRole('searchbox').fill('kESTRel')
  assert.deepEqual(await rows(), expected.slice(1))
  await p.getByRole('searchbox').fill('tighten')
  assert.deepEqual(await rows(), expected.slice(2))
  await click(p, 'Kestrel CoreXY')
  assert.equal(await p.evaluate(() => document.activeElement.querySelector('.text')?.textContent), expected[2])
  await click(p.locator('article').filter({ hasText: expected[2] }), 'Edit note')
  await p.locator('dialog [name=body]').fill('Corner checked.')
  await click(p, 'Save changes')
  await p.getByText('Corner checked.').waitFor()
  await p.keyboard.press('g')
  await p.keyboard.press('n')
  await p.getByRole('heading', { name: 'All build notes' }).waitFor()
  p = await restart()
  await p.getByRole('heading', { name: 'All build notes' }).waitFor()
  assert.deepEqual(await rows(), [...expected.slice(0, 2), 'Corner checked.'])
  await click(p, 'Heron jig')
  await click(p, 'Edit note')
  await click(p, 'Remove note')
  await click(p, 'Remove')
  await click(p.locator('header'), 'History')
  await click(p, 'All build notes')
  assert.deepEqual(await rows(), ['The idler fits.', 'Corner checked.'])
  assert.equal(Object.values((await state(p)).builds).find((b) => b.draft)?.notes.length, 0)
  await p.keyboard.press('g')
  await p.keyboard.press(',')
  await button(p, 'Preferences').waitFor()
  await p.evaluate(async () => {
    stream.close()
    const build = Object.keys(S.builds).find((k) => S.builds[k].draft)
    for (let i = 0; i < 203; i++) {
      await api('command', {
        base: S.version + i,
        request: uid(),
        command: { op: 'note', build, text: 'Spare rail ' + i },
      })
    }
  })
  p = await restart()
  await button(p, 'Preferences').waitFor()
  await click(p.locator('header'), 'History')
  const all = (await state(p)).history.map((r) => r.message).reverse()
  const shown = () => p.locator('#entries article strong').allTextContents()
  assert.deepEqual(await shown(), all.slice(0, 200))
  await click(p, 'Show older changes')
  assert.deepEqual(await shown(), all)
  await p.getByRole('searchbox').fill('Saved a private note')
  await click(p, 'Show older changes')
  assert.deepEqual(
    await shown(),
    all.filter((m) => m.includes('Saved a private note'))
  )
  await click(p, 'All build notes')
  await p.getByRole('searchbox').fill('Heron')
  assert.equal((await rows()).length, 50)
  for (let i = 0; i < 4; i++) await click(p, 'Show older notes')
  assert.deepEqual(
    await rows(),
    Array.from({ length: 203 }, (_, i) => 'Spare rail ' + (202 - i))
  )
  console.log(
    'PASS thumbnails after filtering, cross-build notes by time, name and text, exact jump, edit, restart, removal and paged history'
  )
})
