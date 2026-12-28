'use strict'
const { run, click, button, shot, state, assert } = require('./browser.cjs')
const { execFileSync } = require('node:child_process')
const fixture = Buffer.from(
  'solid lug\nfacet normal 0 0 1\n outer loop\n vertex 0 0 0\n vertex 12 0 0\n vertex 0 12 0\n endloop\n endfacet\nendsolid lug\n'
)
run(async (p, { restart }) => {
  const el = (name) => p.locator('dialog [name="' + name + '"]')
  const save = async () => {
    const [file] = await Promise.all([p.waitForEvent('download'), click(p, 'Download sorted STLs')])
    const data = JSON.parse(
      execFileSync('python3', [
        '-c',
        `import zipfile,json,sys,hashlib
z=zipfile.ZipFile(sys.argv[1])
m=json.loads(z.read('manifest.json'))
assert set(z.namelist())=={'manifest.json'}|{u['path'] for u in m['units']}
assert all(hashlib.sha256(z.read(u['path'])).hexdigest()==u['sha256'] for u in m['units'])
print(json.dumps(m['units']))`,
        await file.path(),
      ])
    )
    return data
  }
  await click(p, 'New build')
  await el('name').fill('Milo')
  await click(p, 'Create draft')
  await click(p, 'Add files')
  await el('name').fill('Frame')
  await el('files').setInputFiles(
    ['[a] cover-a.stl', 'rail-SS.STL', 'foot-S.stl', 'clip.stl'].map((name, i) => ({
      name,
      mimeType: 'application/octet-stream',
      buffer: Buffer.from(fixture.toString().replace('12 0 0', 12 + i + ' 0 0')),
    }))
  )
  await click(p, 'Add to plan')
  await p.locator('[data-qty]').first().fill('2')
  await p.getByText('Draft saved').first().waitFor()
  await click(p, 'Review plan')
  await click(p, 'Accept plan')
  await button(p, 'Bench').waitFor()
  const snapshot = await state(p)
  const [key, initial] = Object.entries(snapshot.builds)[0]
  const plan = initial.revisions.at(-1).plan
  const rail = plan.parts.find((x) => x.path.endsWith('rail-SS.STL'))
  const clip = plan.parts.find((x) => x.path.endsWith('clip.stl'))
  await click(p, 'Export')
  await click(p, 'Group by filename')
  await click(p, 'Use Milo rules')
  await p.getByText('5 copies ready', { exact: true }).waitFor()
  const preview = await p.locator('#groupMatches').innerText()
  for (const g of ['Aesthetic', 'Semi-structural', 'Structural', 'Unassigned'])
    assert.ok(preview.includes('/' + g + '/'))
  await click(p, 'Add rule')
  await el('suffix').last().fill('SS')
  await el('folder').last().fill('Reinforced')
  await p.getByText(/1 conflict to resolve/).waitFor()
  assert.equal(await button(p, 'Download sorted STLs').isEnabled(), false)
  await p.getByLabel('Exception for ' + rail.path).selectOption('Reinforced')
  await p.getByText('5 copies ready', { exact: true }).waitFor()
  const ambiguous = {
    version: snapshot.version,
    filename: {
      definition: {
        name: 'Conflicting',
        exceptions: {},
        rules: [
          { suffix: '-SS', group: 'One' },
          { suffix: 'SS', group: 'Two' },
        ],
      },
      order: 'group_first',
    },
  }
  const response = await p.request.post(new URL('/api/export/' + key + '/stl', p.url()).href, {
    data: ambiguous,
    headers: { 'x-print-partner': '1' },
  })
  assert.equal(response.status(), 400)
  assert.match((await response.json()).error, /matches several groups/)
  await el('bucket').selectOption('Reinforced')
  await el('folder').last().fill('Renamed group')
  await p
    .locator('#groupMatches')
    .getByText(/Renamed group\//)
    .first()
    .waitFor()
  assert.equal(await el('bucket').inputValue(), 'Renamed group')
  assert.equal(await p.getByLabel('Exception for ' + rail.path).inputValue(), 'Renamed group')
  await el('folder').last().fill('Reinforced')
  await p
    .locator('#groupMatches')
    .getByText(/Reinforced\//)
    .first()
    .waitFor()
  await el('bucket').selectOption('')
  await el('groupName').fill('Frame settings')
  await click(p, 'Save groups')
  await p.locator('#groupSaved').getByText('Saved', { exact: true }).waitFor()
  await shot(p, 'filename-groups')
  await p.setViewportSize({ width: 320, height: 710 })
  assert.ok(await p.locator('dialog').evaluate((d) => d.scrollWidth === d.clientWidth))
  await p.setViewportSize({ width: 1440, height: 960 })
  await el('order').selectOption('group_first')
  const first = await save()
  assert.equal(first.length, 5)
  assert.deepEqual(first.map((x) => x.unit).sort(), initial.pieces.map((x) => x.id).sort())
  assert.ok(first.some((x) => x.path.startsWith('Reinforced/') && x.part === rail.key))
  assert.ok(first.some((x) => x.path.startsWith('Unassigned/') && x.part === clip.key))
  p = await restart()
  await click(p, 'Export')
  await click(p, 'Group by filename')
  await p.getByText('5 copies ready', { exact: true }).waitFor()
  assert.equal(await el('groupName').inputValue(), 'Frame settings')
  await el('role').selectOption(rail.role)
  await el('bucket').selectOption('Reinforced')
  const remaining = await save()
  assert.ok(
    remaining.length > 0 && remaining.every((x) => x.part === rail.key && x.path.includes('/Reinforced/'))
  )
  await click(p, 'Export')
  await click(p, 'Group by filename')
  await el('folder').last().fill('../unsafe')
  await p
    .locator('#groupCount')
    .getByText(/folder name/)
    .waitFor()
  await click(p, 'Close')
  const saved = Object.values((await state(p)).builds)[0]
  assert.deepEqual(saved.pieces, initial.pieces)
  assert.equal(saved.filename_groups.exceptions[rail.key], 'Reinforced')
  console.log(
    'PASS Milo suffixes, custom rules, conflicts, exceptions, role filters, both orders, restart and exact ZIP members'
  )
})
