const needRules = [
  ['pick_one', 'Choose exactly one slot'],
  ['pick_any', 'Choose at least one slot'],
  ['pick_n', 'Choose a fixed number of slots'],
  ['copies', 'Make a fixed number of copies'],
]
function requirementPanel(p) {
  return block(
    'Brief coverage',
    p.requirements
      .map(
        (n, i) =>
          `<div class="entry row"><div class="grow"><strong>${esc(n.name)}</strong><p>${esc(n.group)} · ${esc(needRules.find((r) => r[0] === n.rule.kind)[1])} ${n.rule.count || ''}</p><p class="small">${n.slots.map(esc).join(' · ')}</p></div>${tool('need ' + i, 'Edit ' + n.name, 'pen') + tool('forgetNeed ' + i, 'Remove ' + n.name, 'x')}</div>`
      )
      .join('') || '<p>Check that the parts cover the brief. Group alternative slots or set a total quantity.</p>',
    btn('need new', 'Add requirement', 'outline', 'plus') +
      (p.requirements.length ? btn('audit', 'Check coverage', 'link') : '')
  )
}
function coverageRows(p, rows, edit) {
  if (!rows.length) return ''
  const byKey = new Map(p.parts.map((a) => [a.key, a.name]))
  const groups = Map.groupBy(rows, (r) => r.group)
  return [...groups]
    .map(
      ([group, items]) =>
        `<h3>${esc(group)}</h3>${items
          .map((r) => {
            const i = p.requirements.findIndex((n) => n.name === r.name),
              rule = p.requirements[i].rule.kind
            const count =
              rule === 'pick_any'
                ? r.actual + ' selected · at least one required'
                : r.actual + ' of ' + r.target + (rule === 'copies' ? ' copies' : ' slots')
            return `<article class="entry"><div class="row"><strong class="grow">${esc(r.name)}</strong>${badge(r.met ? 'Covered' : r.exception ? 'Exception recorded' : 'Needs a decision', r.met ? 'ok' : 'warn')}</div>
      <p>${count} · ${r.matches.map((k) => esc(byKey.get(k))).join(', ') || 'No matching parts'}</p>
      ${r.exception ? '<p class="text">' + esc(r.exception) + '</p>' : ''}
      ${!r.met && edit ? btn('exception ' + i + ' ' + (r.exception ? 'reopen' : 'record'), r.exception ? 'Reopen decision' : 'Record exception', 'link') + btn('need ' + i, 'Edit requirement', 'link') : ''}</article>`
          })
          .join('')}`
    )
    .join('')
}
actions.need = (i) =>
  planModal((p) => {
    const chosen = p.requirements[i],
      slots = [...new Set(p.parts.map((a) => a.slot))]
    const missing = (chosen?.slots || []).filter((s) => !slots.includes(s))
    modal(
      chosen ? 'Edit requirement' : 'Add requirement',
      field('label', 'Requirement', chosen?.name, 'text', 'required maxlength="120"') +
        field('group', 'Group', chosen?.group || 'Build brief', 'text', 'required maxlength="80"') +
        select('kind', 'Rule', needRules, chosen?.rule.kind) +
        field('count', 'Required number', chosen?.rule.count || 1, 'number', 'min="1" max="50000" required') +
        '<p>Count selections by slot. A slot is the name that stays with a part when you change its source.</p>' +
        '<div class="scroll">' +
        slots.map((s, j) => tick('slot', s, chosen?.slots.includes(s), `value="${j}"`)).join('') +
        '</div>' +
        area('missing', 'Other slots, one per line', missing.join('\n')),
      'Save requirement',
      (d, f) =>
        changePlan((p) => {
          const rule = { kind: d.kind }
          if (['pick_n', 'copies'].includes(d.kind)) rule.count = +d.count
          const names = new FormData(f)
            .getAll('slot')
            .map((i) => slots[i])
            .concat(
              d.missing
                .split('\n')
                .map((x) => x.trim())
                .filter(Boolean)
            )
          const item = { name: d.label, group: d.group, slots: names, rule }
          if (i === 'new') p.requirements.push(item)
          else p.requirements[i] = item
        })
    )
    const kind = $('dialog [name=kind]'),
      count = $('dialog [name=count]')
    kind.onchange = () => {
      count.disabled = count.closest('label').hidden = !['copies', 'pick_n'].includes(kind.value)
    }
    kind.onchange()
  })
actions.forgetNeed = (i) =>
  ask('Remove requirement?', 'Earlier accepted revisions keep this requirement.', 'Remove requirement', () =>
    changePlan((p) => p.requirements.splice(i, 1))
  )
actions.audit = async () => {
  await flushDraft()
  const plan = working(S.builds[key])
  const { diff, base } = await api('review', { build: key, plan })
  if (base !== S.version) throw Error('The draft changed. Review the saved copy.')
  modal(
    'Brief coverage',
    coverageRows(plan, diff.coverage, editable(S.builds[key])) || '<p>Add requirements in Plan.</p>'
  )
}
actions.exception = (i, mode) => {
  const n = working(S.builds[key]).requirements[i],
    base = S.version
  const store = (reason) => commit({ op: 'resolve_need', build: key, name: n.name, reason }, actions.audit, base)
  if (mode === 'reopen') return store(null)
  modal(
    'Record exception',
    `<p>${esc(n.name)} · ${esc(n.slots.join(', '))}</p><p>Changing a selected part reopens the decision.</p>` +
      field('reason', 'Why can this build proceed?', '', 'text', 'required maxlength="480"'),
    'Record reason',
    (d) => store(d.reason)
  )
}
function checklist(b) {
  return block(
    'Workshop checklist',
    b.checklist
      .map(
        (
          t
        ) => `<div class="entry row">${badge(t.done ? 'Done' : 'Open', t.done ? 'ok' : '')}<span class="grow">${esc(t.label)}</span>
      ${editable(b) ? btn('setTask ' + t.id + ' ' + (t.done ? 'open' : 'done'), t.done ? 'Reopen' : 'Complete') + tool('setTask ' + t.id + ' delete', 'Remove ' + t.label, 'x') : ''}</div>`
      )
      .join('') ||
      '<p>Record test fits, wiring checks and other work here. Checking an item leaves printed and fitted counts unchanged.</p>',
    editable(b) ? btn('addTasks', 'Add tasks', 'outline', 'plus') : ''
  )
}
actions.addTasks = () =>
  modal('Workshop checklist', area('items', 'One task per line', '', 'required'), 'Add to checklist', (d) =>
    commit({
      op: 'add_tasks',
      build: key,
      items: d.items
        .split('\n')
        .map((v) => v.trim())
        .filter(Boolean),
    })
  )
actions.setTask = (task, choice) => {
  const change = (done) => commit({ op: 'set_task', build: key, task, done })
  return choice === 'delete'
    ? ask(
        'Remove this task?',
        'This removes it from this checklist. The action stays in History.',
        'Remove task',
        () => change(null)
      )
    : change(choice === 'done')
}
