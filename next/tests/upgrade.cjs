'use strict'
const { click, button, state, run, assert } = require('./browser.cjs')
const fs = require('node:fs'),
  path = require('node:path'),
  { execFileSync, spawnSync } = require('node:child_process')
const previous = process.env.PP_PREVIOUS_BINARY
const next =
  process.env.PP_BINARY || path.join(process.env.CARGO_TARGET_DIR || 'target', 'debug/printpartner-next')
assert.ok(previous)
run(async (p, { restart, stop, root }) => {
  await click(p, 'Try the example')
  await button(p, 'Check pieces').waitFor()
  await click(p, 'Production')
  await click(p, 'Arrange plates')
  await click(p, 'Arrange')
  await p.locator('.bed').first().waitFor()
  const before = await state(p)
  assert.equal(Object.values(before.builds)[0].pieces.length, 24)
  await click(p, 'Settings')
  const [copy] = await Promise.all([
    p.waitForEvent('download'),
    p.getByRole('link', { name: 'Full backup' }).click(),
  ])
  const safe = path.join(root, 'prior.ppnext')
  await copy.saveAs(safe)
  p = await restart()
  const after = await state(p)
  assert.deepEqual(after.builds, before.builds)
  assert.deepEqual(after.history, before.history)
  assert.deepEqual(after.sources, before.sources)
  const info = JSON.parse(execFileSync(next, ['--identity']))
  assert.deepEqual(await (await p.request.get(new URL('/health/version', p.url()).href)).json(), info)
  assert.equal(info.schema, 2)
  await button(p, 'Import previous workshop').waitFor()
  const assets = await p.request.get(new URL('/app.js', p.url()).href)
  assert.ok(assets.ok())
  assert.equal(assets.headers()['cache-control'], 'no-store')
  const restore = spawnSync(next, ['--data', path.join(root, 'recover'), '--restore', safe], { timeout: 6000 })
  assert.equal(restore.status, 0)
  await stop()
  const downgrade = spawnSync(previous, ['--data', root], { timeout: 4000 })
  assert.equal(downgrade.status, 1)
  assert.ok(fs.existsSync(safe))
  const corrupt = path.join(root, 'recover')
  execFileSync('python3', [
    '-c',
    `import sqlite3,sys
db=sqlite3.connect(sys.argv[1])
db.execute("UPDATE assets SET body=zeroblob(length(body))")
db.commit()`,
    path.join(corrupt, 'next.sqlite3'),
  ])
  const damaged = spawnSync(next, ['--data', corrupt], { timeout: 4000 })
  assert.equal(damaged.status, 1)
  assert.match(damaged.stderr.toString(), /missing or incomplete/)
  console.log(
    'PASS previous binary to ' +
      info.version +
      ' with plates, copy IDs, journal and sources intact, recovery, downgrade and same-size corruption refusals'
  )
}, previous)
