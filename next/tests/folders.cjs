'use strict'
const { run, state, click, button, shot, assert } = require('./browser.cjs')
const fs = require('node:fs'),
  os = require('node:os'),
  path = require('node:path')
function booklet() {
  let text = '%PDF-1.4\n',
    xref = ['0000000000 65535 f ']
  const objects = [
    '<< /Type /Catalog /Pages 2 0 R >>',
    '<< /Type /Pages /Kids [4 0 R 5 0 R] /Count 2 >>',
    '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
  ]
  for (const i of [6, 7])
    objects.push(
      `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents ${i} 0 R /Resources << /Font << /F1 3 0 R >> >> >>`
    )
  for (const line of ['Select the bracket', 'Fit the bolt']) {
    const data = `BT /F1 12 Tf 20 40 Td (${line}) Tj ET\n`
    objects.push(`<< /Length ${data.length} >>\nstream\n${data}endstream`)
  }
  objects.forEach((value, i) => {
    xref.push(String(text.length).padStart(10, '0') + ' 00000 n ')
    text += `${i + 1} 0 obj\n${value}\nendobj\n`
  })
  return Buffer.from(
    text + `xref\n0 8\n${xref.join('\n')}\ntrailer\n<< /Size 8 /Root 1 0 R >>\nstartxref\n${text.length}\n%%EOF\n`
  )
}
run(async (p, { restart }) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-watched-'))
  const doc = path.join(dir, 'Guide.pdf'),
    note = path.join(dir, 'Notes.md')
  try {
    fs.writeFileSync(doc, booklet())
    const license = path.join(dir, 'LICENSE')
    fs.writeFileSync(license, 'Source rights')
    await click(p, 'Library')
    await click(p, 'Add files')
    await p.locator('dialog [name=name]').fill('Brackets')
    await p.locator('dialog [name=files]').setInputFiles([doc, license])
    await click(p, 'Save source')
    await click(p, 'Read')
    await p.locator('#pdfText').filter({ hasText: 'Select the bracket' }).waitFor()
    await p.locator('dialog select[name=page]').selectOption({ value: '1' })
    await p.locator('#pdfText').filter({ hasText: 'Fit the bolt' }).waitFor()
    await p.getByLabel('Search pages').fill('bracket')
    await p.getByText('Page 1 of 2').waitFor()
    await click(p, 'Close')
    const id = Object.keys((await state(p)).sources)[0]
    fs.writeFileSync(note, 'First revision')
    p = await restart(['--watch', id + '=' + dir])
    await click(p, 'Library')
    await click(p, 'Check folder')
    await p.getByText('Notes.md', { exact: true }).waitFor()
    await shot(p, 'folder')
    fs.writeFileSync(note, 'Updated instructions')
    await click(p, 'Save revision')
    await p.getByText('The folder changed. Inspect it again.').waitFor()
    assert.equal((await state(p)).sources[id].versions.length, 1)
    await click(p, 'Cancel')
    await click(p, 'Check folder')
    await click(p, 'Save revision')
    await p.getByText(/Saved a new revision/).waitFor()
    const revisions = (await state(p)).sources[id].versions
    assert.deepEqual(
      revisions.map((r) => r.files.length),
      [2, 3]
    )
    assert.equal(revisions[0].files[0].hash, revisions[1].files[0].hash)
    const local = await p.request.get(new URL('/api/folders', p.url()).href)
    assert.ok(!(await local.text()).includes(dir))
    fs.symlinkSync(doc, path.join(dir, 'link.pdf'))
    assert.equal((await p.request.get(new URL('/api/folders/' + id, p.url()).href)).status(), 400)
    p = await restart()
    await click(p, 'Library')
    await click(p, 'Open Brackets')
    await p.locator('dialog .entry').filter({ hasText: 'Notes.md' }).getByRole('button', { name: 'Read' }).click()
    await p.getByText('Updated instructions', { exact: true }).waitFor()
    assert.equal(await button(p, 'Check folder').count(), 0)
    console.log(
      'PASS PDF order and search, watched additions, change after review, link refusal, independent revisions after restart'
    )
  } finally {
    fs.rmSync(dir, { recursive: true, force: true })
  }
})
