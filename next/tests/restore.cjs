'use strict'
const { click, button, run, state, assert } = require('./browser.cjs')
const fs = require('node:fs'),
  os = require('node:os'),
  path = require('node:path')
const { once } = require('node:events')
const { spawn, spawnSync } = require('node:child_process')
const { pathToFileURL } = require('node:url')
const { createHash } = require('node:crypto')
const binary =
  process.env.PP_BINARY || path.join(process.env.CARGO_TARGET_DIR || 'target', 'debug/printpartner-next')
run(async (p) => {
  await click(p, 'Try the example')
  await click(p, 'Check pieces')
  await p.getByRole('dialog').getByRole('button', { name: 'Reprint', exact: true }).nth(1).click()
  await click(p, 'Rest good')
  await click(p, 'Save inspection')
  await p.getByText('11 of 24 verified').waitFor()
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-restore-'))
  let child
  try {
    const folder = path.join(tmp, 'original')
    fs.mkdirSync(folder)
    const documents = Array.from({ length: 260 }, (_, i) => {
      const name = path.join(folder, 'Bracket-' + String(i).padStart(3, '0') + '.md')
      fs.writeFileSync(name, 'Check bracket ' + i)
      return name
    })
    await click(p, 'Library')
    await click(p, 'Add files')
    await p.locator('dialog [name=name]').fill('Bracket instructions')
    await p.locator('dialog [name=files]').setInputFiles(documents)
    await click(p, 'Save source')
    await p.getByText('260 files', { exact: true }).waitFor()
    await click(p, 'Close')
    await click(p, 'Farm')
    await click(p, 'Add printer')
    await p.locator('dialog [name=name]').fill('Juniper')
    await p.locator('dialog [name=model]').fill('Core')
    await click(p, 'Save printer')
    await click(p, 'Service')
    await click(p, 'Add reminder')
    await p.getByLabel('Task', { exact: true }).fill('Replace nozzle')
    await click(p, 'Save reminder')
    await p.getByText('Added service reminder for Juniper').waitFor()
    await click(p, 'Service')
    await click(p, 'Mark done')
    await p.locator('dialog [name=parts]').fill('Nozzle')
    await click(p, 'Complete service')
    await p.getByText(/Serviced Juniper/).waitFor()
    await click(p, 'Room layout')
    await click(p, 'Move Juniper')
    await p.locator('dialog [name=position]').selectOption('3')
    await click(p, 'Save position')
    await p.locator('[data-cell="3"][data-machine]').waitFor()
    const expected = await state(p)
    assert.equal(Object.values(expected.farm.service)[0][0].completed.parts, 'Nozzle')
    const files = Object.values(expected.sources).flatMap((s) => s.versions.flatMap((v) => v.files))
    const [source, entry] = Object.entries(expected.sources).find(
      ([, s]) => s.name === 'Bracket instructions'
    )
    assert.equal(entry.versions[0].files.length, 260)
    await click(p, 'Settings')
    const target = path.join(tmp, 'recovered')
    const transfer = async (label) => {
      const [file] = await Promise.all([
        p.waitForEvent('download'),
        p.getByRole('link', { name: label }).click(),
      ])
      const dest = path.join(tmp, file.suggestedFilename())
      await file.saveAs(dest)
      return dest
    }
    const restore = (f) =>
      spawnSync(binary, ['--data', target, '--restore', f], { encoding: 'utf8', timeout: 10000 })
    const light = await transfer('Light transfer')
    assert.equal(restore(light).status, 1)
    const full = await transfer('Full backup')
    await click(p, 'Inspect backup')
    await p.locator('dialog input[type=file]').setInputFiles(full)
    await click(p, 'Inspect')
    await p.getByRole('heading', { name: 'Backup contents' }).waitFor()
    assert.equal(await button(p, 'Restore into empty workshop').count(), 0)
    fs.renameSync(folder, path.join(tmp, 'moved'))
    const r = restore(full)
    assert.equal(r.status, 0, r.stderr)
    assert.match(r.stdout, /Restored 1 build and [1-9]/)
    const again = restore(full)
    assert.equal(again.status, 1)
    assert.match(again.stderr, /empty data directory/)
    const password = crypto.randomUUID()
    async function open(first) {
      child = spawn(binary, ['--data', target], { stdio: ['ignore', 'pipe', 'inherit'] })
      await Promise.race([
        once(child.stdout, 'data'),
        once(child, 'exit').then(() => {
          throw Error('Recovered host stopped')
        }),
      ])
      const ctx = await p.context().browser().newContext()
      const page = await ctx.newPage()
      page.setDefaultTimeout(5000)
      await page.goto(pathToFileURL(path.join(target, 'Open.html')).href)
      await page.locator('[name=password]').fill(password)
      await click(page, first ? 'Create workshop' : 'Sign in')
      await button(page, 'Builds').waitFor()
      assert.deepEqual(await state(page), expected)
      return page
    }
    const first = await open(true)
    await click(first, 'Settings')
    await click(first, 'Issue assistant key')
    const token = await first.locator('dialog input[name=key]').inputValue()
    await first.context().close()
    child.kill('SIGKILL')
    await once(child, 'exit')
    fs.mkdirSync(folder)
    fs.writeFileSync(documents[259], 'Different workshop')
    const q = await open(false)
    const ctx = q.context()
    await click(q, 'Library')
    const fileName = 'Bracket-259.md'
    await q.getByLabel('Find sources and parts').fill(fileName)
    await q.locator('#libraryList').getByText(fileName, { exact: true }).waitFor()
    await click(q, 'Bracket instructions')
    await q.getByText('260 files', { exact: true }).waitFor()
    await q.getByLabel('Search files').fill(fileName)
    assert.deepEqual(await q.locator('#sourceFiles strong').allTextContents(), [fileName])
    await click(q, 'Close')
    const tool = async (name, args) => {
      const reply = await ctx.request.post(new URL('/mcp', q.url()).href, {
        headers: { authorization: 'Bearer ' + token },
        data: { jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } },
      })
      assert.equal(reply.status(), 200)
      const { result } = await reply.json()
      assert.equal(result.isError, false)
      return result.structuredContent.result
    }
    assert.deepEqual((await tool('list_sources', {})).sources, expected.sources)
    assert.deepEqual(await tool('get_source_files', { source }), entry.versions)
    assert.deepEqual(await tool('get_document', { source, version: entry.versions[0].id, path: fileName }), {
      text: 'Check bracket 259',
    })
    await click(q, 'Builds')
    for (const file of files) {
      const data = await ctx.request.get(new URL('/api/file/' + file.hash, q.url()).href)
      assert.equal(data.status(), 200)
      assert.equal(
        createHash('sha256')
          .update(await data.body())
          .digest('hex'),
        file.hash
      )
    }
    console.log(
      'PASS Library search, assistant inventory, 260 restored documents, IDs and hashes with original path absent then reused after restart'
    )
    await click(q, 'Kestrel CoreXY')
    await q.getByText('Reprint Gantry corner #2', { exact: true }).waitFor()
    await click(q, 'Undo')
    await q.getByText('8 of 24 verified').waitFor()
    assert.deepEqual(await state(p), expected)
    await click(p, 'Close')
    await click(q, 'Settings')
    const [changes] = await Promise.all([
      q.waitForEvent('download'),
      q.getByRole('link', { name: 'Light transfer' }).click(),
    ])
    await click(p, 'Sync copies')
    await p.locator('dialog input[type=file]').setInputFiles(await changes.path())
    await click(p, 'Compare')
    await p.getByText(/1 incoming/).waitFor()
    assert.deepEqual(await state(p), expected)
    await click(p, 'Apply reviewed changes')
    await p.getByText(/1 applied/).waitFor()
    assert.deepEqual(await state(p), await state(q))
    await click(p, 'Builds')
    await click(p, 'Kestrel CoreXY')
    await click(p, 'Notes')
    await click(p, 'Add note')
    await p.locator('dialog [name=text]').fill('Return copy')
    await click(p, 'Save note')
    await p.getByText('Return copy').waitFor()
    await click(p, 'Settings')
    const back = await transfer('Light transfer')
    await click(q, 'Sync copies')
    await q.locator('dialog input[type=file]').setInputFiles(back)
    await click(q, 'Compare')
    await q.getByText(/1 incoming/).waitFor()
    await click(q, 'Apply reviewed changes')
    await q.getByText(/1 applied/).waitFor()
    assert.deepEqual(await state(p), await state(q))
    console.log(
      'PASS two-way reviewed light transfers between independent workshops, exact event histories and assets'
    )
    await ctx.close()
    console.log(
      'PASS browser export, inspect, CLI restore, independent sign-in, complete state and file digests, protected original, separate undo'
    )
  } finally {
    if (child && child.exitCode == null && child.signalCode == null) {
      child.kill('SIGKILL')
      await once(child, 'exit')
    }
    fs.rmSync(tmp, { recursive: true, force: true })
  }
})
