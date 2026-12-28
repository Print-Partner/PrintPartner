'use strict'
const { run, click, button, shot, state, assert } = require('./browser.cjs')
const fs = require('node:fs'),
  path = require('node:path')
run(async (p, { restart, root }) => {
  function put(relative, body) {
    const file = path.join(root, relative)
    fs.mkdirSync(path.dirname(file), { recursive: true })
    fs.writeFileSync(file, body)
    return file
  }
  const raw =
    'layer_height = 0.23\nperimeters = 3\nfill_density = 18%\npost_process = do-not-include\nprinthost_apikey = do-not-include'
  const fine = put('prusa/print/Fine.ini', raw)
  put('prusa/printer/Core.ini', 'nozzle_diameter = 0.4')
  const silk = put(
    'orca/user/default/filament/Gold.json',
    JSON.stringify({ name: 'Silk', filament_type: ['PLA'], hidden: 'do-not-include' })
  )
  const detail = put(
    'bambu/user/42/process/Detail.json',
    JSON.stringify({
      name: 'Detail',
      inherits: 'Draft 0.28',
      layer_height: '0.12',
      wall_loops: '4',
      sparse_infill_density: '12%',
    })
  )
  const trash = put('outside/Secret.ini', 'layer_height = 0.11')
  fs.symlinkSync(trash, path.join(root, 'prusa/print/Invisible.ini'))
  const args = ['prusa', 'orca', 'bambu'].flatMap((app) => [
    '--slicer-profiles',
    app + '=' + path.join(root, app),
  ])
  await click(p, 'Try the example')
  await button(p, 'Check pieces').waitFor()
  const before = (await state(p)).version
  p = await restart(args)
  const get = async () => (await p.request.get(new URL('/api/profiles', p.url()).href)).json()
  await click(p, 'Settings')
  await click(p, 'Slicer profiles')
  await p.getByText('4 profiles', { exact: true }).waitFor()
  let data = await get()
  assert.equal(data.sources.length, 3)
  assert.equal(data.sources[0].errors, 1)
  assert.equal(data.profiles.length, 4)
  assert.doesNotMatch(JSON.stringify(data), /Secret|Invisible|do-not-include|post_process|printhost_apikey/)
  const getProfile = (name) => data.profiles.find((x) => x.name === name)
  assert.equal(getProfile('Detail').process.fill_density, 12)
  assert.match(getProfile('Detail').detail, /Overrides only/)
  await p.getByText(/Inherited settings stay/).waitFor()
  assert.equal(getProfile('Silk').detail, 'PLA')
  assert.equal(getProfile('Core').detail, '0.4 mm nozzle')
  const fineCard = p.locator('#profileRows article').filter({ hasText: 'Fine' })
  await click(fineCard, 'Use by default')
  await button(fineCard, 'Clear default').waitFor()
  const selected = getProfile('Fine')
  fs.writeFileSync(fine, raw.replace('0.23', '0.25'))
  await fineCard.getByText(/0\.25/).waitFor({ timeout: 11000 })
  assert.notEqual((await get()).profiles.find((p) => p.id === selected.id).version, selected.version)
  fs.writeFileSync(detail, '{bad')
  fs.unlinkSync(silk)
  await click(p, 'Sync now')
  await p.getByText('File unreadable', { exact: true }).waitFor()
  assert.equal((await get()).profiles.length, 3)
  fs.writeFileSync(detail, JSON.stringify({ name: 'Detail', layer_height: '0.14', wall_loops: '5' }))
  await click(p, 'Sync now')
  await p.getByText(/0\.14/).waitFor()
  const bambu = p.locator('#slicerSources .entry').filter({ hasText: 'bambu' })
  await click(bambu, 'Pause')
  await button(bambu, 'Resume').waitFor()
  await click(p, 'New profile')
  const fill = async (name, v) => p.locator('dialog [name=' + name + ']').fill(v)
  await fill('name', 'Fixture walls')
  await fill('perimeters', '5')
  await fill('layer_height', '0.2')
  await click(p, 'Save profile')
  await p.getByText('Fixture walls', { exact: true }).waitFor()
  p = await restart(args)
  await p.getByText('Fixture walls', { exact: true }).waitFor()
  data = await get()
  assert.equal(data.preferred, selected.id)
  assert.equal(data.sources[2].disabled, true)
  assert.equal(getProfile('Fixture walls').process.perimeters, 5)
  assert.equal(getProfile('Detail'), undefined)
  await click(p, 'Resume')
  await p.getByText('4 profiles', { exact: true }).waitFor()
  await shot(p, 'slicer-profiles')
  await p.setViewportSize({ width: 390, height: 850 })
  assert.equal(await p.evaluate(() => document.documentElement.scrollWidth), 390)
  await p.locator('[name=profileApp]').selectOption('workshop')
  await p.getByText('1 profile', { exact: true }).waitFor()
  await click(p, 'Edit')
  await fill('name', 'Outer shells')
  await click(p, 'Save profile')
  await p.getByText('Outer shells', { exact: true }).waitFor()
  await click(p, 'Delete')
  await click(p, 'Delete profile')
  await p.getByText('0 profiles', { exact: true }).waitFor()
  assert.equal((await state(p)).version, before)
  console.log(
    'PASS automatic profile updates, last good read, deletion, preferences, local editing and field allowlist'
  )
})
