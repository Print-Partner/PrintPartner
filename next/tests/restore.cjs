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
  const expected = await state(p)
  const files = Object.values(expected.sources).flatMap((s) => s.versions.flatMap((v) => v.files))
  assert.ok(files.length)
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-restore-'))
  await click(p, 'Settings')
  let child
  try {
    const target = path.join(tmp, 'recovered')
    const transfer = async (label) => {
      const [file] = await Promise.all([p.waitForEvent('download'), p.getByRole('link', { name: label }).click()])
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
    const r = restore(full)
    assert.equal(r.status, 0, r.stderr)
    assert.match(r.stdout, /Restored 1 builds and [1-9]/)
    const again = restore(full)
    assert.equal(again.status, 1)
    assert.match(again.stderr, /empty data directory/)
    child = spawn(binary, ['--data', target], { stdio: ['ignore', 'pipe', 'inherit'] })
    await Promise.race([
      once(child.stdout, 'data'),
      once(child, 'exit').then(() => {
        throw Error('Recovered host stopped')
      }),
    ])
    const ctx = await p.context().browser().newContext()
    const q = await ctx.newPage()
    q.setDefaultTimeout(5000)
    await q.goto(pathToFileURL(path.join(target, 'Open.html')).href)
    await q.locator('[name=password]').fill(crypto.randomUUID())
    await click(q, 'Create workshop')
    await button(q, 'Builds').waitFor()
    assert.deepEqual(await state(q), expected)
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
