'use strict'
// Run on an idle, reserved host. Excludes setup. Each command waits for a
// receipt, a current view, the correct DOM and two browser animation frames.
const { run, state, click, button, assert } = require('./browser.cjs')
run(async (p, { restart }) => {
  await click(p, 'Try the example')
  await button(p, 'Check pieces').waitFor()
  await p.evaluate(async () => {
    stream.close()
    const part = accept(Object.values(S.builds)[0]).parts[0]
    const layers = accept(Object.values(S.builds)[0]).layers
    let base = S.version
    const send = async (request, command) => {
      await api('command', { base: base++, request, command })
    }
    for (let j = 0; j < 12; j++) {
      const build = 'work' + j
      const plan = {
        name: 'Grid ' + j,
        layers,
        parts: Array.from({ length: 32 }, (_, i) => ({
          ...part,
          quantity: 32,
          key: 'p' + i,
          name: 'Slot ' + i,
          slot: 'slot' + i,
        })),
      }
      await send(build, { op: 'create', plan })
      await send(build + '-1', { op: 'accept', build })
      for (const version of [2, 3]) {
        plan.size = 'Version ' + version
        await send(build + '-d' + version, { op: 'draft', build, plan })
        await send(build + '-' + version, { op: 'accept', build })
      }
    }
    await snapshot()
    await go('build', 'work0', 'bench')
    await document.fonts.ready
  })
  const profile = !!process.env.PP_PROFILE
  const session = await p.context().newCDPSession(p)
  if (profile) {
    await session.send('Profiler.enable')
    await session.send('Profiler.start')
  }
  const data = await p.evaluate(async () => {
    const rows = [],
      frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))
    await frames()
    for (let n = 0; n < 15; n++) {
      const build = S.builds.work0,
        base = S.version
      if (build.pieces.length !== 1024 || build.revisions.length !== 3) throw Error('Unexpected fixture')
      const good = build.pieces.slice(n * 4, n * 4 + 4).map((u) => u.id)
      const receipt = 'verify-' + n
      performance.clearResourceTimings()
      const start = performance.now()
      await check({ kind: 'inspect', good, retry: [] }, key, receipt, base)
      const rendered = performance.now()
      await frames()
      const stop = performance.now()
      const resources = performance.getEntriesByType('resource')
      const read = resources.find((r) => r.name.includes('/api/state'))
      const write = resources.find((r) => r.name.includes('/api/command'))
      const latest = S.builds.work0
      if (
        !read?.encodedBodySize ||
        !write ||
        S.version !== base + 1 ||
        S.history.at(-1).id !== receipt ||
        !good.every((id) =>
          latest.pieces.some((u) => u.id === id && u.mark === 'verified' && u.last === receipt)
        ) ||
        document.querySelector('progress').value !== 4 * (n + 1)
      )
        throw Error('Incomplete inspection')
      rows.push({
        read: read.duration,
        write: write.duration,
        bytes: read.encodedBodySize,
        rendered: rendered - start,
        visible: stop - start,
      })
    }
    return rows.slice(3)
  })
  if (profile) {
    const { profile: recording } = await session.send('Profiler.stop')
    const top = recording.nodes
      .sort((a, b) => b.hitCount - a.hitCount)
      .slice(0, 12)
      .map((r) => [r.callFrame.functionName, r.hitCount])
    console.log(JSON.stringify({ top }))
  }
  const before = await state(p)
  p = await restart()
  await button(p, 'Bench').waitFor()
  const after = await state(p)
  assert.equal(Object.keys(after.builds).length, 13)
  assert.equal(after.builds.work0.pieces.filter((u) => u.mark === 'verified').length, 60)
  assert.deepEqual(before, after)
  console.log(JSON.stringify({ verified: 60, total: 1024, builds: 13, profile, data }))
})
