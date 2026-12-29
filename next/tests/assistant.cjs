'use strict'
const { click, button, run, state, assert } = require('./browser.cjs')
run(async (p, { restart }) => {
  await click(p, 'Try the example')
  await button(p, 'Check pieces').waitFor()
  const before = await state(p)
  await click(p, 'Settings')
  await click(p, 'Issue assistant key')
  const token = await p.locator('dialog input[name=key]').inputValue()
  assert.ok(token.length > 24)
  await click(p, 'Close')
  let id = 0
  const request = (method, params = {}, key = token) =>
    p.context().request.post(new URL('/mcp', p.url()).href, {
      headers: key ? { authorization: 'Bearer ' + key } : {},
      data: { jsonrpc: '2.0', id: ++id, method, params },
    })
  const rpc = async (method, params) => {
    const r = await request(method, params)
    assert.equal(r.status(), 200)
    const data = await r.json()
    assert.equal(data.id, id)
    assert.equal(data.jsonrpc, '2.0')
    return data.result
  }
  const tool = async (name, args = {}) => {
    const r = await rpc('tools/call', { name, arguments: args })
    assert.equal(r.isError, false, r.content[0].text.slice(0, 120))
    return r.structuredContent.result
  }
  assert.equal((await request('initialize', {}, '')).status(), 401)
  assert.equal((await rpc('initialize')).serverInfo.name, 'print-partner-next')
  const names = (await rpc('tools/list')).tools.map((t) => t.name)
  for (const n of ['list_plans', 'propose_rename_plan', 'confirm_apply', 'list_pending_actions'])
    assert.ok(names.includes(n))
  const [row] = await tool('list_plans')
  assert.equal(row.name, 'Kestrel CoreXY')
  assert.equal(row.verified, 8)
  assert.deepEqual(row.next_step, { kind: 'check', count: 4 })
  assert.equal('customer' in row, false)
  const proposal = await tool('propose_rename_plan', { build: row.id, name: 'Kestrel revised' })
  assert.deepEqual(await state(p), before)
  await click(p, 'Review proposals')
  await click(p, 'Review and apply')
  await click(p, 'Apply proposal')
  await button(p, 'Accept plan').waitFor()
  const [draft] = await tool('list_plans')
  assert.equal(draft.draft_name, 'Kestrel revised')
  assert.equal(draft.name, 'Kestrel CoreXY')
  assert.deepEqual(draft.next_step, { kind: 'review' })
  assert.equal((await state(p)).version, before.version + 1)
  await click(p, 'Accept plan')
  await button(p, 'Check pieces').waitFor()
  const changed = await state(p)
  assert.equal(changed.version, before.version + 2)
  assert.deepEqual(changed.builds[row.id].pieces, before.builds[row.id].pieces)
  assert.equal((await tool('list_plans'))[0].name, 'Kestrel revised')
  p = await restart()
  await tool('confirm_apply', { proposal: proposal.request.request, confirm: true })
  assert.deepEqual(await state(p), changed)
  await click(p, 'Settings')
  await click(p, 'Paired devices')
  await click(p.locator('dialog .entry').filter({ hasText: 'Assistant' }), 'Revoke')
  assert.equal((await request('tools/list')).status(), 401)
  console.log(
    'PASS authenticated MCP, ' +
      names.length +
      ' advertised tools, staged rename, UI approval, retry after restart, key revocation'
  )
})
