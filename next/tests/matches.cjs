'use strict'
const { run, state, click, button, assert, shot } = require('./browser.cjs')
run(async (p, { restart }) => {
  await click(p, 'Try the example')
  await button(p, 'Check pieces').waitFor()
  const s = await state(p),
    [build] = Object.keys(s.builds),
    ids = s.builds[build].pieces.map((u) => u.id)
  async function post(path, data, code = 200) {
    const r = await p.request.post(new URL('/api/' + path, p.url()).href, {
      headers: { 'x-print-partner': '1' },
      data,
    })
    assert.equal(r.status(), code)
    return r.json()
  }
  const add = async (name, units, failed = false) => {
    const action = { kind: 'evidence', build, name, units, grams: null, failed }
    return (
      await post('command', {
        request: crypto.randomUUID(),
        base: (await state(p)).version,
        command: { op: 'farm', action },
      })
    ).id
  }
  const a = await add('First', [ids[0], ids[1]]),
    b = await add('Second', [ids[2]]),
    dup = await add('Same bed', [ids[1]])
  const third = await add('Third', [ids[6]])
  await add('Gantry corner - left', [])
  await add('Unidentified', [])
  await add('Failed', [ids[3]], true)
  const before = await state(p),
    q = { base: before.version, request: crypto.randomUUID(), prints: [a, dup], confirm: true }
  await post('inspections', q, 409)
  assert.deepEqual(await state(p), before)
  await p.reload()
  await click(p, 'Farm')
  await click(p, 'Review matches')
  assert.equal(await p.locator('[name=verifiedPrint]:checked').count(), 2)
  assert.equal(await p.locator('dialog').getByText('Likely', { exact: true }).count(), 1)
  await click(p, 'Clear selection')
  assert.equal(await p.locator('[name=verifiedPrint]:checked').count(), 0)
  await click(p, 'Select exact matches')
  await shot(p, 'matches')
  const [request] = await Promise.all([
    p.waitForRequest((r) => r.url().endsWith('/inspections')),
    click(p, 'Confirm selected prints'),
  ])
  await p.locator('dialog').waitFor({ state: 'hidden' })
  const receipt = request.postDataJSON()
  assert.deepEqual(new Set(receipt.prints), new Set([b, third]))
  const saved = await state(p)
  assert.equal(saved.version, before.version + 2)
  assert.equal(saved.builds[build].pieces.filter((x) => x.mark === 'verified' || x.mark === 'fitted').length, 10)
  assert.equal(saved.builds[build].pieces[3].mark, 'open')
  p = await restart()
  await post('inspections', receipt)
  assert.deepEqual(await state(p), saved)
  const change = { kind: 'undo', burst: saved.farm.evidence[b].verified }
  await post('command', {
    request: crypto.randomUUID(),
    base: saved.version,
    command: { op: 'check', build, change },
  })
  assert.equal((await state(p)).farm.evidence[b].verified, null)
  assert.equal((await state(p)).builds[build].pieces[2].mark, 'open')
  console.log(
    'PASS failed group rollback, uncertain suggestions, exact matches, duplicate receipt after restart and individual undo'
  )
})
