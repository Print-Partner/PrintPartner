const orderLine = (p) =>
  S.settings.orders
    ? [p.order.customer, p.order.number && '#' + p.order.number, p.order.due && 'Due ' + p.order.due]
        .filter(Boolean)
        .join(' · ')
    : ''
const overdue = (p) => S.settings.orders && p.order.due && p.order.due < today()
function orderFields(o = {}, full = false) {
  return S.settings.orders
    ? `<div class="fields">${field('customer', 'Customer', o.customer, 'text', 'maxlength="120"')}${field('number', 'Order number', o.number, 'text', 'maxlength="64"')}${field('due', 'Due date', o.due, 'date')}</div>${full ? area('request', 'Customer request', o.request) + tick('hold', 'On hold', o.hold) : ''}`
    : ''
}
function headerFields(p = {}) {
  return (
    field('name', 'Build name', p.name, 'text', 'required maxlength="96" autofocus') + orderFields(p.order)
  )
}
function identity(d, p = {}) {
  return {
    name: d.name.trim(),
    order: S.settings.orders
      ? { ...p.order, customer: d.customer, number: d.number, due: d.due }
      : p.order || {},
  }
}
function progress(b) {
  const total = b.pieces.length,
    n = b.pieces.filter(verified).length
  return total
    ? `<div class="meter"><div class="row"><strong>${n} of ${total} verified</strong><span class="grow"></span>${total - n} left</div><progress value="${n}" max="${total}" aria-label="Verified pieces"></progress></div>`
    : badge('Draft')
}
const stepLinks = {
  archived: ['history', 'View record'],
  review: ['plan', 'Review plan'],
  hold: ['plan', 'Review hold'],
  decisions: ['plan', 'Resolve decisions'],
  reprint: ['bench', 'Reprint'],
  assign: ['bench', 'Assign credit'],
  check: ['bench', 'Check batch'],
  choose: ['bench', 'Choose pieces'],
  fit: ['assembly', 'Fit pieces'],
  checklist: ['notes', 'Finish checklist'],
  complete: ['history', 'Complete'],
}
function nextLink(k, style = 'outline') {
  const { kind, count } = nextSteps[k]
  const [target, label] = stepLinks[kind]
  return btn('go build ' + k + ' ' + target, count ? label + ' · ' + count : label, style, 'right')
}
function stockHint(k) {
  const estimate = estimates[k]
  if (!estimate || !['choose', 'reprint'].includes(nextSteps[k].kind)) return ''
  const needs = [...values(estimate.materials), ...values(estimate.pinned)]
  if (needs.some((n) => n.short > 0)) return badge('Filament short', 'warn')
  return needs.some((n) => n.short == null) ? badge('Check filament') : ''
}
function buildRow(k, b, selectable = true) {
  const p = accept(b) || working(b)
  return `<article class="buildrow" data-row="${k}">${selectable && owner() ? tick('bulk', '', false, `value="${k}" aria-label="Select ${esc(p.name)}"`) : ''}
    ${p.parts.length ? model(p.parts[0]) : ''}<div class="grow"><button type="button" class="name" data-act="go build ${k}">${esc(p.name)}</button>
    <div class="row small">${esc([p.kit, p.size, p.variant].filter(Boolean).join(' · '))}${b.draft && accept(b) ? badge('Draft changes') : ''}${S.settings.orders && p.order.hold ? badge('On hold', 'warn') : ''}${p.pending.length ? badge(plural(p.pending.length, 'decision')) : ''}${stockHint(k)}</div>
    ${S.settings.orders ? `<div class="row order"><span>${esc(p.order.customer || 'No customer')}</span><span>${p.order.number ? '#' + esc(p.order.number) : 'No order'}</span><span class="${overdue(p) ? 'warn' : ''}">${p.order.due ? 'Due ' + esc(p.order.due) : 'No due date'}</span></div>` : ''}</div>
    ${progress(b)}<div class="row">${nextLink(k)}${owner() && !b.archived ? tool('editHeader ' + k, S.settings.orders ? 'Edit build and order' : 'Rename', 'pen') : ''}${tool('buildMenu ' + k, 'Build actions', 'more')}</div></article>`
}
function buildRows() {
  const f = local.filters || {}
  const rows = entries(S.builds).filter(([k, b]) => {
    const p = accept(b) || working(b)
    if (b.archived !== (f.show === 'archived')) return false
    if ((f.show === 'draft' && !b.draft) || (f.show === 'remaining' && !b.pieces.some((u) => !verified(u))))
      return false
    if (
      S.settings.orders &&
      ((f.show === 'overdue' && !overdue(p)) ||
        (f.show === 'hold' && !p.order.hold) ||
        (f.show === 'due' && !p.order.due))
    )
      return false
    return [p.name, p.kit, p.size, p.variant, orderLine(p)]
      .join(' ')
      .toLowerCase()
      .includes((f.find || '').trim().toLowerCase())
  })
  const sorter = ([k, b]) => {
    const p = accept(b) || working(b)
    return f.sort === 'name' ? p.name : S.settings.orders && f.sort === 'due' ? p.order.due || '9999' : 'x'
  }
  rows.sort((a, b) => sorter(a).localeCompare(sorter(b)) || b[1].started - a[1].started)
  return (
    rows.map(([k, b]) => buildRow(k, b)).join('') ||
    empty('No builds match these filters.', btn('resetFilters', 'Clear filters', 'link'))
  )
}
pages.builds = () => {
  const f = local.filters || {},
    n = values(S.builds).filter((b) => !b.archived).length
  return (
    title('Builds', owner() ? btn('create', 'New build', 'primary', 'plus') : '', n + ' active') +
    (values(S.builds).length
      ? `<form id="filter" class="row filters">${field('find', 'Search', f.find, 'search', `placeholder="${S.settings.orders ? 'Build, customer or order' : 'Name, kit or size'}"`)}${select(
          'show',
          'Show',
          [
            ['all', 'Active'],
            ['draft', 'Drafts'],
            ['remaining', 'To make'],
            ...(S.settings.orders
              ? [
                  ['overdue', 'Overdue'],
                  ['hold', 'On hold'],
                  ['due', 'Has due date'],
                ]
              : []),
            ['archived', 'Archived'],
          ],
          f.show
        )}${select('sort', 'Sort by', [['recent', 'Newest'], ['name', 'Name'], ...(S.settings.orders ? [['due', 'Due date']] : [])], f.sort)}<div class="grow"></div><div id="bulk"></div></form><section id="rows" class="panel flush">${buildRows()}</section>`
      : `<section class="panel welcome"><div class="flow"><span class="eyebrow">Your first kit</span><h2>From model files to fitted parts</h2><p>Collect files in a build, choose what to print and keep track of every copy as you assemble the kit.</p>${owner() ? `<div class="row">${btn('create', 'Start a build', 'primary', 'plus')}${btn('demo', 'Try the example', 'outline', 'cube')}</div>` : ''}</div><canvas id="welcomeArt" aria-label="Gantry corner model" role="img" width="600" height="416"></canvas></section>`)
  )
}
function bindBuilds() {
  if ($('#welcomeArt')) {
    drawPart($('#welcomeArt'), fixture(example[0][3]), example[0][2])
    return
  }
  $('#filter').oninput = () => {
    local.filters = formValues($('#filter'))
    observer.disconnect()
    $('#rows').innerHTML = buildRows()
    paint($('#rows'))
    $('#bulk').innerHTML = ''
  }
  $('#rows').onchange = () => {
    const n = $$('[name=bulk]:checked').length
    $('#bulk').innerHTML = n
      ? btn('bulk', (local.filters?.show === 'archived' ? 'Reopen ' : 'Archive ') + n)
      : ''
  }
}
const presetOptions = () => [['', 'No preset'], ...entries(S.presets).map(([k, p]) => [k, p.name])]
const sourceChoices = () =>
  entries(S.sources)
    .filter(([, s]) => !s.archived)
    .map(([k, s]) => [k, s.name])
function newBuild(source = '', preset = '') {
  modal(
    'New build',
    headerFields() +
      select('preset', 'Reusable kit', presetOptions(), preset) +
      select('source', 'Base source', [['', 'Choose files in Plan'], ...sourceChoices()], source),
    'Create draft',
    async (d) => {
      const plan = identity(d)
      if (d.source) {
        plan.parts = []
        plan.layers = []
        addLayer(plan, d.source)
      }
      await commit({ op: 'create', plan, preset: d.preset || null }, (r) => go('build', r.id, 'plan'))
    }
  )
}
async function demo() {
  const fd = new FormData(),
    id = uid()
  fd.append(
    'meta',
    JSON.stringify({ base: S.version, request: id, name: 'Kestrel models', category: 'Examples' })
  )
  for (const [name, , , pattern] of example)
    fd.append('model', new Blob([binarySTL(fixture(pattern))]), name + '.stl')
  await api('source', fd)
  await snapshot()
  const layer = { source: id, version: id, role: 'base' }
  const parts = example.map(([name, quantity, color], i) => {
    const file = S.sources[id].versions[0].files.find((f) => f.path === name + '.stl')
    return {
      key: 'p' + i,
      slot: name,
      path: file.path,
      hash: file.hash,
      source: id,
      name,
      quantity,
      color,
      role: i === 0 || i === 2 ? 'Accent' : 'Body',
      material: 'ABS',
      grams: [23, 49, 19, 6, 24, 15][i],
      minutes: [30, 68, 21, 9, 28, 18][i],
    }
  })
  const build = uid()
  await write(
    {
      op: 'create',
      plan: { name: 'Kestrel CoreXY', kit: 'Example build', size: '300 mm', parts, layers: [layer] },
    },
    build
  )
  await write({ op: 'accept', build })
  const ids = S.builds[build].pieces.map((u) => u.id)
  for (const change of [
    { kind: 'batch', name: 'Gantry corners', ids: ids.slice(0, 4) },
    { kind: 'inspect', good: [5, 6, 11, 12, 13, 14, 17, 18].map((i) => ids[i - 1]), retry: [] },
    { kind: 'fit', ids: ids.slice(4, 6) },
  ])
    await write({ op: 'check', build, change })
  await go('build', build, 'bench')
}
Object.assign(actions, {
  create: () => newBuild(),
  demo,
  resetFilters: () => {
    local.filters = {}
    render()
  },
  bulk: () => {
    const builds = $$('[name=bulk]:checked').map((n) => n.value)
    const archived = local.filters?.show !== 'archived'
    ask(
      (archived ? 'Archive ' : 'Reopen ') + plural(builds.length, 'build') + '?',
      'Their revisions and inspection history stay in this workshop.',
      archived ? 'Archive' : 'Reopen',
      () => commit({ op: 'archive', builds, archived })
    )
  },
  buildMenu: (k) => {
    const b = S.builds[k]
    modal(
      working(b).name,
      btn('go build ' + k + ' history', 'History', 'outline', 'clock') +
        (accept(b) ? btn('exports ' + k, 'Export files', 'outline', 'download') : '') +
        (owner()
          ? btn('duplicate ' + k, 'Duplicate as draft', 'outline', 'copy') +
            btn('archive ' + k, b.archived ? 'Reopen build' : 'Archive build')
          : '')
    )
  },
  archive: (k) => commit({ op: 'archive', builds: [k], archived: !S.builds[k].archived }),
  duplicate: (k) =>
    modal(
      'Duplicate as draft',
      field('name', 'Build name', working(S.builds[k]).name + ' copy', 'text', 'required maxlength="96"') +
        '<p>Copies part choices and assembly steps. Starts with no progress or private details.</p>',
      'Duplicate',
      (d) => commit({ op: 'duplicate', build: k, name: d.name }, (r) => go('build', r.id, 'plan'))
    ),
  editHeader: async (k) => {
    local.focus = k
    local.y = scrollY
    await snapshot()
    if (S.builds[k].draft) {
      await go('build', k, 'plan')
      notice('Review the existing draft before making other changes.')
      return
    }
    const p = accept(S.builds[k]),
      base = S.version,
      orders = S.settings.orders
    modal(
      orders ? 'Edit build and order' : 'Rename build',
      headerFields(p) + '<p>Review before accepting this change.</p>',
      'Review changes',
      async (d) => {
        const data = identity(d, p)
        await snapshot()
        if (S.version !== base || S.settings.orders !== orders) {
          local.entered = { k, data, orders }
          await go('build', k, 'plan')
          notice('The workshop changed. Your entries are available here for review.')
          return
        }
        try {
          await write(
            { op: 'header', build: k, name: data.name, order: orders ? data.order : null },
            uid(),
            base
          )
        } catch (e) {
          if (e.status !== 409) throw e
          local.entered = { k, data, orders }
          await snapshot()
          await go('build', k, 'plan')
          return
        }
        await go('build', k, 'plan')
        await reviewPlan()
      }
    )
  },
})

function buildTabs(b) {
  const p = working(b)
  return [
    ...(accept(b) ? ['bench', 'overview'] : []),
    'plan',
    ...(accept(b)
      ? [
          'batches',
          'production',
          'assembly',
          ...(enabled('hardware', Object.keys(accept(b).hardware).length > 0) ? ['hardware'] : []),
        ]
      : []),
    ...(enabled(
      'machine',
      p.layers.some((l) => layerFiles(l).some((f) => f.kind === 'step'))
    )
      ? ['machine']
      : []),
    'notes',
    'history',
  ]
}
const sections = {}
pages.build = () => {
  const b = S.builds[key],
    p = tab === 'plan' ? working(b) : accept(b) || working(b),
    tabs = buildTabs(b)
  if (!tabs.includes(tab)) tab = tabs[0]
  const nav = tabs
    .map((t) =>
      btn(
        'go build ' + key + ' ' + t,
        nice(t) + (t === 'plan' && b.draft ? ' •' : ''),
        tab === t ? 'on' : 'plain'
      )
    )
    .join('')
  return (
    title(
      p.name,
      progress(b) +
        (accept(b) ? btn('exports ' + key, 'Export', 'outline', 'download') : '') +
        tool('buildMenu ' + key, 'Build actions', 'more'),
      [b.archived ? 'Archived' : p.kit || 'Build', p.size, p.variant, orderLine(p)]
        .filter(Boolean)
        .join(' · ')
    ) +
    `<nav class="tabs" aria-label="Build">${nav}</nav>${b.archived ? '<p class="strip">Archived. Reopen this build from Build actions to record changes.</p>' : ''}${b.layout_notes.map((t) => `<p class="strip">${esc(t)}</p>`).join('')}${sections[tab](b, p)}`
  )
}
const editable = (b) => owner() && !b.archived
const allNotesLink = () => btn('go notes', 'All build notes', 'outline', 'list')
function noteRow(n, b, build) {
  const link = build ? btn('openNote ' + build + ' ' + n.id, (accept(b) || working(b)).name, 'name') : ''
  const edit = !build && editable(b) ? tool('editNote ' + n.id, 'Edit note', 'pen') : ''
  return `<article class="entry" tabindex="-1" data-note="${esc(n.id)}"><div class="row">${link}${build && b.archived ? badge('Archived') : ''}<small>${date(n.at)}</small>${edit}</div><p class="text">${esc(n.body)}</p></article>`
}
actions.openNote = async (build, id) => {
  await go('build', build, 'notes')
  const target = $('article[data-note="' + CSS.escape(id) + '"]')
  if (!target) throw Error('This note is no longer available.')
  target.focus({ preventScroll: true })
  target.scrollIntoView({ block: 'center' })
}
function noteRows(query = '', count = 50) {
  const q = query.trim().toLowerCase()
  let sequence
  const matches = entries(S.builds)
    .flatMap(([k, b]) => {
      const matchBuild = (accept(b) || working(b)).name.toLowerCase().includes(q)
      return b.notes.filter((n) => matchBuild || n.body.toLowerCase().includes(q)).map((n) => ({ k, b, n }))
    })
    .sort((a, b) => {
      if (a.n.at !== b.n.at) return b.n.at - a.n.at
      // Two saves can share a millisecond. Journal order breaks the tie across builds.
      sequence ??= new Map(S.history.map((e, i) => [e.id, i]))
      return sequence.get(b.n.id) - sequence.get(a.n.id)
    })
  if (!matches.length)
    return q
      ? empty('No notes match this search.')
      : empty(
          'Open a build and choose Notes to record a decision or a test fit.',
          btn('go builds', 'Open builds')
        )
  return (
    matches
      .slice(0, count)
      .map(({ k, b, n }) => noteRow(n, b, k))
      .join('') + (matches.length > count ? btn('moreNotes ' + count, 'Show older notes') : '')
  )
}
actions.moreNotes = (count) => {
  $('#notes').innerHTML = noteRows($('[name=noteFilter]').value, Number(count) + 50)
  $$('#notes article')[Number(count)]?.focus()
}
pages.notes = () =>
  title('All build notes', btn('go history', 'Workshop history', 'outline', 'clock'), 'Newest first') +
  block(
    'Private notes',
    field('noteFilter', 'Find a build or note', '', 'search') + `<div id="notes">${noteRows()}</div>`
  )
sections.notes = (b, p) =>
  '<div class="split">' +
  checklist(b) +
  block(
    'Private notes',
    (p.brief ? `<p class="text">${esc(p.brief)}</p>` : '') +
      (S.settings.orders && p.order.request
        ? `<h3>Customer request</h3><p class="text">${esc(p.order.request)}</p>`
        : '') +
      [...b.notes]
        .reverse()
        .map((n) => noteRow(n, b))
        .join('') +
      (!b.notes.length ? empty('Record decisions and observations for this build.') : ''),
    allNotesLink() + (editable(b) ? btn('note', 'Add note', 'primary', 'plus') : '')
  ) +
  '</div>'
actions.note = () =>
  modal(
    'Private note',
    area('text', 'What happened?', '', 'autofocus required maxlength="16000"'),
    'Save note',
    (d) => commit({ op: 'note', build: key, text: d.text })
  )
function timeline(build) {
  const events = [...S.history].reverse().filter((e) => !build || e.build === build)
  return `<div class="row">${field('historyFilter', 'Find a change', '', 'search') + select('actor', 'Recorded by', ['All', ...new Set(events.map((e) => e.actor))])}</div><div id="entries">${eventRows(events)}</div>`
}
function eventRows(events, count = 200) {
  return (
    events
      .slice(0, count)
      .map((e) => {
        const b = S.builds[e.build],
          burst = b?.bursts.find((r) => r.id === e.id)
        const prior = b?.revisions.filter(
          (r) =>
            r.id === e.id ||
            (e.actor === 'import' &&
              e.build === e.id &&
              S.history.every((h) => h.id !== r.id || h.build !== e.build))
        )
        return `<article class="entry row" tabindex="-1"><div class="grow"><strong>${esc(receiptLabel(e))}</strong><p class="small">${date(e.at)} · ${esc(e.actor)}${burst?.undone ? ' · Reversed' : ''}</p></div>
      ${b && view !== 'build' ? btn('go build ' + e.build + ' history', working(b).name, 'link') : ''}
      ${burst && !burst.undone && editable(b) ? btn('undo ' + e.id + ' ' + e.build, 'Undo', 'outline', 'undo') : ''}
      ${prior?.map((r, i) => btn('revision ' + e.build + ' ' + r.id, prior.length === 1 ? 'View plan' : 'Plan ' + (i + 1), 'outline', 'file')).join('') || ''}</article>`
      })
      .join('') + (events.length > count ? btn('moreHistory ' + count, 'Show older changes') : '') ||
    empty('No matching history.')
  )
}
function filterHistory(count) {
  const q = $('[name=historyFilter]').value.toLowerCase(),
    actor = $('[name=actor]').value
  $('#entries').innerHTML = eventRows(
    [...S.history]
      .reverse()
      .filter(
        (r) =>
          (view !== 'build' || r.build === key) &&
          (actor === 'All' || r.actor === actor) &&
          receiptLabel(r).toLowerCase().includes(q)
      ),
    count
  )
}
actions.moreHistory = (count) => {
  filterHistory(Number(count) + 200)
  $$('#entries article')[Number(count)]?.focus()
}
document.addEventListener('input', (e) => {
  if (e.target.name === 'noteFilter') $('#notes').innerHTML = noteRows(e.target.value)
  if (['historyFilter', 'actor'].includes(e.target.name)) filterHistory()
})
actions.revision = (k, id) => {
  const b = S.builds[k],
    r = b.revisions.find((x) => x.id === id)
  modal(
    r.plan.name,
    `<p>${date(r.at)} · ${r.ids.length} pieces</p><p>${esc(orderLine(r.plan))}</p>${r.plan.parts.map((p) => `<div class="row"><strong class="grow">${esc(p.name)}</strong>${esc(p.material)} · ${p.quantity}</div>`).join('')}${b.draft ? '<p>Finish the current draft before restoring a revision.</p>' : ''}`,
    editable(b) && !b.draft ? 'Copy to draft' : '',
    () => commit({ op: 'restore_draft', build: k, revision: id }, () => go('build', k, 'plan'))
  )
}
sections.history = () => block('Build history', timeline(key))
pages.history = () => title('History', allNotesLink()) + block('Workshop changes', timeline())
pages.today = () => {
  const groups = [
    ['Check pieces', ['check', 'assign', 'reprint']],
    ['Plan decisions', ['review', 'decisions']],
    ['In progress', ['choose', 'fit', 'checklist']],
    ['On hold', ['hold']],
  ]
  const buckets = groups.map(() => [])
  const due = (b) => (S.settings.orders && (accept(b) || working(b)).order.due) || '9999'
  for (const [k, b] of entries(S.builds)) {
    const index = groups.findIndex(([, kinds]) => kinds.includes(nextSteps[k].kind))
    if (index >= 0) buckets[index].push([k, b])
  }
  const rows = buckets
    .map((list, index) => {
      list.sort((a, b) => due(a[1]).localeCompare(due(b[1])) || b[1].started - a[1].started)
      return list.length
        ? block(groups[index][0] + ' · ' + list.length, list.map(([k, b]) => buildRow(k, b, false)).join(''))
        : ''
    })
    .join('')
  return (
    title('Today', btn('go builds', 'All builds', 'outline', 'grid'), today()) +
    '<div class="flow">' +
    todayFarm() +
    (rows || empty('No build tasks waiting.')) +
    '</div>'
  )
}
