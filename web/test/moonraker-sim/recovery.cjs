'use strict'
// Run inside the test-only network created by verify-recovery.sh.
const fs = require('node:fs')
const path = require('node:path')
const { networkInterfaces } = require('node:os')
const { run, click, button, state, shot, assert } = require(path.resolve('tests/browser.cjs'))

assert.ok(process.env.PP_OUTER_NET && fs.readlinkSync('/proc/self/ns/net') !== process.env.PP_OUTER_NET)
assert.deepEqual(Object.keys(networkInterfaces()), ['lo'])
const failed = process.argv.includes('--failed')

run(async (p, { restart, host }) => {
  const { startFarm } = await import('./farm.mjs')
  const farm = await startFarm(0)
  const aspen = () => farm.snapshot()[0]
  const panel = await p.context().newPage()
  panel.setDefaultTimeout(6000)
  const card = panel.getByRole('article', { name: 'Sim Aspen' })
  const input = (name) => p.locator('dialog[open] [name="' + name + '"]')
  const restartWorkshop = async () => {
    const previous = host().pid
    p = await restart()
    assert.notEqual(host().pid, previous)
  }
  try {
    await panel.goto(farm.url)
    await card.locator('summary').click()
    await click(card, 'Drop next upload reply')
    await button(card, 'Disarm dropped reply').waitFor()
    await click(p, 'Try the example')
    await p.getByText('8 of 24 verified').waitFor()
    const [[build, initial]] = Object.entries((await state(p)).builds)
    const copy = initial.pieces.find((u) => u.mark === 'open').id
    const pieces = async () => (await state(p)).builds[build].pieces
    await click(p, 'Settings')
    await click(p, 'Enable Farm')
    await button(p, 'Disable Farm').waitFor()
    await click(p, 'Farm')
    await click(p, 'Add printer')
    await input('name').fill(aspen().name)
    await input('model').fill('Simulated CoreXY')
    await input('driver').selectOption('moonraker')
    await click(p, 'Save printer')
    await click(p, 'Connection')
    await input('endpoint').fill(aspen().endpoint)
    await click(p, 'Check address')
    await p.getByText(/Status received/).waitFor()
    await click(p, 'Save and enable')
    await p.locator('dialog[open]').waitFor({ state: 'hidden' })
    await click(p, 'Builds')
    await click(p, 'Kestrel CoreXY')
    await click(p, 'Production')
    await click(p, 'Add to queue')
    const name = 'recovery.gcode'
    await input('file').setInputFiles({
      name,
      mimeType: 'text/plain',
      buffer: Buffer.from('; printing object Gantry corner__' + copy + ' id:0 copy 0\n; Simulation only\n'),
    })
    await p.getByText(/1 linked/).waitFor()
    await input('intent').selectOption('start')
    await p.locator('dialog button[type=submit]').click()
    await button(p, 'Send now').waitFor()
    await click(p, 'Farm')
    await click(p, 'Send now')
    await click(p, 'Confirm clear bed')
    await p.getByLabel('I checked this printer and file').check()
    assert.equal(aspen().uploads, 0)
    const [request] = await Promise.all([
      p.waitForRequest((r) => r.url().endsWith('/api/dispatch')),
      button(p, 'Hold to start print').click({ delay: 1200 }),
    ])
    await button(p, 'Reconcile').waitFor()
    const claim = request.postDataJSON()
    const job = async () => (await state(p)).farm.queue.jobs[claim.job]
    const admitted = await job()
    assert.equal(admitted.phase, 'unknown')
    assert.ok(admitted.attempt)
    assert.deepEqual(admitted.units, [copy])
    assert.deepEqual(aspen().lastUpload, { name, started: true, dropped: true })
    await card.getByText('Last upload · recovery.gcode · Started · Reply dropped', { exact: true }).waitFor()
    await click(card, 'Start timer')
    await button(card, 'Stop timer').waitFor()
    await shot(panel, 'receipt')
    await restartWorkshop()
    await button(p, 'Reconcile').waitFor()
    assert.deepEqual(await job(), admitted)
    assert.equal(await button(p, 'Send now').count(), 0)
    const refusal = await p.request.post(new URL('/api/dispatch', p.url()).href, {
      headers: { 'x-print-partner': '1' },
      data: { ...claim, base: (await state(p)).version },
    })
    assert.equal(refusal.status(), 409)
    assert.match(await refusal.text(), /Only an unsent queue item/)
    await panel.waitForFunction((progress) => progress.value > 0, await card.locator('progress').elementHandle())
    assert.equal(aspen().state, 'printing')
    assert.ok(aspen().progress > 0)
    assert.equal(aspen().uploads, 1)
    assert.equal(aspen().starts, 1)
    await click(p, 'Refresh')
    await p.getByText('printing', { exact: true }).waitFor()
    await shot(p, 'recovered')
    console.log(
      'PASS lost reply survived a process restart, same attempt, duplicate refused, one active simulated print'
    )

    await click(p, 'Reconcile')
    await input('answer').selectOption('yes')
    await click(p.locator('dialog'), 'Record outcome')
    await button(p, 'Record outcome').waitFor()
    assert.equal((await job()).phase, 'sent')
    assert.deepEqual(await pieces(), initial.pieces)
    const outcome = failed ? 'error' : 'complete'
    await click(card, failed ? 'Fail job' : 'Finish')
    await card.getByText(outcome, { exact: true }).waitFor()
    assert.equal(aspen().timed, false)
    await click(p, 'Refresh')
    await p.locator('[data-status]').getByText(outcome, { exact: true }).waitFor()
    await click(p, 'Record outcome')
    if (failed) await input('outcome').selectOption('Failed')
    await click(p, 'Record')
    await button(p, 'Inspect').waitFor()
    assert.equal((await job()).phase, failed ? 'failed' : 'finished')
    assert.deepEqual(await pieces(), initial.pieces)
    if (failed) {
      await click(p, 'Inspect')
      await input('unit').waitFor()
      assert.equal(await input('unit').count(), 1)
      assert.equal(await input('unit').isChecked(), false)
      await click(p.locator('dialog'), 'Cancel')
      await click(p, 'Requeue')
      await button(p, 'Send now').waitFor()
      const queued = (await state(p)).farm.queue.jobs
      const [retry] = Object.keys(queued).filter((id) => id !== claim.job)
      assert.equal(Object.keys(queued).length, 2)
      assert.equal(queued[retry].phase, 'queued')
      assert.equal(queued[retry].start, false)
      assert.equal(queued[retry].attempt, null)
      assert.deepEqual(queued[retry].units, [copy])
      await restartWorkshop()
      await button(p, 'Send now').waitFor()
      assert.deepEqual((await state(p)).farm.queue.jobs, queued)
      assert.equal(aspen().uploads, 1)
      assert.equal(aspen().starts, 1)
      await shot(p, 'failed-requeued')
      await click(card, 'Return to standby')
      await card.getByText('standby', { exact: true }).waitFor()
      await click(p, 'Send now')
      await button(p, 'Upload only').waitFor()
      await click(p.locator('dialog'), 'Cancel')
      assert.equal(aspen().uploads, 1)
      await click(p, 'Send now')
      await p.getByLabel('I checked this printer and file').check()
      await click(p, 'Upload only')
      await button(p, 'Record outcome').waitFor()
      assert.equal(aspen().uploads, 2)
      assert.equal(aspen().starts, 1)
      assert.equal(aspen().state, 'standby')
      assert.deepEqual(aspen().lastUpload, { name, started: false, dropped: false })
      assert.equal((await job()).phase, 'failed')
      assert.equal((await state(p)).farm.queue.jobs[retry].phase, 'sent')
      assert.deepEqual(await pieces(), initial.pieces)
      await card.getByText('Last upload · recovery.gcode · Stored only', { exact: true }).waitFor()
      await shot(panel, 'upload-only')
      console.log(
        'PASS failed job unchecked, requeue survived restart, cancel sent nothing, explicit upload never started a second print'
      )
      return
    }
    await shot(p, 'awaiting-inspection')
    await click(p, 'Inspect')
    assert.deepEqual(await input('unit').evaluateAll((nodes) => nodes.filter((n) => n.checked).map((n) => n.value)), [
      copy,
    ])
    await click(p, 'Review pieces')
    await click(p, 'Rest good')
    await click(p, 'Save inspection')
    await p.getByText('9 of 24 verified').waitFor()
    const inspected = await pieces()
    const others = (list) => list.filter((u) => u.id !== copy)
    assert.deepEqual(others(inspected), others(initial.pieces))
    assert.equal(inspected.find((u) => u.id === copy).mark, 'verified')
    const receipt = (await state(p)).farm.evidence
    assert.equal(Object.keys(receipt).length, 1)
    assert.ok(Object.values(receipt)[0].verified)
    await restartWorkshop()
    await p.getByText('9 of 24 verified').waitFor()
    assert.deepEqual(await pieces(), inspected)
    assert.deepEqual((await state(p)).farm.evidence, receipt)
    assert.equal((await job()).phase, 'finished')
    assert.equal(aspen().uploads, 1)
    assert.equal(aspen().starts, 1)
    await shot(p, 'inspection-saved')
    console.log(
      'PASS reconciliation and completion gave no credit, inspection changed exactly one copy and persisted across restart'
    )
  } finally {
    await farm.close()
  }
})
