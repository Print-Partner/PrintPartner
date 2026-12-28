'use strict'
const { run, click, button, state, assert } = require('./browser.cjs')
const fs = require('node:fs'),
  path = require('node:path'),
  os = require('node:os')
const { spawn } = require('node:child_process'),
  { once } = require('node:events'),
  { createHash } = require('node:crypto')
const digest = (bytes) => createHash('sha256').update(bytes).digest('hex')
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
run(async (p, { restart }) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-slice-'))
  const program =
    process.env.PP_SLICER_BINARY || path.join(process.env.CARGO_TARGET_DIR || 'target', 'debug/pp-slicer')
  const secret = crypto.randomUUID(),
    token = path.join(dir, 'token')
  fs.writeFileSync(token, secret, { mode: 0o600 })
  let service, url
  async function start() {
    service = spawn(
      program,
      [
        '--data',
        path.join(dir, 'jobs'),
        '--token-file',
        token,
        '--executable',
        process.env.PP_PRUSA,
        '--timeout',
        '60',
        ...(url ? ['--listen', new URL(url).host] : []),
      ],
      {
        stdio: ['ignore', 'pipe', 'inherit'],
        env: { ...process.env, LD_LIBRARY_PATH: process.env.PP_PRUSA_LIB || '' },
      }
    )
    const [chunk] = await Promise.race([
      once(service.stdout, 'data'),
      once(service, 'exit').then(() => {
        throw Error('slicer did not start')
      }),
    ])
    url = chunk.toString().trim().split(' ')[1]
  }
  async function stop() {
    if (service?.pid) {
      service.kill('SIGKILL')
      await once(service, 'exit')
      service = null
    }
  }
  const req = (id, method = 'GET', body) =>
    fetch(url + '/jobs/' + id, { headers: { authorization: 'Bearer ' + secret }, method, body })
  try {
    await start()
    await click(p, 'Try the example')
    await click(p, 'Production')
    await click(p, 'Arrange plates')
    await click(p, 'Arrange')
    await button(p, '3MF').first().waitFor()
    const [download] = await Promise.all([p.waitForEvent('download'), button(p, '3MF').first().click()])
    const plate = fs.readFileSync(await download.path())
    const id = crypto.randomUUID()
    assert.equal((await fetch(url + '/jobs/' + id)).status, 401)
    const first = await req(id, 'POST', plate)
    assert.equal(first.status, 200)
    assert.equal((await first.json()).input, digest(plate))
    assert.equal((await (await req(id, 'POST', plate)).json()).id, id)
    const second = crypto.randomUUID()
    await req(second, 'POST', plate)
    await req(second, 'DELETE')
    const wait = async (k) => {
      for (let i = 0; i < 300; i++) {
        const data = await (await req(k)).json()
        if (!['running', 'cancelling'].includes(data.state)) return data
        await sleep(90)
      }
      throw Error('Still waiting for slicer')
    }
    const result = await wait(id)
    assert.equal(result.state, 'complete')
    assert.equal((await wait(second)).state, 'cancelled')
    assert.equal((await req(second + '/result')).status, 409)
    const file = await req(id + '/result'),
      bytes = Buffer.from(await file.arrayBuffer())
    assert.equal(bytes.length, result.size)
    assert.equal(digest(bytes), result.artifact)
    assert.ok(bytes.includes(Buffer.from('PrusaSlicer')))
    assert.ok(bytes.includes(Buffer.from('G1 X')))
    await stop()
    await start()
    assert.deepEqual(await wait(id), result)
    assert.deepEqual(await (await req(id, 'POST', plate)).json(), result)
    console.log(
      'PASS real PrusaSlicer, authentication, idempotent start, status, cancellation, restart. G-code bytes ' +
        bytes.length +
        ' for ' +
        plate.length +
        ' plate bytes.'
    )
    if (process.env.PP_TEST_ADAPTER) {
      const k = Object.keys((await state(p)).builds)[0]
      const post = async (name, obj, code = 200) => {
        const reply = await p.request.post(new URL('/api/' + name, p.url()).href, {
          data: obj,
          headers: { 'x-print-partner': '1' },
        })
        assert.equal(reply.status(), code)
        return reply.json()
      }
      await button(p, 'Slice').first().click()
      await click(p, 'Set up slicing')
      await p.locator('dialog [name=endpoint]').fill(url)
      await p.locator('dialog [name=token]').fill(secret)
      await click(p, 'Connect service')
      await p.locator('dialog').waitFor({ state: 'hidden' })
      const S = await state(p),
        q = { build: k, base: S.version, plate: S.builds[k].production.plates[0].id, id: crypto.randomUUID() }
      await button(p, 'Slice').first().click()
      await click(p, 'Slice with service')
      await p.getByText('Running', { exact: true }).waitFor()
      const jobs = await p.request.get(new URL('/api/slicer', p.url()).href)
      q.id = (await jobs.json()).jobs[0].id
      assert.equal((await wait(q.id)).state, 'complete')
      p = await restart()
      await button(p, 'Production').waitFor()
      await button(p, 'Slice').first().click()
      await click(p, 'Refresh')
      const [saved] = await Promise.all([p.waitForEvent('download'), click(p, 'Download G-code')])
      const status = await post('slicer/status/' + q.id, {})
      assert.equal(digest(fs.readFileSync(await saved.path())), status.artifact)
      assert.equal(status.state, 'complete')
      const resultFile = await p.request.get(new URL('/api/slicer/result/' + q.id, p.url()).href)
      assert.equal(digest(await resultFile.body()), status.artifact)
      const alternate = await post('slicer/start', { ...q, id: crypto.randomUUID() })
      await post('slicer/cancel/' + alternate.id, {})
      assert.equal((await wait(alternate.id)).state, 'cancelled')
      const command = {
        op: 'layout',
        build: k,
        change: { kind: 'empty', name: 'Later', bed: { name: 'Desk', width: 250, depth: 250, margin: 3 } },
      }
      await post('command', { request: crypto.randomUUID(), base: (await state(p)).version, command })
      const stale = await p.request.get(new URL('/api/slicer/result/' + q.id, p.url()).href)
      assert.equal(stale.status(), 409)
      console.log('PASS product adapter, authenticated result after restart, cancellation, stale plate refusal')
    }
  } finally {
    await stop()
    fs.rmSync(dir, { force: true, recursive: true })
  }
})
