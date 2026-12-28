'use strict'
const { run, state, click, button, assert, shot } = require('./browser.cjs')
const { execFileSync } = require('node:child_process')
run(async (p, { restart }) => {
  if (process.env.PP_NO_WEBGL) {
    assert.equal(await p.evaluate(() => !!document.createElement('canvas').getContext('webgl')), false)
  }
  const model = Buffer.from(
    '<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02"><resources>' +
      ['Clip', 'Keeper']
        .map(
          (name, i) => `<object id="${i + 1}" name="${name}" type="model"><mesh><vertices>
      <vertex x="0" y="0" z="0"/><vertex x="${i + 4}" y="0" z="0"/><vertex x="0" y="6" z="0"/><vertex x="2" y="2" z="9"/>
      </vertices><triangles><triangle v1="2" v2="1" v3="0"/><triangle v1="0" v2="1" v3="3"/>
      <triangle v1="1" v2="2" v3="3"/><triangle v1="2" v2="0" v3="3"/></triangles></mesh></object>`
        )
        .join('') +
      '</resources><build><item objectid="1"/><item objectid="2"/><item objectid="1" transform="1 0 0 0 1 0 0 0 1 15 0 0"/></build></model>'
  )
  const pack = execFileSync(
    'python3',
    [
      '-c',
      `import zipfile,io,sys
f=io.BytesIO()
with zipfile.ZipFile(f,'w') as z:
 z.writestr('_rels/.rels','<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="r0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>')
 z.writestr('[Content_Types].xml','<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/></Types>')
 z.writestr('3D/3dmodel.model',sys.stdin.buffer.read())
sys.stdout.buffer.write(f.getvalue())`,
    ],
    { input: model }
  )
  await click(p, 'New build')
  await p.locator('dialog [name=name]').fill('Cable keeper')
  await click(p, 'Create draft')
  await click(p, 'Add files')
  await p.locator('dialog [name=name]').fill('Fittings')
  await p
    .locator('dialog [name=files]')
    .setInputFiles({ name: 'Fittings.3mf', mimeType: 'application/octet-stream', buffer: pack })
  await click(p, 'Add to plan')
  await p.getByLabel('Keeper (item 2) quantity').waitFor()
  await p.locator('.partrow canvas').last().scrollIntoViewIfNeeded()
  await p.waitForFunction(() => {
    const views = [...document.querySelectorAll('.partrow canvas')]
    return (
      views.length === 3 &&
      views.every(
        (c) =>
          new Set(new Uint32Array(c.getContext('2d').getImageData(0, 0, c.width, c.height).data.buffer))
            .size > 2
      )
    )
  })
  await shot(p, 'objects')
  await click(p, 'Review plan')
  await click(p, 'Accept plan')
  await button(p, 'Bench').waitFor()
  const current = async () => Object.values((await state(p)).builds)[0]
  const build = await current()
  assert.deepEqual(
    build.revisions[0].plan.parts.map((v) => v.name),
    ['Clip (item 1)', 'Clip (item 3)', 'Keeper (item 2)']
  )
  assert.equal(build.pieces.length, 3)
  await p.keyboard.press('1')
  await click(p, 'Check now')
  await click(p, 'Rest good')
  await click(p, 'Save inspection')
  await p.getByText('1 of 3 verified').waitFor()
  await click(p, 'Export')
  await p.locator('dialog [name=scope]').selectOption('remaining')
  const [download] = await Promise.all([p.waitForEvent('download'), click(p, 'Download')])
  const names = JSON.parse(
    execFileSync('python3', [
      '-c',
      'import zipfile,sys,json; z=zipfile.ZipFile(sys.argv[1]);print(json.dumps([k for k in z.namelist() if k.endswith(".stl")]))',
      await download.path(),
    ])
  )
  assert.equal(names.length, 2)
  const saved = await current()
  p = await restart()
  assert.deepEqual((await current()).pieces, saved.pieces)
  console.log(
    'PASS 3MF names, repeated instances, three rendered thumbnails, one inspected and two remaining STL exports after restart'
  )
})
