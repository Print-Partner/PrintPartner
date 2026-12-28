'use strict'
// Use the shipped host with the same client calls as the editor and download dialog.
// Fixture preparation, validation, human review and recovery sit outside the timers.
const { run, state, click, button, assert } = require('./browser.cjs')
const { execFileSync } = require('node:child_process')
run(async (p, { restart }) => {
  await click(p, 'Try the example')
  await button(p, 'Check pieces').waitFor()
  await p.exposeFunction('verifyPack', (data, ids, revision) => {
    execFileSync(
      'python3',
      [
        '-c',
        `
from hashlib import sha256
from io import BytesIO
from zipfile import ZipFile
import json,sys
with ZipFile(BytesIO(sys.stdin.buffer.read())) as z:
 m=json.loads(z.read('manifest.json'))
 assert m['plan']==sys.argv[1]
 assert [u['unit'] for u in m['units']]==json.loads(sys.argv[2])
 assert len(z.infolist())==len(m['units'])+1
 for u in m['units']:
  assert sha256(z.read(u['path'])).hexdigest()==u['sha256']
`,
        revision,
        JSON.stringify(ids),
      ],
      { input: Buffer.from(data, 'base64') }
    )
  })
  const rows = await p.evaluate(async () => {
    stream.close()
    const sample = accept(Object.values(S.builds)[0])
    const build = 'daily'
    const plan = {
      name: 'Rails',
      layers: sample.layers,
      parts: sample.parts.map((a, i) => ({ ...a, quantity: [10, 16, 14, 14, 22, 24][i] })),
    }
    await write({ op: 'create', plan }, build)
    await write({ op: 'accept', build })
    await go('builds')
    observer.disconnect()
    const ids = S.builds[build].pieces.map((u) => u.id)
    if (ids.length !== 100) throw Error('Bad fixture')
    const rows = []
    const now = () => performance.now()
    for (let i = 0; i < 15; i++) {
      const result = {}
      const part = plan.parts[i % plan.parts.length]
      for (const state of ['uncached', 'cached']) {
        const c = document.createElement('canvas')
        c.width = c.height = 96
        c.dataset.hash = part.hash
        c.dataset.color = part.color
        document.querySelector('main').append(c)
        if (state === 'uncached') {
          previews.clear()
          meshCache.clear()
        }
        const t = now()
        await draw(c)
        result[state] = now() - t
        if (new Set(new Uint32Array(c.getContext('2d').getImageData(0, 0, 96, 96).data.buffer)).size < 3)
          throw Error('Empty thumbnail')
        c.remove()
      }
      const original = S.version
      for (const delta of [1, -1]) {
        const next = clone(accept(S.builds[build]))
        next.parts.at(-1).quantity += delta
        const start = now()
        await write({ op: 'draft', build, plan: next })
        const { base, diff } = await api('review', { build, resolve: {} })
        if (
          base !== S.version ||
          diff.added.length !== (delta === 1 ? 1 : 0) ||
          diff.removed.length !== (delta === 1 ? 0 : 1) ||
          diff.unresolved.length
        )
          throw Error('Unexpected impact')
        await write({ op: 'accept', build }, uid(), base)
        const end = now()
        if (delta > 0) result.plan = end - start
        const b = S.builds[build]
        if (
          b.draft ||
          b.pieces.length !== (delta > 0 ? 101 : 100) ||
          !ids.every((id, i) => b.pieces[i].id === id)
        )
          throw Error('Prior copy identity changed')
      }
      if (S.version !== original + 4) throw Error('Wrong version')
      for (const kind of ['stl', 'checklist']) {
        const t = now()
        const response = await api('export/' + build + '/' + kind, { version: S.version, group: 'role' }, true)
        const bytes = await response.arrayBuffer()
        result[kind] = now() - t
        result[kind + 'Bytes'] = bytes.byteLength
        if (kind === 'stl') {
          const url = await new Promise((resolve, reject) => {
            const reader = new FileReader()
            reader.onload = () => resolve(reader.result)
            reader.onerror = () => reject(reader.error)
            reader.readAsDataURL(new Blob([bytes]))
          })
          await window.verifyPack(url.split(',')[1], ids, S.builds[build].revisions.at(-1).id)
        } else {
          const page = new DOMParser().parseFromString(new TextDecoder().decode(bytes), 'text/html')
          const units = [...page.querySelectorAll('label[title]')].map((e) => e.title)
          if (
            units.join() !== ids.join() ||
            page.images.length !== 6 ||
            ![...page.images].every((img) => img.src.startsWith('data:image/png;base64,'))
          )
            throw Error('Incomplete checklist')
        }
      }
      rows.push(result)
    }
    return rows.slice(3)
  })
  const before = await state(p)
  assert.equal(before.builds.daily.revisions.length, 31)
  assert.equal(before.builds.daily.pieces.length, 100)
  p = await restart()
  await button(p, 'Rails').waitFor()
  assert.deepEqual(await state(p), before)
  console.log(JSON.stringify({ copies: 100, parts: 6, rows }))
})
