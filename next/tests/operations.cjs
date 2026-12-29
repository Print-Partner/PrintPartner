'use strict'
const { run, button, click, shot, state, assert } = require('./browser.cjs')
const fs = require('node:fs')
run(async (p, { root, stop, restart }) => {
  const input = (name) => p.locator('dialog [name=' + name + ']')
  const add = async (name) => {
    await click(p, 'Add printer')
    await input('name').fill(name)
    await input('model').fill('Core 250')
    await click(p, 'Save printer')
    await p.getByRole('heading', { name, exact: true }).waitFor()
  }
  const service = async (name) => {
    await click(
      p.locator('.grid section').filter({ has: p.getByRole('heading', { name, exact: true }) }),
      'Service'
    )
  }
  const narrow = async () => {
    for (const width of [960, 768, 390, 320]) {
      await p.setViewportSize({ width, height: 860 })
      assert.equal(await p.evaluate(() => document.documentElement.scrollWidth), width)
    }
    await p.setViewportSize({ width: 1440, height: 960 })
  }
  await click(p, 'Farm')
  await add('Iris')
  const [id] = Object.keys((await state(p)).farm.printers)
  await service('Iris')
  await input('note').fill('Checked bearings')
  await input('next').fill('2020-01-01')
  await click(p, 'Record service')
  await p.getByText('Service overdue · 1', { exact: true }).waitFor()
  await service('Iris')
  await click(p, 'Add reminder')
  await input('task').fill('Clean drive gears')
  await input('hours').fill('50')
  await input('days').fill('28')
  await click(p, 'Save reminder')
  await p.getByText('Added service reminder for Iris').waitFor()
  const snapshot = await state(p)
  const [task] = Object.keys(snapshot.farm.reminders[id])
  const send = async (action, base = snapshot.version) => {
    const result = await p.request.post(new URL('/api/command', p.url()).href, {
      headers: { 'x-print-partner': '1' },
      data: {
        command: { op: 'farm', action: { printer: id, ...action } },
        request: crypto.randomUUID(),
        base,
      },
    })
    return result.status()
  }
  assert.equal(await send({ kind: 'place', cell: 301 }), 400)
  assert.equal(await send({ kind: 'remind', task: 'Clean drive gears', hours: 20 }), 400)
  assert.equal(await send({ kind: 'remind', task: 'Grease', hours: 0 }), 400)
  assert.deepEqual(await state(p), snapshot)
  await click(p, 'Today')
  await click(p, 'Review service')
  await p.getByText(/0 s of 50 h/).waitFor()
  await click(p, 'Mark done')
  await input('parts').fill('Brush 2')
  await input('note').fill('Lubricated shaft')
  await click(p, 'Complete service')
  await p.getByText('Service overdue · 1', { exact: true }).waitFor()
  await p.getByText(/Serviced Iris/).waitFor()
  assert.equal(await send({ kind: 'service_done', reminder: task, note: 'Duplicate', parts: '' }), 409)
  await click(p, 'Review service')
  await p.getByText('Parts · Brush 2').waitFor()
  await p.getByText('Lubricated shaft').waitFor()
  await shot(p, 'service-cycle')
  await click(p, 'Close')
  await click(p, 'Farm')
  await add('Indigo')
  await click(p, 'Room layout')
  await click(p, 'Move Iris')
  await input('position').selectOption('2')
  await click(p, 'Save position')
  const at = (cell, name) => p.locator(`[data-cell="${cell}"]`).getByRole('heading', { name, exact: true })
  await at(2, 'Iris').waitFor()
  await p.locator('[data-machine]').filter({ hasText: 'Indigo' }).dragTo(p.locator('[data-cell="1"]'))
  await at(1, 'Indigo').waitFor()
  await click(p, 'Move Iris')
  await input('position').selectOption('1')
  await click(p, 'Save position')
  await at(1, 'Iris').waitFor()
  await at(2, 'Indigo').waitFor()
  await narrow()
  await shot(p, 'shelves')
  const expected = (await state(p)).farm
  assert.equal(expected.positions[id], 1)
  assert.notEqual(expected.reminders[id][task].cycle, task)
  assert.equal(expected.service[id].length, 2)
  assert.deepEqual(expected.service[id][1].completed, { task: 'Clean drive gears', parts: 'Brush 2' })
  p = await restart()
  await at(1, 'Iris').waitFor()
  await at(2, 'Indigo').waitFor()
  assert.deepEqual((await state(p)).farm, expected)
  await click(p, 'Edit room for Iris')
  await input('room').fill('Assembly')
  await click(p, 'Save location')
  await at(0, 'Iris').waitFor()
  assert.equal((await state(p)).farm.positions[id], undefined)
  await click(p, 'Back to farm')
  await add('=Test,"quoted"')
  await click(p, 'Activity report')
  await p.locator('[data-report]').first().waitFor()
  await click(p, 'Printer')
  assert.equal(await p.locator('[data-report] th').first().innerText(), 'Iris')
  for (const [range, seconds] of [
    ['day', 86400],
    ['week', 604800],
    ['month', 2592000],
  ]) {
    await p.getByLabel('Time period').selectOption(range)
    await p
      .locator('[data-report]')
      .first()
      .getByText(seconds / 3600 + ' h 0 min', { exact: true })
      .waitFor()
    const [file] = await Promise.all([p.waitForEvent('download'), click(p, 'Export CSV')])
    const csv = fs.readFileSync(await file.path(), 'utf8')
    assert.equal(file.suggestedFilename(), 'print-partner-' + range + '.csv')
    assert.ok(csv.includes(`"'=Test,""quoted"""`))
    assert.equal(csv.trim().split('\r\n').length, 4)
    assert.equal(
      csv
        .split('\r\n')
        .filter((row) =>
          row.endsWith(`,"${seconds}","0","0","0","0","0","0","${seconds}","0.0000","","false","false"`)
        ).length,
      3
    )
  }
  await narrow()
  await click(p, 'Back to farm')
  await click(p, 'Edit =Test,"quoted"')
  await input('name').fill('Saffron')
  await click(p, 'Save printer')
  await p.getByRole('heading', { name: 'Saffron' }).waitFor()
  await click(p, 'Activity report')
  await p.locator('[data-report]').first().waitFor()
  // Load compacted history into this stopped disposable host. No live printer or time travel.
  const restoredCycle = expected.reminders[id][task].cycle
  const otherId = Object.keys(expected.positions).find((k) => k !== id)
  await stop()
  require('node:child_process').execFileSync('python3', [
    '-c',
    `
import sys,json,sqlite3,time
db=sqlite3.connect(sys.argv[1])
def readings(k,start,hours,meters=None):
    at=int(time.time())-start*3600
    row=dict(sample=0,session='prior',condition='unknown',last_known=None,day=[],alerts=[])
    for label,duration in hours:
        end=at+duration*3600
        row['day'].append(dict(start=at,end=end,state=label))
        at=end
    row['sample']=at
    if meters is not None: row['meters']=meters
    db.execute("INSERT INTO private VALUES(?,?)",("observations/"+k,json.dumps(row)))
readings(sys.argv[2],23,[("busy",8),("available",2),("occupied",1),("available",4),("fault",1)],{sys.argv[4]:180005})
readings(sys.argv[3],20,[("busy",5),("paused",1),("busy",7),("occupied",5)])
db.commit()
db.close()
`,
    require('node:path').join(root, 'next.sqlite3'),
    id,
    otherId,
    restoredCycle,
  ])
  p = await restart()
  await p.locator('[data-report]').first().waitFor()
  const report = await (await p.request.get(new URL('/api/activity?range=day', p.url()).href)).json()
  assert.deepEqual(report.devices[id], {
    ready: false,
    waiting: false,
    seconds: {
      printing: 28800,
      ready: 21600,
      occupied: 3600,
      paused: 0,
      fault: 3600,
      unknown: 28800,
      longest_ready: 14400,
    },
  })
  assert.equal(report.devices[otherId].seconds.printing, 43200)
  await click(p, 'Utilization')
  assert.ok((await p.locator('[data-report] th').first().innerText()).startsWith('Indigo'))
  const iris = p.locator('[data-report="' + id + '"]')
  assert.deepEqual(await iris.locator('td').allTextContents(), [
    '50%',
    '8 h 0 min',
    '6 h 0 min',
    '4 h 0 min',
    '8 h 0 min',
    '66.7%',
  ])
  const [download] = await Promise.all([p.waitForEvent('download'), click(p, 'Export CSV')])
  const printed = fs
    .readFileSync(await download.path(), 'utf8')
    .split('\r\n')
    .find((row) => row.startsWith('"Iris",'))
  assert.ok(
    printed.endsWith(
      ',"86400","28800","21600","14400","3600","0","3600","28800","66.6667","50.0000","false","false"'
    )
  )
  await shot(p, 'activity-report')
  await p.setViewportSize({ width: 390, height: 880 })
  await shot(p, 'activity-phone')
  await p.setViewportSize({ width: 1280, height: 920 })
  await click(p, 'Back to farm')
  await p.getByText('Service overdue · 2', { exact: true }).waitFor()
  await service('Iris')
  await p.getByText('Overdue', { exact: true }).waitFor()
  await p.getByText(/50 h 0 min of 50 h/).waitFor()
  await click(p, 'Stop reminder')
  await click(p, 'Stop reminder')
  await p.getByText(/Stopped reminder/).waitFor()
  const final = (await state(p)).farm
  assert.deepEqual(final.service, expected.service)
  assert.deepEqual(final.reminders[id], {})
  console.log(
    'PASS placement, drag, swaps, restart, reminder cycles, stale and invalid submissions, three ranges and safe CSV'
  )
})
