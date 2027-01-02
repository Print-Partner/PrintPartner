'use strict'
const assert = require('node:assert/strict')
const { spawn, execFileSync } = require('node:child_process')
const fs = require('node:fs')
const path = require('node:path')
const readline = require('node:readline')
const { once } = require('node:events')

// Use the installed host and a disposable profile. No model turn is started.
async function client(root) {
  const cwd = fs.mkdtempSync('/run/pp-codex-')
  const env = { ...process.env, HOME: cwd, CODEX_HOME: path.join(cwd, 'codex') }
  fs.mkdirSync(env.CODEX_HOME)
  const install = (...args) => JSON.parse(execFileSync('codex', ['plugin', ...args, '--json'], { cwd, env }))
  install('marketplace', 'add', root)
  const installed = install('add', 'print-partner@print-partner-local')
  const proc = spawn('codex', ['app-server', '--listen', 'stdio://'], { cwd, env })
  proc.stderr.resume()
  const pending = new Map()
  let counter = 0
  const send = (msg) => proc.stdin.write(JSON.stringify(msg) + '\n')
  const rpc = (method, params) =>
    new Promise((resolve, reject) => {
      const id = ++counter
      const timer = setTimeout(() => reject(Error('Timeout in ' + method)), 20000)
      pending.set(id, (msg) => {
        clearTimeout(timer)
        pending.delete(id)
        if (msg.error) reject(Error(method + ' ' + msg.error.message))
        else resolve(msg.result)
      })
      send({ method, id, params })
    })
  readline.createInterface({ input: proc.stdout }).on('line', (line) => {
    const msg = JSON.parse(line)
    if (msg.method && msg.id !== undefined)
      send({ id: msg.id, error: { code: -32601, message: 'No interactive approvals in this test' } })
    else pending.get(msg.id)?.(msg)
  })
  const stop = async () => {
    proc.stdin.end()
    if (proc.exitCode === null) {
      const timer = setTimeout(() => proc.kill(), 2500)
      await once(proc, 'exit')
      clearTimeout(timer)
    }
  }
  try {
    await rpc('initialize', {
      clientInfo: { name: 'printpartner_test', title: 'Print Partner', version: '0.1.0' },
      capabilities: { experimentalApi: true },
    })
    send({ method: 'initialized', params: {} })
    const { plugin } = await rpc('plugin/read', {
      marketplacePath: path.join(root, '.agents/plugins/marketplace.json'),
      pluginName: 'print-partner',
    })
    assert.ok(plugin.summary.installed && plugin.summary.enabled)
    assert.deepEqual(plugin.mcpServers, ['print-partner'])
    assert.deepEqual(
      plugin.skills.filter((s) => s.enabled).map((s) => s.name),
      ['print-partner:workshop']
    )
    const { thread } = await rpc('thread/start', { ephemeral: true, cwd, sandbox: 'read-only' })
    const threadId = thread.id
    const status = await rpc('mcpServerStatus/list', { threadId })
    const server = status.data.find((s) => s.name === 'print-partner')
    assert.ok(server)
    assert.equal(Object.keys(server.tools).length, 13)
    assert.ok(server.tools.compare_parts_list && server.tools.propose_parts_list)
    assert.equal(server.tools.confirm_apply, undefined)
    const call = async (tool, args = {}) =>
      rpc('mcpServer/tool/call', { threadId, server: server.name, tool, arguments: args })
    const binary = path.join(installed.installedPath, 'bin/pp-codex')
    const direct = (name, args = {}) => {
      const input = JSON.stringify({
        id: 1,
        jsonrpc: '2.0',
        method: 'tools/call',
        params: { name, arguments: args },
      })
      return JSON.parse(execFileSync(binary, { input: input + '\n', cwd, env })).result
    }
    return { call, direct, stop }
  } catch (e) {
    await stop()
    throw e
  }
}

module.exports = async (p, click) => {
  const cdp = await p.context().newCDPSession(p)
  await cdp.send('Emulation.setTimezoneOverride', { timezoneId: 'America/New_York' })
  await p.setViewportSize({ width: 1360, height: 900 })
  const { call, direct, stop } = await client(process.env.PP_TEST_CODEX)
  const api = (route) => p.evaluate(async (path) => (await fetch('/api/' + path)).json(), route)
  const state = async () => (await api('state')).state
  const post = async (route, payload) => {
    const res = await p.request.post(new URL('/api/' + route, p.url()).href, {
      headers: { 'x-print-partner': '1' },
      ...payload,
    })
    assert.equal(res.status(), 200, route + ' ' + (res.ok() ? '' : await res.text()))
    return res.json()
  }
  const command = async (command) =>
    (
      await post('command', {
        data: { request: crypto.randomUUID(), base: (await state()).version, command },
      })
    ).id
  const data = async (...args) => {
    const r = await call(...args)
    assert.equal(r.isError, false, r.content[0].text.slice(0, 120))
    return JSON.parse(r.content[0].text)
  }
  const dialog = p.locator('dialog[open]')
  const closed = () => dialog.waitFor({ state: 'hidden' })
  const shot = async (name) => {
    if (process.env.PP_EVIDENCE)
      await p.screenshot({ path: path.join(process.env.PP_EVIDENCE, name + '.png'), animations: 'disabled' })
  }
  try {
    const [id, example] = Object.entries((await state()).builds)[0]
    const plan = example.revisions[0].plan
    plan.brief = 'Fit the motor mounts.'
    plan.requirements = [
      { name: 'Both motors', group: 'Frame', rule: { kind: 'copies', count: 2 }, slots: ['Motor mount'] },
    ]
    await command({ op: 'draft', build: id, plan })
    await command({ op: 'accept', build: id })
    const spool = await command({
      op: 'stock',
      change: { kind: 'spool', spool: { label: 'Spruce', material: 'ABS', color: '#338877', grams: 750 } },
    })
    const printer = await command({
      op: 'farm',
      action: {
        kind: 'printer',
        printer: {
          name: 'Test frame',
          driver: 'moonraker',
          model: 'Core',
          width: 300,
          height: 300,
          depth: 300,
          nozzle: 0.4,
        },
      },
    })
    const unit = example.pieces[6].id
    const file = {
      name: 'frame.gcode',
      mimeType: 'text/plain',
      buffer: Buffer.from('; printing object bracket__' + unit + ' id:0\n'),
    }
    const meta = {
      build: id,
      base: (await state()).version,
      request: crypto.randomUUID(),
      printer,
      minutes: 10,
      start: false,
    }
    const preview = await post('toolpath/preview', { multipart: { file, meta: JSON.stringify(meta) } })
    await post('toolpath/stage', {
      multipart: { file, meta: JSON.stringify({ ...meta, binding: preview.report.binding }) },
    })
    await p.reload()
    const before = await state()
    assert.deepEqual(await api('codex'), { enabled: false })
    assert.match((await call('list_plans')).content[0].text, /Connect Codex/)
    await click(p, 'Settings')
    await click(p, 'Codex')
    await shot('codex-connect')
    await click(p, 'Connect Codex')
    await closed()
    assert.deepEqual(await api('codex'), { enabled: true })
    const [row] = await data('list_plans')
    assert.equal(row.name, 'Kestrel CoreXY')
    assert.equal(row.verified, 8)
    const build = row.id
    assert.equal(build, id)
    assert.equal((await data('get_build_brief', { build })).brief, plan.brief)
    const [coverage] = await data('audit_build_coverage', { build })
    assert.deepEqual([coverage.name, coverage.actual, coverage.met], ['Both motors', 2, true])
    assert.deepEqual((await data('get_plan_review', { build })).diff.units, example.pieces)
    assert.equal((await data('list_stock')).spools[spool].grams, 750)
    assert.equal((await data('list_printers'))[printer].name, 'Test frame')
    const queue = await data('get_queue')
    assert.equal(queue.order.length, 1)
    assert.deepEqual(queue.jobs[queue.order[0]].units, [unit])
    for (const [name, args, summary] of [
      ['propose_rename_plan', { name: 'Model B' }, 'Rename Kestrel CoreXY to Model B'],
      ['propose_add_note', { text: 'Check bearings' }, 'Check bearings'],
      ['propose_add_build_checklist_items', { items: ['Fit panel'] }, 'Fit panel'],
    ]) {
      const pending = await data(name, { build, ...args })
      assert.equal(pending.status, 'pending')
      await click(p, 'Review proposals')
      await dialog.getByText(summary, { exact: true }).waitFor()
      await click(dialog, 'Dismiss')
      await closed()
      assert.deepEqual(await api('proposals'), [])
      assert.deepEqual(await state(), before)
    }
    assert.equal((await data('get_remaining', { build })).length, 16)
    const sheet = 'Part,Quantity,Color\nMotor mount,2,\nMotor mount,1,\nCable saddle,6,Accent\nMissing,1,\n'
    const check = await data('compare_parts_list', { build, sheet })
    assert.equal(check.matched, 2)
    assert.deepEqual(check.skipped, ['Row 5 · Missing is not selected in this plan.'])
    assert.deepEqual(
      check.changes.map((x) => [x.rows, x.from.quantity, x.to.quantity, x.to.role, x.to.color]),
      [
        [[2, 3], 2, 3, 'Body', '#47516b'],
        [[4], 4, 6, 'Accent', '#92add8'],
      ]
    )
    const selection = { build, sheet, review: check.review, rows: [4] }
    for (const rows of [[], [2], [4, 4], [5]]) {
      assert.equal((await call('propose_parts_list', { ...selection, rows })).isError, true)
    }
    assert.equal(
      (await call('propose_parts_list', { ...selection, sheet: sheet.replace('6,', '8,') })).isError,
      true
    )
    assert.deepEqual(await api('proposals'), [])
    const result = await data('propose_parts_list', selection)
    assert.equal(result.status, 'pending')
    assert.equal(result.summary, 'Proposed draft changes')
    assert.deepEqual(Object.keys(result).sort(), ['proposal', 'status', 'summary'])
    for (const name of ['confirm_apply', 'dismiss_proposed_action', 'propose_set_plan_progress']) {
      const r = direct(name, { proposal: result.proposal, confirm: true })
      assert.equal(r.isError, true)
      assert.match(r.content[0].text, /does not have access/)
    }
    assert.deepEqual(await state(), before)
    assert.equal((await api('proposals')).length, 1)
    const auth = await p.request.post(new URL('/api/assistant-key', p.url()).href, {
      headers: { 'x-print-partner': '1' },
      data: {},
    })
    const { key } = await auth.json()
    for (const name of ['dismiss_proposed_action', 'confirm_apply']) {
      const args = { proposal: result.proposal }
      if (name === 'confirm_apply') args.confirm = true
      const r = await p.request.post(new URL('/mcp', p.url()).href, {
        headers: { authorization: 'Bearer ' + key },
        data: { jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } },
      })
      assert.equal(
        (await r.json()).result.isError,
        true,
        'Only the owner may decide on a local plugin proposal.'
      )
    }
    await click(p, 'Review proposals')
    await dialog.getByText('Proposed draft changes').waitFor()
    await dialog.getByText(/24 → 26 copies/).waitFor()
    await dialog.getByText(/Copies 4 → 6/).waitFor()
    await shot('codex-proposal')
    await p.setViewportSize({ width: 390, height: 844 })
    assert.ok(await dialog.evaluate((d) => d.scrollWidth <= d.clientWidth))
    await shot('codex-phone')
    await p.setViewportSize({ width: 1360, height: 900 })
    await click(p, 'Review and apply')
    await click(p, 'Apply proposal')
    await dialog.getByText('Accept plan', { exact: true }).waitFor()
    const changed = (await state()).builds[build]
    assert.deepEqual(changed.pieces, before.builds[build].pieces)
    assert.deepEqual(changed.revisions, before.builds[build].revisions)
    assert.equal(changed.draft.parts[1].quantity, 2)
    assert.equal(changed.draft.parts[5].quantity, 6)
    assert.equal(changed.draft.parts[5].color, '#92add8')
    assert.equal(changed.draft.parts[5].role, 'Accent')
    const refused = await call('propose_rename_plan', { build, name: 'Would replace draft' })
    assert.equal(refused.isError, true)
    assert.match(refused.content[0].text, /already has a draft/)
    await click(p, 'Accept plan')
    await closed()
    const after = await state()
    const pieces = after.builds[build].pieces
    assert.equal(pieces.length, 26)
    assert.deepEqual(pieces.slice(0, 24), before.builds[build].pieces)
    assert.ok(pieces.slice(24).every((x) => x.mark === 'open'))
    assert.equal((await call('propose_parts_list', selection)).isError, true)
    assert.deepEqual(await api('proposals'), [])
    await click(p, 'Settings')
    await click(p, 'Codex')
    await click(p, 'Disconnect Codex')
    await closed()
    assert.equal((await call('list_plans')).isError, true)
    await click(p, 'Codex')
    await click(p, 'Connect Codex')
    await closed()
    assert.match((await call('list_plans')).content[0].text, /connection changed/)
    assert.equal(direct('list_plans').structuredContent.result[0].copies, 26)
    assert.deepEqual(await state(), after)
    await click(p, 'Sign out')
    await p.locator('[name=password]').waitFor()
    assert.equal(direct('list_plans').isError, true)
    console.log(
      'PASS installed Codex plugin, 13 tools, sheet selection, owner-only approval, physical IDs, stale refusal, disconnect, session change and sign-out'
    )
  } finally {
    await stop()
  }
}
