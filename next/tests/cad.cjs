'use strict'
const { run, state, click, button, shot, assert } = require('./browser.cjs')
const fs = require('node:fs'),
  path = require('node:path'),
  os = require('node:os')
const { execFileSync } = require('node:child_process')
run(async (p, { restart }) => {
  const base = process.env.PP_NEXT_CAD
  const sample = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-cad-'))
  try {
    const resources = path.join(base, 'share/opencascade/resources')
    execFileSync(
      path.join(base, 'bin/DRAWEXE'),
      ['-b', '-c', 'pload MODELING XDE; box sample 11 12 13; stepwrite 0 sample sample.step'],
      {
        env: {
          HOME: sample,
          LD_LIBRARY_PATH: base + '/lib',
          TCL_LIBRARY: base + '/lib/tcl8.6',
          DRAWHOME: resources + '/DrawResources',
          DRAWDEFAULT: resources + '/DrawResources/DrawDefault',
          CSF_OCCTResourcePath: resources,
        },
        cwd: sample,
        timeout: 30000,
      }
    )
    await click(p, 'Library')
    await click(p, 'Add files')
    await p.locator('dialog [name=name]').fill('Cabinet')
    await p.locator('dialog [name=files]').setInputFiles(path.join(sample, 'sample.step'))
    await click(p, 'Save source')
    await click(p, '3D preview')
    await button(p, 'Rotate').waitFor({ timeout: 25000 })
    await p.getByText(/12 display triangles/).waitFor()
    const rendered = () => p.locator('#assembly').evaluate((c) => c.toDataURL())
    const first = await rendered()
    await click(p, 'Rotate')
    assert.notEqual(await rendered(), first)
    const [dl] = await Promise.all([p.waitForEvent('download'), p.getByText('Download GLB').click()])
    const raw = fs.readFileSync(await dl.path())
    assert.equal(raw.toString('ascii', 0, 4), 'glTF')
    const manifest = JSON.parse(raw.toString('utf8', 20, 20 + raw.readUInt32LE(12)))
    assert.ok(manifest.meshes[0].primitives[0].attributes.POSITION >= 0)
    await shot(p, 'mesh')
    await click(p, 'Part tree')
    await p.getByText(/1 occurrences/).waitFor()
    await p.locator('#tree button').first().click()
    await p
      .locator('#selectedPart')
      .getByText(/1 in assembly/)
      .waitFor()
    const key = Object.values((await state(p)).sources)[0].versions[0].files[0].hash
    delete process.env.PP_NEXT_CAD
    p = await restart()
    const r = await p.request.get(new URL('/api/machine/' + key + '/glb', p.url()).href)
    assert.equal(r.status(), 200)
    assert.deepEqual(await r.body(), raw)
    console.log(
      'PASS synthetic STEP, assembly tree, sandboxed Open CASCADE, browser rotation, GLB and cached preview after restart without converter'
    )
  } finally {
    fs.rmSync(sample, { force: true, recursive: true })
  }
})
