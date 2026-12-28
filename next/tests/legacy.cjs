'use strict'
const { run, click, shot, state, assert } = require('./browser.cjs')
const { spawnSync, execFileSync } = require('node:child_process')
const fs = require('node:fs'),
  path = require('node:path'),
  os = require('node:os')
const binary =
  process.env.PP_BINARY || path.join(process.env.CARGO_TARGET_DIR || 'target', 'debug/printpartner-next')
run(async (p, { restart }) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-import-'))
  const f = (name) => path.join(root, name)
  const start = (...args) => spawnSync(binary, args, { encoding: 'utf8', timeout: 9000 })
  const inspect = (name, ...args) => start('--import-legacy', f(name), ...args)
  try {
    execFileSync('python3', [path.join(__dirname, 'legacy-fixture.py'), root])
    const archive = 'good.tar.gz',
      stopped = 'stopped'
    const before = fs.readFileSync(f('stopped/print-partner.db'))
    const dry = inspect(archive)
    assert.equal(dry.status, 0, dry.stderr)
    assert.ok(!dry.stdout.includes('discard-me'))
    const report = JSON.parse(dry.stdout)
    assert.deepEqual([report.revisions, report.copies, report.verified, report.plates], [1, 2, 1, 1])
    assert.equal(start('--data', root).status, 78)
    assert.equal(start('--data', f(stopped)).status, 1)
    assert.equal(inspect('v1.tar.gz').status, 0)
    assert.equal(report.history, 3)
    assert.equal(inspect('matched-hash.tar.gz').status, 0)
    for (const name of [
      'missing',
      'changed',
      'bad-ids',
      'wrong-project',
      'unpinned',
      'db-only',
      'scope',
      'plate-count',
      'journal',
      'trailing',
    ])
      assert.equal(inspect(name + '.tar.gz').status, 1)
    const folder = JSON.parse(inspect(stopped).stdout)
    assert.equal(folder.drafts, 1)
    const apply = (digest, target) => inspect(stopped, '--confirm-import', digest, '--data', f(target))
    assert.equal(apply('bad', 'wrong').status, 1)
    assert.equal(fs.existsSync(f('wrong')), false)
    assert.equal(apply(folder.digest, 'stopped/nested').status, 1)
    assert.equal(apply(folder.digest, 'new').status, 0)
    assert.equal(apply(folder.digest, 'new').status, 1)
    assert.deepEqual(before, fs.readFileSync(f('stopped/print-partner.db')))
    assert.ok(!fs.readFileSync(f('new/next.sqlite3')).includes('discard-me'))
    await click(p, 'Settings')
    await click(p, 'Import previous workshop')
    await p.locator('dialog input[type=file]').setInputFiles(f(archive))
    await click(p, 'Inspect copy')
    await p.getByText('1 build · 1 accepted plan · 1 draft').waitFor()
    await shot(p, 'import')
    await click(p, 'Import into empty workshop')
    await p.getByText('Tool rail', { exact: true }).first().waitFor()
    const expected = await state(p),
      b = expected.builds['42']
    assert.equal(expected.settings.orders, true)
    assert.equal(b.revisions[0].id, '101')
    assert.equal(b.revisions[0].plan.parts[0].color, '#125964')
    assert.equal(b.draft.parts[0].color, '#167A6C')
    assert.equal(b.revisions[0].plan.parts.length, 1)
    assert.equal(expected.farm.printers['printer-p1'].width, 190)
    assert.ok(b.notes.some((n) => n.body.includes('Copy 1')))
    assert.equal(b.draft.parts[0].quantity, 3)
    assert.equal(b.revisions[0].plan.parts[0].quantity, 2)
    assert.deepEqual(
      b.pieces.map((x) => x.mark),
      ['fitted', 'open']
    )
    const plate = b.production.plates[0]
    assert.equal(plate.id, 'tray-5')
    assert.equal(plate.bed.printer, 'printer-p1')
    assert.deepEqual(plate.items, [
      { unit: b.pieces[0].id, x: 14, y: 12, angle: 90, pinned: false },
      { unit: b.pieces[1].id, x: 10, y: 12, angle: 0, pinned: true },
    ])
    assert.ok(b.notes[0].body.includes('Lightly sand'))
    assert.equal(expected.farm.printers['printer-p1'].offline, true)
    p = await restart()
    assert.deepEqual((await state(p)).builds, expected.builds)
    await click(p, 'Settings')
    const [copy] = await Promise.all([
      p.waitForEvent('download'),
      p.getByRole('link', { name: 'Full backup' }).click(),
    ])
    await copy.saveAs(f('backup.ppnext'))
    const restored = start('--data', f('copy'), '--restore', f('backup.ppnext'))
    assert.equal(restored.status, 0, restored.stderr)
    console.log('PASS previous workshop inspection, refusals, offline profiles, identities, restart and restore')
  } finally {
    fs.rmSync(root, { recursive: true, force: true })
  }
})
