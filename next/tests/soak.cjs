'use strict'
// Extend the real Spoolman scenario while its interrupted deduction is still unresolved.
const { assert, state } = require('./browser.cjs')
const { execFileSync } = require('node:child_process')
const { once } = require('node:events')
const { setTimeout: delay } = require('node:timers/promises')
const fs = require('node:fs')
const http = require('node:http')
const crypto = require('node:crypto')

function resources(pid) {
  if (process.platform === 'linux') {
    const root = '/proc/' + pid
    return {
      descriptors: fs.readdirSync(root + '/fd').length,
      threads: fs.readdirSync(root + '/task').length,
      rssKiB: Number(fs.readFileSync(root + '/status', 'utf8').match(/^VmRSS:\s+(\d+) kB$/m)[1]),
    }
  }
  assert.equal(process.platform, 'darwin')
  const output = (cmd, ...args) => execFileSync(cmd, args, { encoding: 'utf8' }).trim()
  const rssKiB = Number(output('ps', '-o', 'rss=', '-p', String(pid)))
  const threads = output('ps', '-M', '-o', 'time=', '-p', String(pid)).split('\n').filter(Boolean).length
  const descriptors = output('lsof', '-nP', '-a', '-p', String(pid), '-Ff')
    .split('\n')
    .filter((s) => /^f\d+$/.test(s)).length
  return { descriptors, threads, rssKiB }
}

async function slowReader(p) {
  const cookie = (await p.context().cookies(p.url())).map((c) => c.name + '=' + c.value).join('; ')
  const req = http.get(new URL('/api/backup/full', p.url()), {
    agent: false,
    headers: { cookie },
    signal: AbortSignal.timeout(15000),
  })
  const [res] = await once(req, 'response')
  assert.equal(res.statusCode, 200)
  assert.ok(Number(res.headers['content-length']) > 3000000)
  res.pause()
  return res
}

module.exports = async function soak({ p, host, build, command, api, checkCharges }) {
  const seconds = Number(process.env.PP_SOAK_SECONDS)
  const interval = Number(process.env.PP_SOAK_INTERVAL || 30)
  assert.ok(Number.isSafeInteger(seconds) && seconds >= 3 && Number.isSafeInteger(interval) && interval > 0)
  const { pid, binary } = host()
  const output = process.env.PP_SOAK_RECEIPT
  const log = (data) =>
    fs.appendFileSync(output, JSON.stringify({ at: new Date().toISOString(), ...data }) + '\n')
  fs.writeFileSync(output, '', { flag: 'wx', mode: 0o600 })
  let offline = false,
    uploads = 0,
    outages = 0
  const printer = http.createServer(async (req, res) => {
    for await (const _ of req) {
      /* Drain the simulated toolpath. */
    }
    if (req.method !== 'GET') {
      uploads++
      req.socket.destroy()
    } else if (offline) {
      outages++
      req.socket.destroy()
    } else {
      res.setHeader('content-type', 'application/json')
      res.end(
        JSON.stringify({
          result: { status: { print_stats: { state: 'standby' }, display_status: { progress: 0 } } },
        })
      )
    }
  })
  printer.listen(0, '127.0.0.1')
  await once(printer, 'listening')
  try {
    const farm = (action) => command({ op: 'farm', action })
    const target = (
      await farm({
        kind: 'printer',
        printer: {
          name: 'Soak',
          model: 'Simulated',
          driver: 'moonraker',
          nozzle: 0.4,
          width: 220,
          depth: 220,
          height: 220,
        },
      })
    ).id
    await api('connect/' + target, { enabled: true, endpoint: 'http://127.0.0.1:' + printer.address().port })
    const s = await state(p)
    const meta = {
      base: s.version,
      request: crypto.randomUUID(),
      printer: target,
      build,
      minutes: 4,
      start: false,
    }
    const file = {
      name: 'fixture.gcode',
      mimeType: 'text/plain',
      buffer: Buffer.from(
        '; printing object Test__' +
          s.builds[build].pieces.at(-1).id +
          ' id:0 copy 0\n; total filament used [g] = 3\n'
      ),
    }
    // Force backpressure on the paused backup client with a synthetic, incompressible file.
    file.buffer = Buffer.concat([
      file.buffer,
      Buffer.from('; ' + crypto.randomBytes(3 * 1024 * 1024).toString('base64') + '\n'),
    ])
    async function stage(step) {
      const reply = await p.request.post(new URL('/api/toolpath/' + step, p.url()).href, {
        headers: { 'x-print-partner': '1' },
        multipart: { file, meta: JSON.stringify(meta) },
      })
      assert.equal(reply.status(), 200)
      return reply.json()
    }
    meta.binding = (await stage('preview')).report.binding
    const job = (await stage('stage')).id
    const dispatch = {
      job,
      binding: (await api('farm')).devices[target].binding,
      confirm: true,
      start: false,
    }
    const base = async () => (await state(p)).version
    await api('dispatch', { ...dispatch, base: await base() })
    const uncertain = (await state(p)).farm.queue.jobs[job]
    assert.equal(uncertain.phase, 'unknown')
    assert.equal(uploads, 1)
    await api('reconcile', { base: await base(), job, attempt: uncertain.attempt, sent: true })
    await farm({ kind: 'finish', job, failed: false, measured: 3 })
    const verify = async (page) => {
      const recorded = (await state(page)).farm.queue.jobs[job]
      assert.equal(recorded.phase, 'finished')
      assert.equal(recorded.attempt, uncertain.attempt)
      assert.equal(uploads, 1)
      checkCharges()
    }
    await verify(p)
    const maxGrowth = { descriptors: 24, threads: 12, rssKiB: 65536 }
    const initial = resources(pid)
    const hash = crypto.createHash('sha256').update(fs.readFileSync(binary)).digest('hex')
    const cdp = await p.context().newCDPSession(p)
    const began = performance.now()
    const elapsed = () => (performance.now() - began) / 1000
    log({
      event: 'begin',
      platform: process.platform,
      pid,
      seconds,
      interval,
      sha256: hash,
      initial,
      maxGrowth,
    })
    let cycles = 0
    const peaks = { ...initial }
    const status = new URL('/api/status/' + target, p.url()).href
    const refresh = async () => {
      for (let attempt = 0; attempt < 3; attempt++) {
        const r = await p.request.post(status, { headers: { 'x-print-partner': '1' }, data: {} })
        const result = await r.json()
        if (r.status() === 409 && result.error === 'A newer status was recorded. Refresh the printer.') {
          log({ event: 'status-superseded', cycles, offline })
          continue
        }
        if (offline) assert.ok([400, 409, 502].includes(r.status()))
        else {
          assert.equal(r.status(), 200)
          assert.equal(result.state, 'standby')
        }
        return
      }
      throw Error('No current printer status after three reads')
    }
    do {
      const reader = await slowReader(p)
      try {
        offline = true
        const before = outages
        await refresh()
        assert.ok(outages > before)
        assert.equal((await api('farm')).devices[target].status.state, 'unreachable')
        await p.context().setOffline(true)
        assert.equal(await p.evaluate(() => navigator.onLine), false)
        await cdp.send('Page.setWebLifecycleState', { state: 'frozen' })
        process.kill(pid, 'SIGSTOP')
        try {
          await delay(250)
        } finally {
          process.kill(pid, 'SIGCONT')
        }
        await cdp.send('Page.setWebLifecycleState', { state: 'active' })
        await p.context().setOffline(false)
        offline = false
        await refresh()
        assert.equal((await api('farm')).devices[target].status.state, 'standby')
        assert.equal((await p.request.get(new URL('/health', p.url()).href)).status(), 200)
        await api('dispatch', { ...dispatch, base: await base() }, 409)
        await verify(p)
        assert.ok(!reader.complete)
      } finally {
        reader.destroy()
      }
      const current = resources(pid)
      for (const name of Object.keys(initial)) {
        assert.ok(
          current[name] > 0 && current[name] <= initial[name] + maxGrowth[name],
          name + ' budget exceeded: ' + current[name]
        )
        peaks[name] = Math.max(peaks[name], current[name])
      }
      cycles++
      log({ event: 'sample', cycles, elapsed: elapsed(), current, uploads, outages })
      await delay(Math.max(0, Math.min(interval, seconds - elapsed()) * 1000))
    } while (elapsed() < seconds)
    await verify(p)
    const measured = elapsed()
    log({ event: 'finish', cycles, elapsed: measured, peaks, uploads, outages })
    return async (page) => {
      await verify(page)
      log({ event: 'reopened', uploads, charges: 1, phase: 'finished' })
      console.log(
        'PASS lifecycle faults, one upload and deduction, terminal job after restart',
        JSON.stringify({ cycles, measured, peaks })
      )
    }
  } finally {
    printer.closeAllConnections()
    printer.close()
  }
}
