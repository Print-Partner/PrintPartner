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
  const restore = spawnSync(next, ['--data', path.join(root, 'recover'), '--restore', safe], {
    timeout: 6000,
  })
  assert.equal(restore.status, 0)
  await stop()
  const legacy =
    execFileSync(previous, ['--version'], { encoding: 'utf8' }).trim() === 'printpartner-next 0.1.0'
  const prior = legacy ? { schema: 1 } : JSON.parse(execFileSync(previous, ['--identity']))
  const digest = (file) =>
    require('node:crypto').createHash('sha256').update(fs.readFileSync(file)).digest('hex')
  const snapshot = () =>
    Object.fromEntries(
      fs
        .readdirSync(root)
        .filter((n) => n.startsWith('next.sqlite3'))
        .map((n) => [n, digest(path.join(root, n))])
    )
  const raw = snapshot()
  const rehearsal = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'pp-update-'))
  try {
    const archive = path.join(rehearsal, 'verified.ppnext')
    const result = JSON.parse(
      execFileSync(next, ['--prepare-update', archive, '--data', root], { input: '', timeout: 10000 })
    )
    assert.equal(result.backup, digest(archive))
    assert.ok(result.events > 0 && result.files > 0)
    assert.deepEqual(snapshot(), raw)
    execFileSync(next, ['--data', path.join(rehearsal, 'restore'), '--restore', archive])
    if (prior.schema < info.schema) {
      const downgrade = spawnSync(previous, ['--data', root], { timeout: 4000 })
      assert.equal(downgrade.status, 1)
    }
    const future = path.join(rehearsal, 'restore', 'next.sqlite3')
    execFileSync('python3', [
      '-c',
      'import sqlite3,sys\ndb=sqlite3.connect(sys.argv[1])\ndb.execute("PRAGMA user_version=999")\ndb.close()',
      future,
    ])
    const newer = digest(future)
    for (const program of [previous, next]) {
      const refusal = spawnSync(program, ['--data', path.dirname(future)], { timeout: 4000 })
      assert.equal(refusal.status, program === next || prior.schema === info.schema ? 78 : 1)
      assert.equal(digest(future), newer)
    }
  } finally {
    fs.rmSync(rehearsal, { recursive: true, force: true })
  }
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
