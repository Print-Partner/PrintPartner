'use strict'
const { click, button, run, shot, state, assert } = require('./browser.cjs')
run(async (p, { restart }) => {
  await click(p, 'Try the example')
  await button(p, 'Check pieces').waitFor()
  await p.keyboard.press('Control+k')
  await p.locator('dialog [name=find]').fill('Kestrel')
  await p.keyboard.press('Tab')
  assert.ok(await p.locator('dialog .result:focus').count())
  await p.keyboard.press('Control+k')
  assert.deepEqual(
    await p
      .locator('dialog [name=find]')
      .evaluate((f) => [f === document.activeElement, f.selectionStart, f.selectionEnd]),
    [true, 0, 7]
  )
  await p.keyboard.press('Tab')
  await p.keyboard.press('Enter')
  await p.locator('dialog').waitFor({ state: 'hidden' })
  await click(p, 'Production')
  await click(p, 'Arrange plates')
  await click(p, 'Arrange')
  await button(p, 'Slice').first().waitFor()
  await click(p, 'Notes')
  await click(p, 'Add note')
  await p.locator('dialog [name=text]').fill('Inspect the corners again.')
  await p.keyboard.press('Control+k')
  assert.equal(await p.locator('dialog [name=text]').inputValue(), 'Inspect the corners again.')
  await click(p, 'Save note')
  await p.getByText('Inspect the corners again.').waitFor()
  await p.keyboard.press('Control+k')
  await p.locator('dialog [name=find]').fill('Kestrel')
  await click(p.locator('dialog'), 'Kestrel CoreXY')
  await p.locator('dialog').waitFor({ state: 'hidden' })
  const faults = []
  async function verify(label, width) {
    const check = await p.evaluate(() => {
      const main = document.querySelector('main')
      const unnamed = [...document.querySelectorAll('main button,header button')]
        .filter((b) => !b.innerText.trim() && !b.ariaLabel && !b.closest('[hidden]'))
        .map((b) => b.dataset.act)
      const excessive = [...document.querySelectorAll('main *')]
        .filter((n) => n.getBoundingClientRect().right > innerWidth + 2 && !n.closest('nav,.scroll'))
        .slice(0, 2)
        .map((n) => n.className)
      return {
        width: document.documentElement.scrollWidth,
        unnamed,
        excessive,
        title: !!main.querySelector('h1'),
      }
    })
    if (check.width !== width || check.unnamed.length || check.excessive.length || !check.title)
      faults.push({ label, width, check })
  }
  for (const width of [234, 320, 390, 768, 1280]) {
    await p.setViewportSize({ width, height: 900 })
    for (const label of [
      'Plan',
      'Overview',
      'Batches',
      'Production',
      'Assembly',
      'History',
      'Notes',
      'Bench',
    ]) {
      await p.locator('nav.tabs').getByRole('button', { name: label, exact: true }).click()
      await verify(label, width)
    }
    await p.keyboard.press('g')
    await p.keyboard.press('l')
    await button(p, 'Source jobs').waitFor()
    for (const label of ['Library', 'Today', 'Stock', 'Farm', 'History', 'Settings', 'Builds']) {
      await p.locator('header').getByRole('button', { name: label, exact: true }).click()
      await verify(label, width)
      if (label === 'History') {
        await click(p, 'All build notes')
        await p.getByRole('heading', { name: 'All build notes' }).waitFor()
        await verify('Workshop notes', width)
      }
      if (width === 390 && label === 'Builds') await shot(p, 'builds-mobile')
      if (width === 234 && label === 'Builds') await shot(p, 'builds-narrow')
      if (width === 1280 && (label === 'Settings' || label === 'Library')) await shot(p, label.toLowerCase())
    }
    await click(p, 'Kestrel CoreXY')
  }
  assert.deepEqual(faults, [])
  await click(p, 'Check pieces')
  await p.getByRole('dialog').getByRole('button', { name: 'Reprint', exact: true }).first().click()
  await p.reload()
  const b = Object.values((await state(p)).builds)[0]
  assert.equal(b.pieces[0].mark, 'open')
  await p.locator('[data-act=resumeInspection]').click()
  assert.equal(
    await p
      .getByRole('dialog')
      .getByRole('button', { name: 'Reprint', exact: true })
      .first()
      .getAttribute('aria-pressed'),
    'true'
  )
  await click(p, 'Rest good')
  await click(p, 'Save inspection')
  await p.getByText('11 of 24 verified').waitFor()
  p = await restart()
  await p.getByText('11 of 24 verified').waitFor()
  console.log(
    'PASS 80 screen and width checks, button labels, protected note, Quick find, draft inspection, restart'
  )
})
