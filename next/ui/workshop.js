// Keep this projection disposable. Every action still targets the original plan, job or receipt.
function workshopRows(active) {
  const byBuild = new Map()
  for (const item of active) {
    const k = item[1].build
    if (!byBuild.has(k)) byBuild.set(k, [])
    byBuild.get(k).push(item)
  }
  const records = printRecords()
  return entries(S.builds)
    .filter(([, b]) => !b.archived)
    .map(([k, b]) => {
      const p = accept(b),
        plan = p || working(b)
      const queue = byBuild.get(k) || []
      const checks = records.filter(([, e]) => e.build === k)
      const plates = b.production.plates
      const assigned = new Set(
        [...plates.map((g) => g.bed), ...values(b.production.assigned)]
          .map((bed) => bed.printer)
          .filter(Boolean)
      )
      for (const [, j] of [...queue, ...checks]) if (j.printer) assigned.add(j.printer)
      const left = b.pieces.filter((u) => !verified(u))
      const placed = new Set(plates.flatMap((g) => g.items.map((i) => i.unit)))
      const retry = left.filter((u) => u.mark === 'retry').length
      const open = left.filter((u) => !placed.has(u.id)).length
      const hold = S.settings.orders && plan.order.hold
      const unknown = queue.find(([, j]) => j.phase === 'unknown')
      const needs = estimates[k]
      const low = needs && [...values(needs.materials), ...values(needs.pinned)].some((n) => n.short > 0)
      const flags = [
        hold && 'On hold',
        overdue(plan) && 'Overdue',
        p && b.draft && 'Draft changes',
        low && 'Low stock',
        retry && retry + ' to reprint',
        unknown && 'Unknown send',
        checks.length && plural(checks.length, 'inspection'),
      ].filter(Boolean)
      const link = 'go build ' + k + ' '
      const [action, label, priority] =
        unknown && owner()
          ? ['reconcile ' + unknown[0], 'Reconcile send', 0]
          : checks.length && owner()
            ? ['match ' + checks[0][0], 'Inspect print', 1]
            : !p || hold
              ? [link + 'plan', 'Review plan', hold ? 7 : 6]
              : retry || left.some((u) => u.pending)
                ? [link + 'bench', retry ? 'Review reprints' : 'Check pieces', 2]
                : !left.length
                  ? [
                      link + 'assembly',
                      b.pieces.every((u) => u.mark === 'fitted') ? 'View assembly' : 'Fit pieces',
                      8,
                    ]
                  : open && editable(b) && !queue.length
                    ? ['workArrange ' + k, plates.length ? 'Arrange remaining' : 'Arrange plates', 3]
                    : [link + 'production', queue.length ? 'View jobs' : 'Open plates', 4]
      const search = [
        plan.name,
        plan.kit,
        orderLine(plan),
        ...queue.map(([, j]) => j.file.path),
        ...Array.from(assigned, (id) => S.farm.printers[id]?.name),
      ]
        .join(' ')
        .toLowerCase()
      return {
        k,
        b,
        p,
        plan,
        assigned,
        search,
        queue,
        flags,
        action,
        label,
        priority,
        open,
        left: left.length,
        due: (S.settings.orders && plan.order.due) || '9999',
        attention: flags.length > 0 || left.some((u) => u.pending),
      }
    })
    .sort(
      (a, b) =>
        a.priority - b.priority || a.due.localeCompare(b.due) || a.plan.name.localeCompare(b.plan.name)
    )
}

function workCard({ k, b, p, plan, queue, flags, action, label, open, left }) {
  const plates = b.production.plates
  const details = [plan.kit, orderLine(plan), p && 'Rev. ' + b.revisions.length].filter(Boolean)
  const status = p
    ? [
        plural(plates.length, 'plate'),
        open && open + ' unplaced',
        queue.length && plural(queue.length, 'active job'),
      ]
        .filter(Boolean)
        .join(' · ')
    : 'Awaiting acceptance'
  return `<article class="workcard panel" data-work="${k}">
  <div class="row">${plan.parts.length ? model(plan.parts[0], 64) : ''}<div class="grow"><h3>${btn('go build ' + k, plan.name, 'name')}</h3>
    <p class="small">${esc(details.join(' · '))}</p></div>${p ? progress(b) : badge('Draft')}</div>
    ${flags.length ? `<div class="chips">${flags.map((f) => badge(f, 'warn')).join('')}</div>` : ''}
    <div class="row"><p class="grow">${esc(status)}</p><div class="row">
    ${p ? btn('exports ' + k, 'Export', 'link', 'download') : ''}
    ${p && plates.length && left && !action.endsWith(' production') ? btn('go build ' + k + ' production', 'Plates', 'outline') : ''}
    ${btn(action, label, 'primary', 'right')}</div></div></article>`
}
function workMachines(active) {
  const queue = new Map(printers().map(([id]) => [id, []]))
  for (const item of active) queue.get(item[1].printer)?.push(item)
  return (
    printers()
      .map(([id, name]) => {
        const p = S.farm.printers[id],
          items = queue.get(id)
        const minutes = items.reduce((n, [, j]) => n + (j.phase === 'queued' ? j.minutes || 0 : 0), 0)
        const slots = values(p.slots)
          .map((k) => S.stock.spools[k]?.label)
          .filter(Boolean)
        return `<article data-machine="${id}" class="panel workmachine">
      <div class="row">${icon('farm')}<h3 class="grow">${esc(name)}</h3>${p.maintenance ? badge('Maintenance', 'warn') : p.offline ? badge('Offline', 'warn') : ''}</div>
      <div data-status="${id}">${printerStatus(local.farm?.devices?.[id], id)}</div>
      ${slots.length ? `<p class="small">Loaded · ${esc(slots.join(' / '))}</p>` : ''}
      ${items.length ? `<p class="small">${plural(items.length, 'active job')}${minutes ? ' · ' + minutes + ' min queued' : ''}</p>` : '<p class="small">No active jobs</p>'}
      ${items
        .map(
          ([
            job,
            j,
          ]) => `<div class="entry"><div class="row"><strong class="grow">${esc(accept(S.builds[j.build]).name)}</strong>${badge(statusWord[j.phase], j.phase === 'unknown' ? 'warn' : '')}</div><p>${esc(j.file.path)}</p>
        ${btn('workJob ' + job, 'Review job', 'link', 'right')}</div>`
        )
        .join('')}
      ${btn('workFocus ' + id, 'Show linked builds', 'link')}</article>`
      })
      .join('') ||
    empty(
      'Use saved beds and export files without a printer connection.',
      owner() ? btn('printer new', 'Add printer', 'outline', 'plus') : ''
    )
  )
}
function updateWorkReport(report) {
  if (report.base !== S.version) return
  const attention = local.workFilters.find(([v]) => v === 'attention')
  const detected = new Set(
    report.reviews.flatMap((r) => [r.hint?.build, ...r.jobs.map((id) => S.farm.queue.jobs[id].build)])
  )
  for (const row of local.workRows) row.detected = detected.has(row.k)
  $('[data-act="workFilter attention"]').textContent =
    attention[1] + ' · ' + local.workRows.filter(attention[2]).length
  if (local.workFilter.phase === 'attention') filterWork()
  const pane = $('#workSchedule')
  if (pane) pane.innerHTML = schedule(report.suggestions)
}
pages.all_production = () => {
  const active = jobs().filter(([, j]) => ['queued', 'unknown', 'sent'].includes(j.phase))
  const rows = workshopRows(active)
  const picks = (local.workFilter ??= { q: '', phase: 'all', printer: '' })
  const filters = [
    ['all', 'All builds', () => true],
    ['attention', 'Needs attention', (r) => r.attention || r.detected],
    ['make', 'To make', (r) => r.left > 0],
    ['queue', 'Active jobs', (r) => r.queue.length > 0],
    ['draft', 'Drafts', (r) => !r.p],
    ['done', 'Verified', (r) => r.p && !r.left],
  ]
  const unlinked = printRecords().filter(([, e]) => !e.build)
  local.workRows = rows
  local.workFilters = filters
  return (
    title(
      'All production',
      btn('go farm', 'Manage printers', 'outline', 'farm') +
        (owner() && enabled('slicing', true) ? btn('slices all', 'Slicing jobs', 'outline', 'cube') : ''),
      'Workshop'
    ) +
    `<div class="flow"><div id="recognition"></div>
    ${unlinked.length ? block('Unassigned prints', unlinked.map(([id, e]) => `<div class="row"><strong class="grow">${esc(e.name)}</strong>${owner() ? btn('match ' + id, 'Match to build') : ''}</div>`).join('')) : ''}
    <div class="work-grid"><div class="flow">
    <div class="work-filter flow"><div class="fields">${field('workSearch', 'Find work', picks.q, 'search', 'placeholder="Build or file"')}
    ${select('workPrinter', 'Printer', [['', 'All printers'], ['none', 'Unassigned'], ...printers()], picks.printer)}</div>
    <div class="chips">${filters.map(([v, name, test]) => btn('workFilter ' + v, name + ' · ' + rows.filter(test).length, picks.phase === v ? 'on' : 'plain', '', `aria-pressed="${picks.phase === v}"`)).join('')}</div></div>
    <div class="row"><div id="workCount" class="grow small" role="status"></div>${btn('skipQueue', 'Jump to queue', 'link jump', 'down')}</div>
    <div id="workCards" class="flow"></div></div>
    <aside class="flow"><h2 id="workQueue" tabindex="-1">Printer queue</h2>${workMachines(active)}
    ${enabled('schedule', true) && active.some(([, j]) => j.phase === 'queued') ? block('Proposed schedule', '<div id="workSchedule"></div>', owner() ? btn('reflow', 'Reflow') : '') : ''}</aside></div></div>`
  )
}
function filterWork() {
  const { q, phase, printer } = local.workFilter
  const test = local.workFilters.find(([v]) => v === phase)[2]
  const matches = local.workRows.filter(
    (r) =>
      test(r) &&
      r.search.includes(q.trim().toLowerCase()) &&
      (!printer || (printer === 'none' ? !r.assigned.size : r.assigned.has(printer)))
  )
  const count = matches.reduce((n, r) => n + r.left, 0)
  $('#workCount').textContent =
    plural(matches.length, 'build') + ' · ' + plural(count, 'copy', 'copies') + ' left to verify'
  $('#workCards').innerHTML =
    matches.map(workCard).join('') ||
    (local.workRows.length
      ? empty('No builds match these filters.', btn('workReset', 'Clear filters'))
      : empty('Start a build to plan plates and track pieces here.', btn('go builds', 'Open Builds')))
  for (const item of $$('[data-machine]'))
    item.hidden = !!printer && printer !== 'none' && item.dataset.machine !== printer
  for (const item of $$('[data-act^="workFilter "]')) {
    const on = item.dataset.act === 'workFilter ' + phase
    item.className = on ? 'on' : 'plain'
    item.setAttribute('aria-pressed', on)
  }
  paint($('#workCards'))
}
function bindWork() {
  const q = $('[name=workSearch]'),
    printer = $('[name=workPrinter]')
  q.oninput = () => {
    local.workFilter.q = q.value
    filterWork()
  }
  printer.onchange = () => {
    local.workFilter.printer = printer.value
    filterWork()
  }
  filterWork()
}
Object.assign(actions, {
  skipQueue: () => {
    $('#workQueue').focus()
    $('#workQueue').scrollIntoView()
  },
  workArrange: async (k) => {
    await go('build', k, 'production')
    bedForm('arrange')
  },
  workFocus: (id) => {
    local.workFilter = { q: '', phase: 'all', printer: id }
    render()
    $('[name=workPrinter]').focus()
  },
  workFilter: (phase) => {
    local.workFilter.phase = phase
    filterWork()
  },
  workReset: () => {
    delete local.workFilter
    render()
    $('[name=workSearch]').focus()
  },
  workJob: (id) => {
    const j = S.farm.queue.jobs[id]
    modal('Review job', queueRow(id, j) + btn('go build ' + j.build + ' production', 'Open build'))
  },
})
