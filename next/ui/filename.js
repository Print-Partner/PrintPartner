const miloRules = [
  { suffix: '-A', group: 'Aesthetic' },
  { suffix: '-SS', group: 'Semi-structural' },
  { suffix: '-S', group: 'Structural' },
]
actions.filenameGroups = async (k) => {
  const b = S.builds[k],
    plan = accept(b)
  const scope = $('dialog [name=scope]')
  const selection = view === 'build' && key === k && tab === 'bench' ? local.bench.ids : []
  const copies = exportScope(b, selection, scope.value)
  const parts = new Map(plan.parts.map((p) => [p.key, p]))
  let base = S.version,
    token = 0,
    timer
  const def = clone(b.filename_groups || { name: 'Milo', rules: miloRules, exceptions: {} })
  const roles = [...new Set(plan.parts.map((p) => p.role))]
  const edit = (id, label, style = 'outline') =>
    `<button type="button" data-edit="${id}" class="${style}">${label}</button>`
  modal(
    'Group by filename',
    `<p>${esc(plan.name)} · ${esc(scope.selectedOptions[0].textContent)}. Match the ending before .stl, ignoring case. Unsaved rules apply to this download.</p>
    <div class="row"><div class="grow">${field('groupName', 'Grouping name', def.name, 'text', 'required maxlength="64"')}</div>${edit('milo', 'Use Milo rules')}</div>
    <div class="flow ruleEditor"><div class="ruleRow small"><strong>Suffix</strong><strong>Group</strong></div><div id="rules" class="flow"></div></div>
    <div class="row">${edit('add', 'Add rule', 'link')}<span class="grow"></span><span id="groupSaved" class="small" role="status">${b.filename_groups ? 'Saved' : 'Unsaved'}</span>${editable(b) ? edit('save', 'Save groups') + (b.filename_groups ? edit('clear', 'Clear saved', 'danger') : '') : ''}</div>
    <div class="fields">
    ${select('order', 'Folder order', [
      ['role_first', 'Color role / group'],
      ['group_first', 'Group / color role'],
    ])}
    ${select('role', 'Color role', [['', 'All roles'], ...roles])}
    ${select('bucket', 'Export group', [])}</div>
    <div class="row"><h3 class="grow">Preview and exceptions</h3><p id="groupCount" role="status"></p></div>
    <div id="groupMatches" class="scroll"></div>`,
    'Download sorted STLs',
    async () => {
      await exportFile(k, 'stl', payload())
      closeModal()
      notice('Sorted STL pack prepared.')
    },
    true
  )
  const form = $('dialog form'),
    rules = $('#rules'),
    matches = $('#groupMatches'),
    groups = $('dialog [name=bucket]'),
    count = $('#groupCount'),
    submitButton = $('dialog button[type=submit]'),
    saved = $('#groupSaved')
  function renderRules() {
    rules.innerHTML = def.rules
      .map(
        ({ suffix, group }, i) => `<div class="ruleRow">
      ${field('suffix', '', suffix, 'text', `aria-label="Suffix ${i + 1}" required maxlength="64"`) + field('folder', '', group, 'text', `aria-label="Group ${i + 1}" required maxlength="48"`)}
      <button type="button" data-edit="remove-${i}" class="link" aria-label="Remove rule ${i + 1}">Remove</button></div>`
      )
      .join('')
  }
  function payload() {
    const d = formValues(form)
    return {
      version: base,
      ...copies,
      filename: { definition: def, order: d.order, role: d.role || null, group: d.bucket || null },
    }
  }
  let activeGroup = ''
  async function refresh(seq) {
    const choices = [...new Set([...def.rules.map((r) => r.group).filter(Boolean), 'Unassigned'])]
    groups.innerHTML = opts([['', 'All groups'], ...choices], activeGroup)
    const result = await api('export-preview/' + k, payload())
    if (!form.isConnected || seq !== token) return
    count.textContent =
      plural(result.total, 'copy', 'copies') +
      ' ready' +
      (result.conflicts ? ' · ' + plural(result.conflicts, 'conflict') + ' to resolve' : '')
    count.className = result.conflicts ? 'warn' : ''
    const focus = document.activeElement.dataset.override
    matches.innerHTML = result.rows
      .map((row) => {
        const p = parts.get(row.part)
        const explanation = row.folder
          ? esc(row.folder + '/')
          : badge('Conflict · ' + row.matches.join(', '), 'warn')
        return `<div class="entry row"><div class="grow"><strong>${esc(p.path)}</strong><p class="small">${plural(row.copies, 'copy', 'copies')} · ${explanation} ${row.included ? '' : '· Filtered out'}</p></div>
      ${select('exception', 'Exception', [['', 'Use rules'], ...choices], def.exceptions[p.key], `data-override="${p.key}" aria-label="Exception for ${esc(p.path)}"`)}</div>`
      })
      .join('')
    if (focus)
      matches.querySelector('[data-override="' + CSS.escape(focus) + '"]')?.focus({ preventScroll: true })
    submitButton.disabled = offline || !result.total || result.conflicts > 0
  }
  function preview(delay = 0) {
    const seq = ++token
    clearTimeout(timer)
    submitButton.disabled = true
    count.textContent = 'Checking filenames…'
    timer = setTimeout(
      () =>
        refresh(seq).catch((e) => {
          if (!form.isConnected || seq !== token) return
          count.className = 'warn'
          count.textContent = e.message
          matches.replaceChildren()
        }),
      delay
    )
  }
  form.oninput = (e) => {
    if (e.target.dataset.override) {
      const id = e.target.dataset.override
      if (e.target.value) def.exceptions[id] = e.target.value
      else delete def.exceptions[id]
    } else if (rules.contains(e.target)) {
      const index = Array.from(rules.children).indexOf(e.target.closest('.ruleRow'))
      const old = def.rules[index].group
      if (e.target.name === 'folder' && !def.rules.some((r, i) => i !== index && r.group === old)) {
        const next = e.target.value
        for (const [id, group] of entries(def.exceptions)) if (group === old) def.exceptions[id] = next
        if (activeGroup === old && (old || e.target.dataset.filtered === 'yes')) {
          activeGroup = next
          e.target.dataset.filtered = next ? 'no' : 'yes'
        }
      }
      def.rules = Array.from(rules.children, (row) => ({
        suffix: row.querySelector('[name=suffix]').value,
        group: row.querySelector('[name=folder]').value,
      }))
    } else if (e.target.name === 'groupName') def.name = e.target.value
    else if (e.target === groups) activeGroup = groups.value
    if (!['role', 'order', 'bucket'].includes(e.target.name)) saved.textContent = 'Unsaved'
    preview(e.target.tagName === 'INPUT' ? 220 : 0)
  }
  form.onclick = (e) => {
    const op = e.target.dataset.edit
    if (!op) return
    act(e.target, async () => {
      if (op === 'save') {
        const data = clone(def)
        await write({ op: 'filename_groups', build: k, definition: data }, uid(), base)
        base = S.version
        if (!form.isConnected) return
        saved.textContent = JSON.stringify(data) === JSON.stringify(def) ? 'Saved' : 'Unsaved'
        preview()
        return
      }
      if (op === 'clear') {
        ask(
          'Clear saved groups?',
          'Remove the saved rules and exceptions from this build. Existing downloads stay unchanged.',
          'Clear groups',
          () => commit({ op: 'filename_groups', build: k, definition: null }, undefined, base)
        )
        return
      }
      if (op === 'milo') {
        def.rules = clone(miloRules)
        def.exceptions = {}
        activeGroup = ''
        def.name = 'Milo'
        form.elements.groupName.value = def.name
      } else if (op === 'add') def.rules.push({ suffix: '', group: '' })
      else if (op.startsWith('remove-')) {
        const [removed] = def.rules.splice(+op.slice(7), 1)
        if (!def.rules.some((r) => r.group === removed.group)) {
          if (activeGroup === removed.group) activeGroup = ''
          for (const [id, group] of entries(def.exceptions))
            if (group === removed.group) delete def.exceptions[id]
        }
      }
      saved.textContent = 'Unsaved'
      renderRules()
      if (op === 'add') rules.lastElementChild.querySelector('input').focus()
      preview()
    })
  }
  renderRules()
  preview()
}
