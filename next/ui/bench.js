function benchData(b) {
  const byPart = new Map(),
    byId = new Map(),
    batch = new Map(),
    parts = new Map(accept(b).parts.map((p) => [p.key, p]))
  for (const u of b.pieces) {
    byId.set(u.id, u)
    if (!byPart.has(u.part)) byPart.set(u.part, [])
    byPart.get(u.part).push(u)
  }
  for (const g of b.batches) for (const id of g.ids) batch.set(id, g)
  const name = (u) => parts.get(u.part).name + ' #' + u.number
  const left = (ids) => ids.filter((i) => byId.has(i) && !verified(byId.get(i)))
  return { byPart, byId, batch, parts, name, left }
}
function benchState(b) {
  const data = benchData(b)
  const rev = b.revisions.at(-1).id
  if (local.bench?.rev !== rev)
    local.bench = { rev, ids: [], part: accept(b).parts[0].key, filter: 'all', query: '', page: 0 }
  const sel = local.bench
  sel.ids = data.left(sel.ids)
  if (sel.group && !b.batches.some((g) => g.id === sel.group)) sel.group = null
  if (!sel.ids.length && !sel.manual) {
    const first = b.pieces.find((u) => u.mark === 'retry')
    const group = first ? data.batch.get(first.id) : b.batches.find((g) => data.left(g.ids).length)
    sel.ids = first ? [first.id] : group ? data.left(group.ids) : []
    sel.group = group?.id
    if (sel.ids.length) sel.part = data.byId.get(sel.ids[0]).part
  }
  return Object.assign(sel, data)
}
function chip(u, c) {
  const group = c.batch.get(u.id),
    pressed = c.ids.includes(u.id)
  const state = u.pending
    ? 'Unassigned credit'
    : verified(u)
      ? nice(u.mark)
      : u.mark === 'retry'
        ? 'Reprint'
        : group
          ? group.name
          : 'To make'
  const label = c.name(u) + ' · ' + state
  return `<button type="button" data-act="piece ${u.id}" class="chip ${u.mark} ${group ? 'batched' : ''}" aria-pressed="${pressed}" aria-label="${esc(label)}" title="${esc(label)}">${u.pending ? '?' : u.mark === 'retry' ? icon('turn') : verified(u) ? icon(u.mark === 'fitted' ? 'double' : 'tick') : group ? icon('cube') : ''}${u.number}</button>`
}
function benchList(c) {
  const visible = [...c.parts.values()].filter(
    (p) =>
      p.name.toLowerCase().includes(c.query.toLowerCase()) &&
      c.byPart
        .get(p.key)
        .some(
          (u) =>
            c.filter === 'all' ||
            (c.filter === 'verified' ? verified(u) : c.filter === 'retry' ? u.mark === 'retry' : !verified(u))
        )
  )
  const page = Math.min(c.page, Math.max(Math.ceil(visible.length / 32) - 1, 0))
  const rows = visible
    .slice(page * 32, page * 32 + 32)
    .map((p) => {
      const units = c.byPart.get(p.key),
        n = units.filter(verified).length,
        all = units.length
      const groups = [...new Set(units.map((u) => c.batch.get(u.id)).filter(Boolean))]
      const left = units.filter((u) => !verified(u) && !c.batch.has(u.id)).length
      const start = c.part === p.key ? c.offset || 0 : 0
      return `<article class="pieceRow" data-part="${p.key}">${model(p, 120)}
      <div><button type="button" data-act="fill ${p.key}" class="name">${esc(p.name)}</button><p class="small"><i class="dot" style="background:${p.color}"></i> ${n === all ? 'Verified' : left ? left + ' available' : plural(all - n, 'piece') + ' batched'}</p>
      ${groups.map((g) => btn('selectBatch ' + g.id, g.name, 'textlink')).join(' ')}</div>
      <div class="chips">${start ? btn('copies ' + p.key + ' ' + (start - 40), '‹', 'chip') : ''}${units
        .slice(start, start + 40)
        .map((u) => chip(u, c))
        .join('')}${start + 40 < all ? btn('copies ' + p.key + ' ' + (start + 40), '›', 'chip') : ''}</div>
      <span class="count">${n} / ${all}</span>${tool('partActions ' + p.key, 'More for ' + p.name, 'more')}</article>`
    })
    .join('')
  return (
    (rows || empty('No matching parts.')) +
    (visible.length > 32
      ? `<div class="row entry">${page ? btn('benchPage ' + (page - 1), 'Previous') : ''} Page ${page + 1} ${(page + 1) * 32 < visible.length ? btn('benchPage ' + (page + 1), 'Next') : ''}</div>`
      : '')
  )
}
function benchSide(b, c) {
  const g = b.batches.find((g) => g.id === c.group)
  const picked = c.ids.map((id) => c.byId.get(id)),
    p = c.parts.get(c.part)
  const n = picked.length,
    r = picked.filter((u) => u.mark === 'retry').length
  const heading =
    r === n && r
      ? 'Reprint ' + (n === 1 ? c.name(picked[0]) : plural(n, 'piece'))
      : g?.name || (n ? 'Selected pieces' : p.name)
  const undo = b.bursts.findLast((b) => !b.undone)
  return `<section class="panel flush"><div class="model"><div class="row"><span class="eyebrow">${g ? 'Batch ' + String(b.batches.indexOf(g) + 1).padStart(2, '0') : 'Part preview'}</span><div class="grow"></div>× ${n || p.quantity}</div>${model(p, 690, 399)}<div class="caption">${esc(p.name)} · ${esc(p.material || p.color)} ${tool('rotate', 'Rotate model', 'turn')}</div></div>
   <div class="pad flow"><div><h2>${esc(heading)}</h2><p>${n ? plural(n, 'piece') + ' to inspect' : b.pieces.every(verified) ? 'All required pieces verified.' : 'Choose a copy or a part to start.'}</p></div>
   ${
     n
       ? `<div class="row">${editable(b) ? btn('inspect', g ? 'Check pieces' : 'Check now', 'primary grow', 'checked') : ''}${btn('pack', 'STL pack', 'outline grow', 'download')}</div>
   <div class="row">${editable(b) ? (g ? btn('release ' + g.id, 'Release batch', 'link') : btn('batch', 'Name batch', 'link', 'cube')) : ''} <div class="grow"></div>${btn('unselect', 'Clear', 'plain')}</div>`
       : ''
   }</div></section>
   <p class="small">Choose a part name to select available copies. Shift-click to select a range.</p>
   ${editable(b) && undo ? `<div class="row last"><span class="grow small">${esc(undo.label)}</span>${btn('undo ' + undo.id + ' ' + key, 'Undo', 'link', 'undo')}</div>` : ''}`
}
function pendingCards(b, c) {
  return b.pieces
    .filter((u) => u.pending)
    .map(
      (u) =>
        `<div class="row strip"><span class="grow">${esc(c.name(u))} is verified. Which batch gets the credit?</span>${b.batches
          .filter(
            (g) =>
              g.ids.includes(u.id) ||
              g.ids.some((id) => c.byId.get(id).part === u.part && !verified(c.byId.get(id)))
          )
          .map((g) => btn('attribute ' + u.id + ' ' + g.id, g.name))
          .join('')}</div>`
    )
    .join('')
}
sections.bench = (b) => {
  const c = benchState(b),
    n = b.pieces.filter((u) => u.mark === 'fitted').length
  const resume = readInspection(b)
  return (
    (resume
      ? `<div class="strip row">An inspection is in progress on this device. ${btn('resumeInspection', 'Resume inspection', 'primary') + btn('forgetInspection', 'Discard', 'plain')}</div>`
      : '') +
    pendingCards(b, c) +
    `<div class="split"><div><section class="panel flush">
    <div class="row pad"><h2 class="grow">Parts <span>${c.parts.size}</span></h2><div class="segment">${[
      ['all', 'All'],
      ['make', 'To make'],
      ['verified', 'Verified'],
      ['retry', 'Reprint'],
    ]
      .map(([k, title]) => btn('filterBench ' + k, title, c.filter === k ? 'on' : 'plain'))
      .join('')}</div>${tool('benchSearch', 'Search parts', 'search')}</div>
    <div id="benchSearch" ${c.query ? '' : 'hidden'}>${field('q', 'Search parts', c.query, 'search')}</div>
    <div id="pieces">${benchList(c)}</div><div class="legend row small"><span>□ To make</span><span class="link">▣ In batch</span><span class="warn">↻ Reprint</span><span class="ok">✓ Verified</span><span class="ok">✓✓ Fitted</span></div></section>
    <div class="row sub"><p class="small grow">${n} fitted · ${b.pieces.filter(verified).length - n} ready to fit</p>${btn('go build ' + key + ' assembly', 'Assembly', 'link', 'fit')}</div>
    </div><aside id="tray" class="flow sticky">${benchSide(b, c)}</aside></div>`
  )
}
function bindBench() {
  const input = $('#benchSearch input')
  input.oninput = () => {
    local.bench.query = input.value
    local.bench.page = 0
    $('#pieces').innerHTML = benchList(local.bench)
    paint($('#pieces'))
  }
}
function refreshSelection() {
  const c = local.bench,
    selected = new Set(c.ids)
  $$('[data-act^="piece "]').forEach((e) =>
    e.setAttribute('aria-pressed', selected.has(e.dataset.act.split(' ')[1]))
  )
  $('#tray').innerHTML = benchSide(S.builds[key], c)
  paint($('#tray'))
}
function fillPart(part, n) {
  const c = local.bench
  const available = c.byPart.get(part).filter((u) => !verified(u))
  const free = available.filter((u) => !c.batch.has(u.id)),
    group = free.length ? null : c.batch.get(available[0]?.id)
  Object.assign(c, {
    manual: true,
    part,
    group: group?.id,
    ids: (free.length ? free : available.filter((u) => c.batch.get(u.id) === group)).slice(0, n).map((u) => u.id),
  })
  refreshSelection()
}
function clickPiece(id, { event }) {
  const c = tab === 'assembly' ? benchData(S.builds[key]) : local.bench,
    u = c.byId.get(id),
    group = c.batch.get(id)?.id
  if (verified(u)) {
    pieceDialog(u, c)
    return
  }
  const keep = group === c.group
  const list = c.byPart.get(u.part),
    index = list.indexOf(u)
  const prior = list.findIndex((x) => x.id === c.anchor)
  const range =
    keep && event.shiftKey && prior >= 0
      ? list
          .slice(Math.min(prior, index), Math.max(prior, index) + 1)
          .filter((x) => !verified(x) && c.batch.get(x.id)?.id === group)
      : [u]
  const ids = new Set(keep ? c.ids : [])
  if (range.length === 1 && ids.has(id)) ids.delete(id)
  else range.forEach((x) => ids.add(x.id))
  Object.assign(c, { manual: true, part: u.part, anchor: id, ids: [...ids], group })
  refreshSelection()
}
function pieceDialog(u, c) {
  const fit = u.mark === 'fitted'
  modal(
    c.name(u),
    `<p>${fit ? 'Fitted to the assembly' : 'Verified and ready to fit'}${u.pending ? ' · Needs batch assignment' : ''}</p>${editable(S.builds[key]) ? btn('mark ' + (fit ? 'remove' : 'fit') + ' ' + u.id, fit ? 'Remove from assembly' : 'Mark fitted', 'primary', 'fit') + (!fit ? btn('mark correct ' + u.id, 'Needs reprint', 'outline', 'turn') : '') : ''}`
  )
}
function benchKey(e) {
  const c = local.bench,
    k = e.key.toLowerCase(),
    part = e.target.closest('[data-part]')?.dataset.part || c.part
  if (k === 'f') fillPart(part)
  else if (/^[0-9]$/.test(k)) fillPart(part, +k)
  else if (k === 'p') actions.pickPlate()
  else if (k === 'escape') actions.unselect()
  else if (k === ' ' && e.target === main) {
    e.preventDefault()
    fillPart(part, 1)
  }
}
async function check(change, build = key, id = uid(), base = S.version) {
  const record = await write({ op: 'check', build, change }, id, base)
  closeModal()
  local.bench = null
  render()
  const reversible = S.builds[build].bursts.some((r) => r.id === record.id)
  notice(
    record.message,
    reversible && tab !== 'bench' ? btn('undo ' + record.id + ' ' + build, 'Undo', 'link', 'undo') : ''
  )
}
function readInspection(b) {
  const raw = sessionStorage.getItem('inspection:' + key)
  if (!raw) return null
  const state = JSON.parse(raw)
  return state.revision === b.revisions.at(-1).id &&
    state.ids.every((id) => b.pieces.some((u) => u.id === id && !verified(u)))
    ? state
    : null
}
function inspect(ids, group, evidence = null, resume = null, plate = null) {
  const b = S.builds[key],
    c = benchData(b)
  const data = resume || {
    revision: b.revisions.at(-1).id,
    ids,
    group,
    evidence,
    plate,
    marks: {},
    base: S.version,
    request: uid(),
  }
  local.inspection = data
  const submit = async () => {
    const good = data.ids.filter((i) => data.marks[i] === 'good'),
      retry = data.ids.filter((i) => data.marks[i] === 'retry')
    if (!good.length && !retry.length) throw Error('Mark at least one piece first.')
    await check(
      { kind: 'inspect', batch: data.group || null, good, retry, plate: data.plate, evidence: data.evidence },
      key,
      data.request,
      data.base
    )
    sessionStorage.removeItem('inspection:' + key)
  }
  modal(
    'Check pieces',
    `<div class="row"><p class="grow">Mark failures first. Leave unchecked pieces for later.</p>${btn('restGood', 'Rest good', 'outline', 'tick')}</div>
    <div id="verdicts">${data.ids
      .map((i) => {
        const u = c.byId.get(i)
        return `<div class="row entry" data-unit="${i}">${model(c.parts.get(u.part))}<strong class="grow">${esc(c.name(u))}</strong><div class="row">${btn('verdict ' + i + ' good', 'Good', 'outline', 'tick') + btn('verdict ' + i + ' retry', 'Reprint', 'outline', 'turn')}</div></div>`
      })
      .join('')}</div><p id="tally"></p>`,
    'Save inspection',
    submit,
    true
  )
  tally()
}
function tally() {
  const d = local.inspection
  sessionStorage.setItem('inspection:' + key, JSON.stringify(d))
  $$('[data-act^="verdict "]').forEach((n) => {
    const [, id, v] = n.dataset.act.split(' ')
    n.setAttribute('aria-pressed', d.marks[id] === v)
  })
  const good = values(d.marks).filter((v) => v === 'good').length,
    retry = values(d.marks).filter((v) => v === 'retry').length
  $('#tally').textContent =
    good + ' good · ' + retry + ' to reprint · ' + (d.ids.length - good - retry) + ' unchecked'
}
function inspectionKey(e) {
  if (e.key.toLowerCase() === 'f') actions.restGood()
}
Object.assign(actions, {
  piece: clickPiece,
  fill: (p) => fillPart(p),
  selectBatch: (id) => {
    const g = S.builds[key].batches.find((g) => g.id === id)
    if (tab !== 'bench') {
      local.bench = null
      benchState(S.builds[key])
    }
    const c = local.bench,
      ids = c.left(g.ids)
    Object.assign(c, { manual: true, ids, group: id, part: c.byId.get(ids[0] || g.ids[0]).part })
    if (tab !== 'bench') return go('build', key, 'bench')
    refreshSelection()
  },
  unselect: () => {
    Object.assign(local.bench, { manual: true, ids: [], group: undefined })
    refreshSelection()
  },
  filterBench: (v) => {
    Object.assign(local.bench, { filter: v, page: 0 })
    render()
  },
  copies: (p, i) => {
    Object.assign(local.bench, { part: p, offset: +i })
    render()
  },
  benchPage: (i) => {
    local.bench.page = +i
    render()
  },
  benchSearch: () => {
    $('#benchSearch').hidden = false
    $('#benchSearch input').focus()
  },
  rotate: async () => {
    const c = $('.model canvas')
    c.dataset.angle = (Number(c.dataset.angle) || -0.68) + 0.55
    drawPart(c, await mesh(c.dataset.hash), c.dataset.color, +c.dataset.angle)
  },
  inspect: () => inspect(local.bench.ids, local.bench.group),
  resumeInspection: () => inspect(null, null, null, readInspection(S.builds[key])),
  forgetInspection: () => {
    sessionStorage.removeItem('inspection:' + key)
    render()
  },
  restGood: () => {
    const d = local.inspection
    for (const id of d.ids) d.marks[id] ??= 'good'
    tally()
  },
  verdict: (id, v) => {
    const d = local.inspection
    if (d.marks[id] === v) delete d.marks[id]
    else d.marks[id] = v
    tally()
  },
  partActions: (part) => {
    const c = local.bench,
      n = c.byPart.get(part).filter((u) => !verified(u)).length
    modal(
      c.parts.get(part).name,
      `<p>${n} still needed. If a finished piece could belong to more than one batch, assign the credit separately.</p>${n && editable(S.builds[key]) ? field('count', 'Good prints made elsewhere', 1, 'number', `required min="1" max="${n}"`) : ''}${btn('go build ' + key + ' plan', 'Edit in Plan', 'link', 'pen')}`,
      n && editable(S.builds[key]) ? 'Record outside prints' : '',
      (d) => check({ kind: 'outside', part, count: +d.count })
    )
  },
  attribute: (unit, batch) => check({ kind: 'attribute', unit, batch }),
  mark: (kind, id) => check({ kind, ids: [id] }),
  undo: (burst, k) => check({ kind: 'undo', burst }, k),
  batch: () =>
    modal(
      'Create a batch',
      field('name', 'Batch name', '', 'text', 'required maxlength="80"') +
        `<p>${plural(local.bench.ids.length, 'piece')} selected. This only groups the copies.</p>`,
      'Save batch',
      (d) => check({ kind: 'batch', name: d.name, ids: local.bench.ids })
    ),
  release: (batch) =>
    ask(
      'Release this batch?',
      'Remaining copies will be available for other batches. Inspection history stays with the pieces.',
      'Release',
      () => check({ kind: 'release', batch })
    ),
})

function reorder(list, i, dir) {
  i = +i
  const target = i + (dir === 'up' ? -1 : 1)
  if (target >= 0 && target < list.length) list.splice(target, 0, ...list.splice(i, 1))
}
const arrows = (a, i, total) =>
  (+i > 0 ? btn(a + ' up', '↑', 'outline', '', 'aria-label="Move up"') : '') +
  (+i + 1 < total ? btn(a + ' down', '↓', 'outline', '', 'aria-label="Move down"') : '')
sections.batches = (b) => {
  const c = benchData(b)
  const available = b.pieces.filter((u) => !verified(u) && !c.batch.has(u.id))
  const groups = b.batches.map((g, i) => {
    const rows = g.ids.map((id) => c.byId.get(id))
    const done = rows.filter((u) => verified(u) && !u.pending).length
    return block(
      i + 1 + '. ' + g.name,
      `<div class="row">${badge(done + ' verified', 'ok')}${badge(rows.length - done + ' remaining')}${editable(b) ? arrows('moveBatch ' + i, i, b.batches.length) + btn('editBatch ' + i, 'Edit', 'outline', 'pen') + btn('release ' + g.id, 'Release', 'link') : ''}</div>
      <details><summary>Copies and print order</summary>${rows.map((u, j) => `<div class="entry row"><span class="grow">${esc(c.name(u))}</span>${badge(u.pending ? 'Awaiting credit' : nice(u.mark))}${editable(b) ? arrows('moveCopy ' + i + ' ' + j, j, rows.length) : ''}</div>`).join('')}</details>`,
      done < rows.length ? btn('selectBatch ' + g.id, 'Open on bench', 'outline', 'checked') : ''
    )
  })
  return (
    pendingCards(b, c) +
    `<div class="split"><div class="flow">${groups.join('') || empty('Choose copies here or on the bench. A batch can contain only part of a quantity.')}</div>
    ${block(
      'Unassigned',
      `<p>${plural(available.length, 'piece')} available. Batch order is independent of plates, the queue and assembly.</p>${[
        ...c.parts.values(),
      ]
        .map((a) => {
          const n = available.filter((u) => u.part === a.key).length
          return n ? `<p>${esc(a.name)} × ${n}</p>` : ''
        })
        .join('')}`,
      editable(b) && available.length ? btn('editBatch new', 'New batch', 'primary', 'plus') : ''
    )}</div>`
  )
}
function editBatch(i) {
  const b = S.builds[key],
    c = benchData(b),
    g = b.batches[i]
  const options = b.pieces.filter((u) => (!c.batch.has(u.id) && !verified(u)) || (g && c.batch.get(u.id) === g))
  modal(
    g ? 'Edit batch' : 'New batch',
    field('name', 'Name', g?.name, 'text', 'required') +
      `<div class="scroll">${options.map((u) => tick('unit', c.name(u), g?.ids.includes(u.id), `value="${u.id}" ${u.pending || verified(u) ? 'disabled' : ''}`)).join('')}</div>`,
    'Save batch',
    (d, f) => {
      const picks = new Set(new FormData(f).getAll('unit'))
      const ids = (g?.ids || []).filter((id) => verified(c.byId.get(id)) || picks.delete(id))
      return check({ kind: 'batch', id: g?.id || null, name: d.name, ids: [...ids, ...picks] })
    }
  )
}
sections.assembly = (b, p) => {
  const c = benchData(b),
    assigned = new Set(b.steps.flatMap((x) => x.parts))
  const steps = [
    ...b.steps,
    { name: 'Unassigned', parts: p.parts.map((x) => x.key).filter((k) => !assigned.has(k)) },
  ]
  return `<div class="row strip"><p class="grow">${b.pieces.filter(verified).length} verified · ${b.pieces.filter((u) => u.mark === 'fitted').length} fitted · ${b.pieces.length} required</p>${editable(b) ? btn('importSteps', 'Read source steps') + btn('editStep new', 'Add step', 'primary', 'plus') : ''}</div><div class="flow">${steps
    .map((s, i) => {
      const units = s.parts.flatMap((k) => c.byPart.get(k) || [])
      const note = [
        s.section,
        s.after?.length ? 'After ' + s.after.map((k) => b.steps.find((t) => t.id === k)?.name).join(', ') : '',
      ]
        .filter(Boolean)
        .join(' · ')
      return block(
        s.name,
        `<p>${esc(note)} ${units.filter(verified).length} verified · ${units.filter((u) => u.mark === 'fitted').length} fitted of ${units.length}</p>${
          s.parts
            .map((k) => {
              const list = c.byPart.get(k),
                part = c.parts.get(k)
              return `<div class="entry row">${model(part)}<div class="grow"><strong>${esc(part.name)}</strong><p class="small">${esc(S.sources[part.source].name)} · ${list.filter(verified).length} of ${list.length} verified</p></div><div class="chips">${list
                .filter(verified)
                .map((u) => chip(u, { ...c, ids: [] }))
                .join('')}</div>
        ${editable(b) && list.some((u) => u.mark === 'verified') ? btn('fitPart ' + k, 'Fit ready', 'outline', 'fit') : ''}</div>`
            })
            .join('') || '<p>No parts assigned.</p>'
        }`,
        editable(b) && s.id
          ? arrows('moveStep ' + i, i, b.steps.length) +
              tool('editStep ' + i, 'Edit step', 'pen') +
              tool('removeStep ' + i, 'Remove step', 'x')
          : ''
      )
    })
    .join('')}</div>`
}
function saveSteps(steps) {
  return commit({ op: 'steps', build: key, steps })
}
function editStep(i) {
  const b = S.builds[key],
    p = accept(b),
    steps = clone(b.steps)
  const s = steps[i] || { id: uid(), name: '', section: '', parts: [], after: [] }
  const prior = i === 'new' ? steps : steps.slice(0, +i)
  modal(
    'Assembly step',
    field('name', 'Step name', s.name, 'text', 'required') +
      field('section', 'Manual section or page', s.section) +
      (prior.length
        ? '<h3>Prerequisites</h3>' +
          prior.map((t) => tick('after', t.name, s.after.includes(t.id), `value="${t.id}"`)).join('')
        : '') +
      '<h3>Assign parts</h3><p>Choosing a part moves it here from its previous step.</p><div class="scroll">' +
      p.parts
        .map((a) =>
          tick('parts', S.sources[a.source].name + ' / ' + a.name, s.parts.includes(a.key), `value="${a.key}"`)
        )
        .join('') +
      '</div>',
    'Save step',
    (d, f) => {
      const fd = new FormData(f),
        parts = fd.getAll('parts')
      for (const step of steps) step.parts = step.parts.filter((k) => !parts.includes(k))
      Object.assign(s, { name: d.name, section: d.section, parts, after: fd.getAll('after') })
      if (i === 'new') steps.push(s)
      return saveSteps(steps)
    }
  )
}
Object.assign(actions, {
  editBatch,
  editStep,
  moveBatch: (i, dir) => {
    const batches = clone(S.builds[key].batches)
    reorder(batches, i, dir)
    return check({ kind: 'arrange', batches })
  },
  moveCopy: (i, j, dir) => {
    const batches = clone(S.builds[key].batches)
    reorder(batches[i].ids, j, dir)
    return check({ kind: 'arrange', batches })
  },
  moveStep: (i, dir) => {
    const steps = clone(S.builds[key].steps)
    reorder(steps, i, dir)
    return saveSteps(steps)
  },
  removeStep: (i) => {
    const steps = clone(S.builds[key].steps)
    const [old] = steps.splice(i, 1)
    for (const s of steps) s.after = s.after.filter((k) => k !== old.id)
    return saveSteps(steps)
  },
  fitPart: (k) =>
    check({
      kind: 'fit',
      ids: S.builds[key].pieces.filter((u) => u.part === k && u.mark === 'verified').map((u) => u.id),
    }),
})
