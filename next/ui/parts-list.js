actions.compareSheet = () => planModal((plan) => compareSheet(key, plan, S.version))

function compareSheet(build, plan, version, previous = '') {
  modal(
    'Compare parts with a sheet',
    `<p>Copy cells from Google Sheets or choose a CSV or TSV file. Include a filename or path, a quantity and optionally a role.</p>
    ${area('cells', 'Paste rows', previous, 'rows="5" autofocus placeholder="Part&#9;Quantity&#9;Color&#10;Frame/clip.stl&#9;4&#9;Primary"')}
    ${field('sheet', 'Or choose a file', '', 'file', 'accept=".csv,.tsv,text/csv,text/tab-separated-values"')}
    <p class="small">Use Body or Primary, Accent or Alternate. Leave the role blank to keep it. Include the folder for repeated filenames. Only parts already in this plan can change.</p>`,
    'Compare parts',
    async ({ cells, sheet }, form) => {
      if (sheet.name && cells.trim()) throw Error('Choose a file or paste rows. Clear one to continue.')
      const input = sheet.name ? sheet : new Blob([cells])
      if (!input.size || (!sheet.name && !cells.trim())) throw Error('Choose a file or paste the parts list.')
      if (input.size > 1048576) throw Error('Use a parts list up to 1 MiB.')
      const result = await api('parts-list/' + build, input)
      if (!form.isConnected) return
      if (result.base !== version || build !== key)
        throw Object.assign(Error('The plan changed. Review the saved copy first.'), { status: 409 })
      const text = await input.text()
      if (form.isConnected) reviewSheet(build, plan, result, text)
    }
  )
}

function reviewSheet(build, plan, { base, matched, skipped, changes }, text) {
  const parts = new Map(plan.parts.map((part) => [part.key, part]))
  const choices = changes.map(({ part, rows, quantity, role }, i) => {
    const old = parts.get(part)
    const next = { quantity, role: role ?? old.role, color: old.color }
    const details = []
    if (old.quantity !== quantity) details.push(`Copies <strong>${old.quantity} → ${quantity}</strong>`)
    if (next.role !== old.role) {
      if (
        !old.spool &&
        ['Body', 'Accent'].includes(old.role) &&
        old.color.toLowerCase() === roleColor(old.role)
      )
        next.color = roleColor(next.role)
      const style = (p) => `<i class="dot" style="background:${p.color}"></i>${esc(p.role || 'No role')}`
      details.push(`${style(old)} → ${style(next)}`)
      if (old.color === next.color)
        details.push(old.spool ? 'Keep assigned spool and color' : 'Keep current color')
    }
    const repeated = rows.length > 1
    const label = repeated ? `Rows ${rows.join(', ')} · Combined count` : 'Row ' + rows[0]
    const html = `<label class="entry tick"><input type="checkbox" name="change" value="${i}" ${repeated ? '' : 'checked'}>
      <span class="grow"><small class="${repeated ? 'warn' : ''}">${esc(label)}</small><br>
      <strong>${esc(old.path)}</strong><br>${details.join(' · ')}</span></label>`
    return { old, next, html }
  })
  const issues = skipped.length
    ? `<details open><summary class="warn">${plural(skipped.length, 'row')} skipped</summary>${skipped.map((s) => `<p class="text">${esc(s)}</p>`).join('')}</details>`
    : ''
  modal(
    'Review sheet changes',
    `<div class="strip row sheetSummary"><div class="grow"><strong>${matched} of ${plural(plan.parts.length, 'part')} matched</strong>
    <p>${choices.length ? plural(choices.length, 'change') + ' available' : 'No changes to apply'}</p></div>
    <button type="button" class="link" id="editSheet">Edit rows</button></div>
    ${changes.some((c) => c.rows.length > 1) ? '<p>Repeated rows are added together. Select a combined count only if you need all those copies.</p>' : ''}
    <div class="scroll">${issues}${choices.map((c) => c.html).join('')}</div>
    <p id="sheetTotal" role="status"></p>`,
    choices.length ? 'Apply selected' : '',
    (_, form) => {
      const selected = new Map(
        new FormData(form).getAll('change').map((i) => {
          const { old, next } = choices[i]
          return [old.key, next]
        })
      )
      if (!selected.size) throw Error('Select a change to apply.')
      const parts = plan.parts.map((part) => ({ ...part, ...selected.get(part.key) }))
      return commit({ op: 'draft', build, plan: { ...plan, parts } }, null, base)
    },
    true
  )
  $('#editSheet').onclick = () => compareSheet(build, plan, base, text)
  const total = counts(plan)
  const update = () => {
    const selected = $$('dialog [name=change]:checked')
    const after = selected.reduce((count, { value }) => {
      const { old, next } = choices[value]
      return count - old.quantity + next.quantity
    }, total)
    $('#sheetTotal').textContent = choices.length
      ? `${selected.length} selected · ${total} → ${after} copies in the draft.`
      : 'The plan is unchanged.'
  }
  $('dialog form').onchange = update
  update()
}
