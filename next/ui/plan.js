const layerFiles = (l) => S.sources[l.source].versions.find((v) => v.id === l.version).files
const modelName = (f) =>
  f.path
    .split('/')
    .at(-1)
    .replace(/\.stl$/i, '')
    .replace(/[_-]+/g, ' ')
    .trim() || 'Model'
const slotName = (f) => modelName(f).slice(0, 160)
const inside = (l, f) => !l.exclude?.some((x) => f.path === x || f.path.startsWith(x + '/'))
const roleColor = (role) => (role === 'Accent' ? '#e75427' : '#465778')
const copySuffix = (file) => modelName(file).match(/\bx(\d{1,3})(?: (\d+(?:\.\d+)?mm))?$/i)
function addPart(l, f) {
  const name = slotName(f)
  const quantity = Number(copySuffix(f)?.[1]) || 1
  const role = /^\[a\]/i.test(name) ? 'Accent' : 'Body'
  return {
    key: uid(),
    name,
    slot: name.toLowerCase(),
    source: l.source,
    path: f.path,
    hash: f.hash,
    quantity,
    role,
    color: roleColor(role),
    material: '',
    orientation: 0,
  }
}
function addLayer(p, source, role, all = true, root = '') {
  const v = S.sources[source].versions.at(-1)
  const l = { source, version: v.id, role: role || (p.layers.length ? 'layer' : 'base'), exclude: [] }
  p.layers.push(l)
  if (all && l.role !== 'reference') {
    const files = v.files.filter((f) => f.dimensions && f.path.startsWith(root))
    if (files.length + p.parts.length > 2048)
      throw Error('Choose a smaller folder or add an empty layer and select specific files.')
    p.parts.push(...files.map((f) => addPart(l, f)))
  }
}
const counts = (p) => p.parts.reduce((n, x) => n + x.quantity, 0)
function partCard(p, i, conflict = false) {
  const hint = copySuffix(p)
  const verify = hint?.[2] && Number(hint[1]) === p.quantity
    ? `<p class="small">Check x${hint[1]} for the ${hint[2]} variant against your kit list.</p>`
    : ''
  return `<article class="partrow ${conflict ? 'conflict' : ''}">${model(p)}<div class="grow"><strong>${esc(p.name)}</strong><p class="small">${esc(S.sources[p.source].name)} / ${esc(p.path)}</p><p class="small"><i class="dot" style="background:${p.color}"></i> ${esc([p.role, p.material, S.stock.spools[p.spool]?.label].filter(Boolean).join(' · '))}</p>${verify}</div>
  ${conflict ? btn('keep ' + i, 'Keep this', 'primary') : ''}${field('quantity-' + i, 'Copies', p.quantity, 'number', `min="1" max="10000" required data-qty="${i}" aria-label="${esc(p.name)} quantity"`)}${tool('part ' + i, 'Edit ' + p.name, 'pen')}${tool('dropPart ' + i, 'Exclude ' + p.name, 'x')}</article>`
}
function planRows(p, q = '') {
  const tally = new Map()
  for (const x of p.parts)
    tally.set(x.slot.toLowerCase().trim(), 1 + (tally.get(x.slot.toLowerCase().trim()) || 0))
  const list = p.parts
    .map((x, i) => [x, i, tally.get(x.slot.toLowerCase().trim()) > 1])
    .filter(([x]) => [x.name, x.path, x.role, x.material].join(' ').toLowerCase().includes(q.toLowerCase()))
    .sort((a, b) => Number(b[2]) - Number(a[2]))
  const page = Math.min(Math.max(0, Math.ceil(list.length / 60) - 1), local.planPage || 0)
  return (
    (list.some((x) => x[2])
      ? '<p class="strip warn">These files share a slot. Keep one or edit a part to give it a separate slot.</p>'
      : '') +
    (list
      .slice(page * 60, page * 60 + 60)
      .map((row) => partCard(...row))
      .join('') || empty('Add a source or choose parts in a layer.')) +
    (list.length > 60
      ? `<div class="row">${page ? btn('planPage ' + (page - 1), 'Previous') : ''} Page ${page + 1} of ${Math.ceil(list.length / 60)} ${list.length > (page + 1) * 60 ? btn('planPage ' + (page + 1), 'Next') : ''}</div>`
      : '')
  )
}
function optionsText(p) {
  return entries(p.options)
    .map(([k, v]) => k + ' = ' + v)
    .join('\n')
}
function planLayers(p) {
  return (
    p.layers
      .map((l, i) => {
        const s = S.sources[l.source],
          n = s.versions.findIndex((v) => v.id === l.version) + 1
        return `<article class="entry"><div class="row"><div class="grow"><strong>${esc(s.name)}</strong><p class="small">${nice(l.role)} · v${n} · ${p.parts.filter((x) => x.source === l.source).length} selected</p></div>${tool('layer ' + i, 'Choose files in ' + s.name, 'list')}${tool('dropLayer ' + i, 'Remove ' + s.name, 'x')}</div>${n < s.versions.length ? btn('updateLayer ' + i, 'Compare v' + s.versions.length, 'link', 'turn') : ''}</article>`
      })
      .join('') || '<p>Attach a base source. Add variants and modifications as layers.</p>'
  )
}
const draftable = () => editable(S.builds[key])
sections.plan = (b, p) => {
  const edit = editable(b),
    pending = local.entered?.k === key
  return `<div class="row strip"><div class="grow"><strong>${b.draft ? 'Draft plan' : 'Accepted revision ' + b.revisions.length}</strong> <span id="saveState">${b.draft ? 'Saved' : 'Editing starts a separate draft'}</span></div>${b.draft && accept(b) && edit ? btn('discard', 'Discard draft', 'plain') : ''}${edit ? btn('review', 'Review plan', 'primary', 'arrow') : ''}</div>
  ${pending ? `<div class="strip row"><span class="grow">Your unsaved name is ${esc(local.entered.data.name)}. ${S.settings.orders && local.entered.orders ? esc(orderLine(local.entered.data)) : ''}</span>${btn('recoverHeader', 'Use my entries') + btn('dismissHeader', 'Dismiss', 'plain')}</div>` : ''}
  <form id="editor"><fieldset class="split plan" ${!edit ? 'disabled' : ''}>
  <div class="flow">
    ${block(
      'Build details',
      headerFields(p) +
        `<div class="fields">${field('kit', 'Kit', p.kit) + field('size', 'Frame size', p.size) + field('variant', 'Variant', p.variant)}</div>
    <details ${!p.parts.length ? 'open' : ''}><summary>Brief and choices</summary><div class="flow">${S.settings.orders ? area('request', 'Customer request', p.order.request) + tick('hold', 'On hold', p.order.hold) : ''}${area('brief', 'Private build brief', p.brief) + area('pending', 'Decide later, one per line', p.pending.join('\n')) + area('options', 'Options, one name = value per line', optionsText(p))}</div></details>`
    )}
    ${block('Parts', `<div class="row">${field('filter', 'Filter parts', local.planFilter || '', 'search')}${p.parts.length ? btn('compareSheet', 'Compare sheet', 'outline', 'list') : ''}${btn('bulkParts', 'Edit group', 'outline', 'sliders')}</div><div id="parts">${planRows(p, local.planFilter)}</div>`, badge(plural(p.parts.length, 'part') + ' · ' + plural(counts(p), 'piece')))}
  </div>
  <div class="flow">${block('Source layers', planLayers(p) + `<div class="row">${btn('addSource', 'From Library', 'outline', 'shelves')}${btn('upload', 'Add files', 'outline', 'plus')}</div>`)}
  ${requirementPanel(p)}
  ${block('Kit presets', `<p>Reuse the settings you choose. Your notes and progress stay here.</p><div class="row">${btn('preset', 'Save preset', 'outline', 'disk')}${values(S.presets).length ? btn('choosePreset', 'Use preset') : ''}</div>`)}
  ${block(
    'Hardware',
    entries(p.hardware)
      .map(([k, r]) => `<p>${esc(S.stock.items[k].name)} × ${r.required} · ${r.expected} expected in kit</p>`)
      .join('') +
      '<div class="row">' +
      btn('requirements', 'Edit requirements') +
      btn('bom', 'Import BOM') +
      '</div>'
  )}
  ${block('Source notes', btn('fromManifest', 'Read kit manifest') + btn('documents', 'Open documents', 'link', 'file'))}
  </div></fieldset></form>`
}
let saving = null,
  debounce
function readPlan() {
  const f = $('#editor')
  if (!f) throw Error('Reopen Plan before editing.')
  const d = formValues(f),
    p = clone(local.edits?.plan || working(S.builds[key]))
  Object.assign(p, identity(d, p), {
    kit: d.kit,
    size: d.size,
    variant: d.variant,
    brief: d.brief,
    pending: d.pending
      .split('\n')
      .map((v) => v.trim())
      .filter(Boolean),
  })
  if (S.settings.orders) {
    p.order.request = d.request
    p.order.hold = !!d.hold
  }
  const options = []
  for (const line of d.options.split('\n').filter((s) => s.trim())) {
    const i = line.indexOf('=')
    if (i < 1 || !line.slice(0, i).trim()) throw Error('Write each option as name = value.')
    options.push([line.slice(0, i).trim(), line.slice(i + 1).trim()])
  }
  p.options = Object.fromEntries(options)
  for (const n of $$('[data-qty]')) p.parts[+n.dataset.qty].quantity = Number(n.value)
  return p
}
function saveStatus(text) {
  if ($('#saveState')) $('#saveState').textContent = text
  if ($('#saved')) $('#saved').textContent = text
}
function bindPlan() {
  const f = $('#editor')
  f.oninput = (e) => {
    if (e.target.name === 'filter') {
      local.planFilter = e.target.value
      local.planPage = 0
      showParts()
      return
    }
    clearTimeout(debounce)
    local.edits = { k: key, base: local.edits?.base ?? S.version, plan: local.edits?.plan }
    saveStatus('Unsaved')
    try {
      local.edits.plan = readPlan()
    } catch (err) {
      local.edits.invalid = err
      return
    }
    debounce = setTimeout(() => flushDraft().catch(fail), 420)
  }
}
function showParts() {
  $('#parts').innerHTML = planRows(local.edits?.plan || working(S.builds[key]), local.planFilter)
  paint($('#parts'))
}
async function flushDraft() {
  clearTimeout(debounce)
  if (saving) await saving
  while (local.edits) {
    const entry = local.edits
    if (entry.invalid) throw entry.invalid
    saveStatus('Saving…')
    try {
      saving = write({ op: 'draft', build: entry.k, plan: entry.plan }, uid(), entry.base)
      await saving
      if (local.edits === entry) local.edits = null
      else if (local.edits?.k === entry.k) local.edits.base = entry.base + 1
      saveStatus('Draft saved')
    } catch (e) {
      saveStatus('Unsaved')
      throw e
    } finally {
      saving = null
    }
  }
}
async function changePlan(fn) {
  await flushDraft()
  const p = clone(working(S.builds[key]))
  fn(p)
  await commit({ op: 'draft', build: key, plan: p })
}
async function planModal(fn) {
  await flushDraft()
  fn(working(S.builds[key]))
}
function editPart(i) {
  return planModal((p) => {
    const a = p.parts[i]
    const sources = p.layers.flatMap((l) =>
      layerFiles(l)
        .filter((f) => f.dimensions && inside(l, f))
        .map((f) => ({ f, l }))
    )
    const selected = sources.findIndex(({ f, l }) => l.source === a.source && f.path === a.path)
    const separate =
      a.path.length <= 512 &&
      p.parts.some((x) => x !== a && x.slot.trim().toLowerCase() === a.slot.trim().toLowerCase()) &&
      !p.parts.some((x) => x.slot.trim().toLowerCase() === a.path.trim().toLowerCase())
    modal(
      'Edit part',
      `<div class="fields">${field('name', 'Part name', a.name, 'text', 'required') + field('slot', 'Slot', a.slot, 'text', 'required')}</div>
      ${separate ? '<button type="button" id="splitSlot" class="link">Use file path as a separate slot</button>' : ''}${select(
        'file',
        'Model',
        sources.map(({ f, l }, i) => [i, S.sources[l.source].name + ' / ' + f.path]),
        selected
      )}
    <div class="fields">${field('quantity', 'Copies', a.quantity, 'number', 'min="1" required') + field('role', 'Role', a.role) + select('orientation', 'Rotation', [0, 90, 180, 270], a.orientation)}</div>
    <div class="fields">${field('color', 'Color', a.color, 'color') + field('material', 'Material', a.material)}</div>
    ${select('spool', 'Physical spool', [['', 'Any matching spool'], ...entries(S.stock.spools).map(([k, s]) => [k, s.label + ' · ' + s.material + ' ' + s.color])], a.spool)}
    <div class="fields">${field('grams', 'Grams per copy', a.grams, 'number', 'min="0" step="any"') + field('minutes', 'Minutes per copy', a.minutes, 'number', 'min="0"')}</div>`,
      'Save part',
      (d) =>
        changePlan((p) => {
          const { f, l } = sources[+d.file],
            s = S.stock.spools[d.spool]
          Object.assign(p.parts[i], {
            name: d.name,
            slot: d.slot,
            path: f.path,
            source: l.source,
            hash: f.hash,
            quantity: +d.quantity,
            role: d.role,
            orientation: +d.orientation,
            color: s?.color || d.color,
            material: s?.material || d.material,
            spool: d.spool || null,
            grams: d.grams === '' ? null : +d.grams,
            minutes: d.minutes === '' ? null : +d.minutes,
          })
        })
    )
    if (separate)
      $('#splitSlot').onclick = () => {
        const slot = $('dialog [name=slot]')
        slot.value = sources[+$('dialog [name=file]').value].f.path
        slot.focus()
      }
  })
}

function chooseLayer(i) {
  return planModal((p) => {
    const l = p.layers[i],
      files = layerFiles(l).filter((f) => f.dimensions)
    const chosen = new Set(p.parts.filter((x) => x.source === l.source).map((x) => x.path))
    modal(
      'Choose files',
      select('role', 'Layer role', ['base', 'layer', 'variant', 'reference'], l.role) +
        area('exclude', 'Exclude folders or files, one path per line', l.exclude.join('\n')) +
        field('q', 'Filter paths', '', 'search') +
        `<div class="row">${btn('chooseFiles yes', 'Select visible')}${btn('chooseFiles no', 'Clear visible')}</div>
      <div class="scroll" id="files">${files.map((f, j) => tick('file', f.path, chosen.has(f.path), `value="${j}"`)).join('')}</div>`,
      'Apply to draft',
      (_, f) =>
        changePlan((p) => {
          const layer = p.layers[i]
          layer.role = _.role
          layer.exclude = _.exclude
            .split('\n')
            .map((s) => s.trim())
            .filter(Boolean)
          const picks = new FormData(f)
            .getAll('file')
            .map((j) => files[j])
            .filter((f) => inside(layer, f))
          const selected = new Set(picks.map((f) => f.path))
          p.parts = p.parts.filter((x) => x.source !== layer.source || selected.has(x.path))
          for (const f of picks) if (!chosen.has(f.path)) p.parts.push(addPart(layer, f))
        })
    )
    const input = $('dialog [name=q]')
    input.oninput = () =>
      $$('#files label').forEach(
        (n) => (n.hidden = !n.textContent.toLowerCase().includes(input.value.toLowerCase()))
      )
  })
}
function compareLayer(i) {
  return planModal((p) => {
    const l = p.layers[i],
      v = S.sources[l.source].versions.at(-1)
    const files = v.files.filter((f) => f.dimensions && inside(l, f))
    const changed = p.parts.filter(
      (a) => a.source === l.source && !files.some((f) => f.path === a.path && f.hash === a.hash)
    )
    const form = changed
      .map((a) => {
        const options = files
          .map((f, j) => [
            j,
            f.path,
            f.path === a.path
              ? 3
              : f.hash === a.hash
                ? 2
                : slotName(f).toLowerCase() === a.name.toLowerCase()
                  ? 1
                  : 0,
          ])
          .sort((x, y) => y[2] - x[2])
        const suggested = options[0]?.[2] ? options[0][1] : 'No matching file'
        return `<div class="entry"><strong>${esc(a.path)}</strong><p>Suggested replacement · ${esc(suggested)}</p>${select(a.key, 'Decision', [['', 'Review required'], ['drop', 'Remove from plan'], ...options], '', 'required')}</div>`
      })
      .join('')
    modal(
      'Review source update',
      `<p>${changed.length} selected files changed or disappeared. Unchanged choices stay selected. Add new files from the layer separately.</p>${form}`,
      'Use this revision',
      (d) =>
        changePlan((p) => {
          p.layers[i].version = v.id
          for (const old of changed) {
            const target = p.parts.find((x) => x.key === old.key)
            if (d[old.key] === 'drop') p.parts = p.parts.filter((x) => x !== target)
            else {
              const f = files[+d[old.key]]
              target.path = f.path
              target.hash = f.hash
            }
          }
        }),
      true
    )
  })
}
const includes = [
  'layers',
  'size',
  'variant',
  'options',
  'choices',
  'quantities',
  'hardware',
  'expected',
  'steps',
  'batches',
]
function savePreset(id) {
  const old = S.presets[id]
  return planModal(() => presetEditor(old, id, false))
}
async function reviewPlan(resolve = {}) {
  await flushDraft()
  const b = S.builds[key],
    old = accept(b),
    p = b.draft
  if (!p) throw Error('Make a change to the plan before reviewing.')
  const { base, diff: d, estimate: e } = await api('review', { build: key, resolve })
  if (base !== S.version) throw Object.assign(Error('The draft changed. Reopen the saved copy.'), { status: 409 })
  const partName = (u) => old?.parts.find((a) => a.key === u.part)?.name || u.part
  const rows = p.parts
    .map((x) => {
      const before = old?.parts.find((a) => a.key === x.key)
      if (before && JSON.stringify(before) === JSON.stringify(x)) return ''
      return `<div class="entry row">${model(x)}<div class="grow"><strong>${esc(x.name)}</strong><p>${esc(x.path)} · ${esc(x.material)} ${esc(x.color)}</p></div>${before?.quantity || 0} → ${x.quantity}</div>
      ${
        d.changed.includes(x.key)
          ? select(
              'credit-' + x.key,
              'Does the earlier work still fit?',
              [
                ['', 'Choose'],
                ['carry', 'Yes, preserve existing IDs and credit'],
                ['replace', 'No, replace these pieces'],
              ],
              resolve[x.key],
              'required'
            )
          : ''
      }`
    })
    .join('')
  const choices = d.affected
    .map((id) => {
      const u = d.removed.find((x) => x.id === id)
      return tick('ack', 'Retire verified ' + partName(u) + ' #' + u.number, false, `required value="${id}"`)
    })
    .join('')
  const conflict =
    d.duplicate && S.settings.orders
      ? `<p class="warn">Order ${esc(p.order.number)} already belongs to ${esc(accept(S.builds[d.duplicate]).name)}. Change the number first.</p>`
      : ''
  const summary = `<div class="strip"><strong>${esc(p.name)}</strong><p>${esc([p.kit, p.size, p.variant, orderLine(p)].filter(Boolean).join(' · '))}</p>
  ${S.settings.orders && p.order.request ? `<p class="text">Request · ${esc(p.order.request)}</p>` : ''}${S.settings.orders && p.order.hold ? badge('On hold', 'warn') : ''}${old ? `<p>Previously ${esc(old.name)} ${esc(orderLine(old))}</p>` : ''}<p>${d.added.length} new · ${d.removed.length} removed · ${d.units.filter(verified).length} verified carried forward</p>
  <p>${d.plates.length} plates will retire · ${d.batch_changes.length} batches change</p></div>${conflict}${p.pending.length ? `<p class="warn">Still to decide · ${esc(p.pending.join(', '))}</p>` : ''}
  ${planChanges(old, p)}${d.removed.map((u) => `<p>Remove ${esc(partName(u))} #${u.number} · ${u.mark}</p>`).join('')}${choices}${rows}
  <p>${e.grams.toFixed(1)} g known · ${e.unknown_weights} weights unknown · ${e.minutes} minutes known</p>`
  const fitted = d.removed.some((u) => u.mark === 'fitted')
  const uncovered = d.coverage.some((r) => !r.met && !r.exception)
  modal(
    'Review plan',
    summary +
      coverageRows(p, d.coverage, true) +
      (fitted ? '<p class="warn">Remove fitted copies in Assembly before retiring them.</p>' : ''),
    conflict || uncovered || (fitted && !d.changed.length)
      ? ''
      : d.unresolved.length || fitted
        ? 'Recalculate'
        : 'Accept plan',
    async (data, f) => {
      const picks = Object.fromEntries(d.changed.map((k) => [k, data['credit-' + k]]))
      if (d.changed.some((k) => picks[k] !== resolve[k])) {
        await reviewPlan(picks)
        return
      }
      try {
        await commit(
          { op: 'accept', build: key, resolve, ack: new FormData(f).getAll('ack') },
          () => go('build', key, 'bench'),
          base
        )
      } catch (e) {
        if (e.status === 409) {
          await snapshot()
          closeModal()
          render()
        }
        throw e
      }
    },
    true
  )
  if (!conflict && !uncovered && d.changed.length) {
    const fields = $$('dialog select[name^="credit-"]')
    const confirm = $('dialog button[type=submit]')
    const update = () => {
      const stale = fields.some((n) => n.value !== resolve[n.name.slice(7)])
      confirm.textContent = stale || fitted ? 'Recalculate' : 'Accept plan'
      confirm.disabled = !!(fitted && !stale)
      for (const box of $$('dialog input[name=ack]')) {
        box.disabled = stale || fitted
        box.closest('label').hidden = box.disabled
        if (box.disabled) box.checked = false
      }
    }
    for (const field of fields) field.onchange = update
    update()
  }
}
Object.assign(actions, {
  part: editPart,
  addSource: () =>
    planModal((p) => {
      const sources = sourceChoices().filter(([k]) => !p.layers.some((l) => l.source === k))
      if (!sources.length) {
        actions.upload()
        return
      }
      modal(
        'Add a source',
        select('source', 'Source', sources) +
          select(
            'role',
            'Layer role',
            ['base', 'layer', 'variant', 'reference'],
            p.layers.length ? 'layer' : 'base'
          ) +
          field('root', 'Only include this folder prefix') +
          tick('all', 'Include all matching models', true),
        'Add layer',
        (d) => changePlan((p) => addLayer(p, d.source, d.role, !!d.all, d.root))
      )
    }),
  layer: chooseLayer,
  updateLayer: compareLayer,
  chooseFiles: (yes) => $$('#files label:not([hidden]) input').forEach((x) => (x.checked = yes === 'yes')),
  dropLayer: (i) =>
    ask(
      'Remove source layer?',
      'This removes its parts from the draft. Review physical changes before accepting.',
      'Remove layer',
      () =>
        changePlan((p) => {
          const [l] = p.layers.splice(i, 1)
          p.parts = p.parts.filter((x) => x.source !== l.source)
        })
    ),
  dropPart: (i) => changePlan((p) => p.parts.splice(i, 1)),
  keep: (i) =>
    changePlan((p) => {
      const chosen = p.parts[i]
      p.parts = p.parts.filter(
        (a) => a === chosen || a.slot.trim().toLowerCase() !== chosen.slot.trim().toLowerCase()
      )
    }),
  planPage: (i) => {
    local.planPage = +i
    showParts()
  },
  bulkParts: () =>
    planModal((p) =>
      modal(
        'Edit a group',
        select('role', 'Parts with role', [
          ['', 'All parts'],
          ...new Set(p.parts.map((a) => a.role).filter(Boolean)),
        ]) +
          field('material', 'Set material (blank keeps existing)') +
          tick('recolor', 'Set color') +
          field('color', 'New color', '#465778', 'color') +
          field('qty', 'Copies per part', '', 'number', 'min=1 max=10000') +
          '<p>Changing color or material clears a physical spool assignment.</p>',
        'Save changes',
        (d) =>
          changePlan((p) => {
            for (const x of p.parts)
              if (!d.role || x.role === d.role) {
                if (d.material || d.recolor) x.spool = null
                if (d.material) x.material = d.material
                if (d.recolor) x.color = d.color
                if (d.qty) x.quantity = +d.qty
              }
          })
      )
    ),
  review: () => reviewPlan(),
  discard: () =>
    ask('Discard the draft?', 'The accepted version stays available.', 'Discard draft', async () => {
      await flushDraft()
      await commit({ op: 'discard', build: key })
    }),
  recoverHeader: async () => {
    const { data, orders } = local.entered
    await changePlan((p) => {
      p.name = data.name
      if (orders && S.settings.orders)
        Object.assign(p.order, { customer: data.order.customer, due: data.order.due, number: data.order.number })
    })
    local.entered = null
    render()
  },
  dismissHeader: () => {
    local.entered = null
    render()
  },
  preset: () => savePreset(),
  editPreset: (id) => savePreset(id),
  choosePreset: () =>
    planModal(() =>
      modal(
        'Choose a preset',
        entries(S.presets)
          .map(
            ([k, p]) =>
              `<div><h3>${esc(p.name)}</h3><p>${includes.filter((n) => p.includes[n]).join(', ')}</p><div class="row">${btn('applyPreset ' + k, 'Use in draft', 'primary')}${btn('editPreset ' + k, 'Update from build')}</div></div>`
          )
          .join('')
      )
    ),
  applyPreset: (preset) => commit({ op: 'use_preset', build: key, preset }),
})

function planChanges(old, p) {
  const changes = []
  const compare = (field, before, after) => {
    if (before !== after && (before || after))
      changes.push(
        `<p class="text"><strong>${esc(field)}</strong> · ${esc(before || 'Unset')} → ${esc(after || 'Unset')}</p>`
      )
  }
  for (const k of ['kit', 'size', 'variant', 'brief']) compare(nice(k), old?.[k], p[k])
  if (S.settings.orders && old) {
    for (const k of ['customer', 'number', 'due', 'request']) compare(nice(k), old.order[k], p.order[k])
    compare('Order status', old.order.hold ? 'On hold' : 'Active', p.order.hold ? 'On hold' : 'Active')
  }
  for (const k of new Set([...Object.keys(old?.options || {}), ...Object.keys(p.options)]))
    compare(k, old?.options[k], p.options[k])
  const format = (r) => (r ? String(r.required) + ' required, ' + r.expected + ' expected' : '')
  for (const k of new Set([...Object.keys(old?.hardware || {}), ...Object.keys(p.hardware)]))
    compare(labelItem(S.stock.items[k]), format(old?.hardware[k]), format(p.hardware[k]))
  return changes.join('')
}
function presetEditor(old, id, tune, accepted = false) {
  const b = S.builds[key],
    p = tune ? old.plan : accepted ? accept(b) : working(b),
    base = S.version
  const roles = [...new Set(p.parts.map((x) => x.role))]
  const controls = roles
    .map((r, i) => {
      const members = p.parts.filter((a) => a.role === r)
      const input = (k, label) => {
        const vals = [...new Set(members.map((a) => a[k]))]
        const override = old?.includes.roles?.[r]
        const keep = tune ? vals.some(Boolean) : override ? override[k] != null : (old?.includes[k + 's'] ?? true)
        const value = (tune ? null : override?.[k]) ?? (vals.length === 1 ? vals[0] : '')
        return `<div>${tick('keep' + k + i, 'Reuse ' + label, keep)}${field(k + i, nice(label), value, 'text', k === 'color' ? 'pattern="#[a-fA-F0-9]{6}" placeholder="Keep part colors"' : 'maxlength="96" placeholder="Keep part materials"')}</div>`
      }
      return `<article class="entry"><strong>${esc(r || 'No role')}</strong><div class="fields">${input('color', 'color')}${input('material', 'material')}</div></article>`
    })
    .join('')
  const opts = tune
    ? field('kit', 'Kit', p.kit) + field('size', 'Frame size', p.size) + field('variant', 'Variant', p.variant)
    : `${b.draft ? `<p class="warn">${accepted ? 'Using the accepted plan.' : 'Using the saved draft.'} This leaves the draft open.</p>${accept(b) ? btn('presetPlan ' + (id || '-') + ' ' + (accepted ? 'draft' : 'accepted'), accepted ? 'Use saved draft' : 'Use accepted plan') : ''}` : ''}
    <p>Selected files include their source layers. Check the matches in the preview. Orders, private notes, physical spools, receipts and progress stay here.</p>
    <div class="fields">${includes.map((n) => tick(n, n === 'choices' ? 'Selected files' : nice(n), old?.includes[n] ?? true)).join('')}</div>`
  modal(
    tune ? 'Edit preset' : old ? 'Update from build' : 'Save a kit preset',
    field('name', 'Preset name', old?.name || p.kit, 'text', 'required maxlength="96"') +
      opts +
      (controls
        ? '<h3>Filament by role</h3><p>Clear a checkbox to omit that preference. Leave a checked field blank to keep the individual part values.</p>' +
          controls
        : ''),
    'Preview preset',
    async (d) => {
      const style = (k, i) => (d['keep' + k + i] ? d[k + i].trim() : null)
      const styles = Object.fromEntries(
        roles.map((r, i) => [r, { color: style('color', i), material: style('material', i) }])
      )
      const command = tune
        ? {
            op: 'edit_preset',
            preset: id,
            name: d.name,
            kit: d.kit,
            size: d.size,
            variant: d.variant,
            roles: styles,
          }
        : {
            op: 'save_preset',
            build: key,
            preset: id || null,
            name: d.name,
            includes: { ...Object.fromEntries(includes.map((n) => [n, !!d[n]])), roles: styles, accepted },
          }
      const request = uid(),
        saved = await api('preset-preview', { request, base, command })
      const plan = saved.plan
      const parts = new Map(plan.parts.map((a) => [a.key, a]))
      const counts = new Map()
      const batch = saved.layout.batches.map(([name, ids]) => {
        for (const k of ids) counts.set(k, (counts.get(k) || 0) + 1)
        return esc(name) + ' · ' + ids.length
      })
      const warnings = [...counts].filter(
        ([k, n]) => !parts.get(k)?.hash || n > (parts.get(k)?.quantity || 1)
      ).length
      const fmt = (a) =>
        [a.name || a.slot, a.quantity ? '× ' + a.quantity : '', a.role, a.material, a.color, a.path]
          .filter(Boolean)
          .join(' · ')
      const lines = [
        ...plan.layers.map(
          (l) =>
            l.role +
            ' · ' +
            S.sources[l.source].name +
            ' · v' +
            (S.sources[l.source].versions.findIndex((v) => v.id === l.version) + 1)
        ),
        ...entries(plan.options).map(([k, v]) => k + ' = ' + v),
        ...plan.parts.map(fmt),
        ...entries(plan.hardware).map(
          ([id, r]) =>
            labelItem(S.stock.items[id]) + ' · ' + r.required + ' required · ' + r.expected + ' expected'
        ),
      ]
      modal(
        'Preview ' + saved.name,
        `<strong>${esc([plan.kit, plan.size, plan.variant].filter(Boolean).join(' · '))}</strong>${lines.map((line) => `<p class="entry">${esc(line)}</p>`).join('')}
        ${saved.layout.steps.map((s) => `<p>${esc(s.name)} · ${s.parts.map((k) => esc(parts.get(k)?.slot || 'Needs review')).join(', ')}</p>`).join('')}
        ${batch.join('<br>')}${warnings || (!saved.includes.choices && saved.layout.steps.length) ? '<p class="warn">Some assignments require matching parts or more copies. Review unassigned work after applying.</p>' : ''}
        <details><summary>Exact saved values</summary><pre class="text">${esc(JSON.stringify(saved, null, 2))}</pre></details>`,
        old ? 'Replace preset' : 'Save preset',
        async () => {
          const r = await write(command, request, base)
          closeModal()
          render()
          notice(r.message)
        },
        true
      )
    },
    true
  )
}
actions.presetPlan = (id, mode) => presetEditor(S.presets[id], id === '-' ? null : id, false, mode === 'accepted')
actions.tunePreset = (id) => presetEditor(S.presets[id], id, true)
