const serviceOn = (name) => S.settings.integrations.includes(name)
const farmAction = (action) => commit({ op: 'farm', action })
const printers = () => entries(S.farm.printers).map(([k, p]) => [k, p.name])
const jobs = () => S.farm.queue.order.map((k) => [k, S.farm.queue.jobs[k]])
const printRecords = () => entries(S.farm.evidence).filter(([, e]) => !e.dismissed && !e.verified)
const statusWord = {
  queued: 'Not sent',
  unknown: 'Outcome unknown',
  sent: 'Sent',
  finished: 'Finished',
  failed: 'Failed',
  cancelled: 'Removed',
}
const driverLabel = {
  manual: 'Manual',
  moonraker: 'Moonraker',
  prusa_link: 'PrusaLink',
  bambu: 'Bambu LAN status',
  home_assistant: 'Home Assistant status',
}
async function refreshFarm() {
  if (offline) return
  const existing = epoch,
    report = await api('farm')
  if (existing !== epoch || !S) return
  observeStatus(local.farm, report)
  local.farm = report
  for (const [k, data] of entries(report.devices)) {
    const node = $('[data-status="' + CSS.escape(k) + '"]')
    if (node) node.innerHTML = printerStatus(data, k)
  }
  const pane = $('#schedule')
  if (pane) pane.innerHTML = schedule(report.suggestions)
}
function printerStatus(d, id) {
  if (!d?.enabled) return badge(d?.configured ? 'Communication off' : 'Manual')
  const s = d.status
  if (!s) return badge('Awaiting status')
  const info = [
    s.percent != null ? Math.round(s.percent) + '%' : '',
    s.file,
    s.bed != null ? 'Bed ' + s.bed + ' °C' : '',
    s.nozzle != null ? 'Nozzle ' + s.nozzle + ' °C' : '',
  ].filter(Boolean)
  return `<div class="row">${badge(s.state, s.state === 'unreachable' ? 'warn' : 'ok')} ${esc(info.join(' · '))}</div><p class="small">${date(s.at * 1000)}</p>
    ${s.can_check ? `<div class="row">${badge(s.clear ? 'Ready' : 'Bed to clear', s.clear ? 'ok' : 'warn')} ${owner() ? btn('bedCheck ' + id + ' ' + s.observed + ' ' + (s.clear ? 'occupied' : 'clear'), s.clear ? 'Mark occupied' : 'Confirm clear bed', 'link') : ''}</div>` : ''}
    ${(s.slots || []).map((slot) => badge('AMS ' + slot.module + ' / ' + slot.slot + ' · ' + (slot.material || 'Unknown') + ' ' + (slot.color || ''))).join(' ')}`
}
function printerCard(id, p) {
  const status = local.farm?.devices?.[id]
  const buttons = owner() ? tool('printer ' + id, 'Edit ' + p.name, 'pen') : ''
  const choices =
    p.driver !== 'manual' && owner()
      ? btn('connect ' + id, 'Connection') + btn('refreshPrinter ' + id, 'Refresh', 'link', 'turn')
      : ''
  return block(
    p.name,
    `<p>${esc(p.model)} · ${driverLabel[p.driver]} · ${p.nozzle} mm nozzle<br>${p.width} × ${p.depth} × ${p.height} mm</p>
    <div data-status="${id}">${printerStatus(status, id)}</div>
    ${p.maintenance ? badge('Maintenance', 'warn') : p.offline ? badge('Offline', 'warn') : ''}${p.notes ? `<p class="text">${esc(p.notes)}</p>` : ''}
    <p class="small">${
      entries(p.slots)
        .map(([k, v]) => esc(k + ' · ' + (S.stock.spools[v]?.label || 'unknown')))
        .join(' / ') || 'No slot assignments'
    }</p>
    <div class="row">${owner() ? btn('slots ' + id, 'Loaded slots') + choices : ''}</div>`,
    buttons
  )
}
function queueRow(id, j, full = false) {
  const name = accept(S.builds[j.build]).name,
    printer = S.farm.printers[j.printer]
  const pending = j.phase === 'queued'
  const siblings = jobs().filter(([, job]) => job.printer === j.printer && job.phase === 'queued')
  const pos = siblings.findIndex(([k]) => k === id)
  const linked = benchData(S.builds[j.build])
  const warning = local.farm?.suggestions?.[id]
  const change = owner()
    ? pending
      ? btn('dispatch ' + id, 'Send now', 'primary', 'arrow') +
        btn('moveJob ' + id, 'Move') +
        btn('pinJob ' + id, j.locked ? 'Unpin' : 'Pin') +
        arrows('orderJob ' + id + ' ' + pos, pos, siblings.length) +
        btn('cancelJob ' + id, 'Remove', 'danger')
      : j.phase === 'unknown'
        ? btn('reconcile ' + id, 'Reconcile', 'outline', 'checked')
        : j.phase === 'sent'
          ? btn('finishJob ' + id, 'Record outcome')
          : btn('requeue ' + id, 'Requeue')
    : ''
  return `<article class="entry"><div class="row">${pending && full && owner() ? tick('moveJob', '', false, `value="${id}" aria-label="Select ${esc(j.file.path)}"`) : ''}
    <div class="grow"><strong>${esc(j.file.path)}</strong><p>${esc(name)} · ${esc(printer.name)} · ${j.start ? 'Upload and start' : 'Upload only'}</p>
    <p class="small">${date(j.at)} · ${j.minutes} min · ${grams(j.grams)} · ${j.units.length === 1 ? '1 copy' : j.units.length + ' copies'} linked</p>
    ${j.reason ? `<p class="small">${esc(j.reason)}</p>` : ''}</div>
    ${badge(statusWord[j.phase], ['failed', 'unknown'].includes(j.phase) ? 'warn' : pending ? '' : 'ok')}</div>
    ${j.units.length ? `<details><summary>Linked pieces</summary>${j.units.map((k) => esc(linked.byId.has(k) ? linked.name(linked.byId.get(k)) : 'Retired ' + k)).join(' · ')}</details>` : ''}
    ${warning ? `<p class="small">${esc(warning.reason)}</p>` : ''}<div class="row sub">${change}</div></article>`
}
function schedule(items) {
  const duration = Math.max(1, ...values(items).map((d) => d.offset + d.minutes))
  return (
    printers()
      .map(([id, name]) => {
        const rows = entries(items).filter(([key, d]) => (d.printer || S.farm.queue.jobs[key].printer) === id)
        if (!rows.length) return ''
        return `<div class="entry"><h3>${esc(name)}</h3><div class="timeline">${rows.map(([key, d]) => `<span class="${d.printer ? 'moved' : ''}" title="${esc(S.farm.queue.jobs[key].file.path)}" style="left:${(d.offset / duration) * 100}%;width:${(d.minutes / duration) * 100}%"></span>`).join('')}</div>${rows
          .sort((a, b) => a[1].offset - b[1].offset)
          .map(
            ([key, d]) =>
              `<p class="small">+${d.offset} min · ${esc(S.farm.queue.jobs[key].file.path)} · ${d.minutes} min</p>`
          )
          .join('')}</div>`
      })
      .join('') || '<p>No queued work to preview.</p>'
  )
}
function buildJobs(k) {
  const rows = jobs()
    .filter(([, j]) => j.build === k)
    .reverse()
  return block(
    'Print files',
    rows.map(([id, j]) => queueRow(id, j)).join('') ||
      '<p>Stage sliced files or track prints made elsewhere. Upload and start both need your confirmation.</p>',
    owner()
      ? btn('recordPrint ' + k, 'Outside print') +
          (printers().length
            ? btn('stage ' + k, 'Add to queue', 'outline', 'plus')
            : btn('go farm', 'Add printer', 'link'))
      : '',
    'jobs'
  )
}
function loadedReport(p) {
  if (!printers().length) return ''
  return block(
    'Loaded filament',
    printers()
      .map(([id, name]) => {
        const slots = S.farm.printers[id].slots,
          map = S.farm.mapping[key]?.[id] || {}
        const rows = [...new Set(p.parts.map((a) => a.role))].map((r) => {
          const parts = p.parts.filter((a) => a.role === r)
          const choices = entries(slots).filter(([slot, k]) => {
            const s = S.stock.spools[k]
            return (
              s &&
              parts.every(
                (a) =>
                  a.color.toLowerCase() === s.color.toLowerCase() &&
                  a.material.toLowerCase() === s.material.toLowerCase() &&
                  (!a.spool || a.spool === k)
              )
            )
          })
          const l = map[r]
            ? choices.some(([n]) => n === map[r])
              ? 'Pinned to ' + map[r]
              : 'Review slot ' + map[r]
            : choices.length
              ? 'Compatible · ' + choices.map(([n]) => n).join(', ')
              : entries(slots).length && values(slots).every(Boolean)
                ? 'No match'
                : 'Unknown'
          return `<p>${esc(r || 'Unassigned')} · ${esc(l)}</p>`
        })
        return `<div class="entry"><strong>${esc(name)}</strong>${rows.join('')}${owner() ? btn('mapSlots ' + id, 'Map roles', 'link') : ''}</div>`
      })
      .join('')
  )
}
function printList() {
  return (
    printRecords()
      .map(
        ([
          id,
          e,
        ]) => `<div class="entry row">${owner() ? tick('dismiss', '', false, `value="${id}" aria-label="Dismiss ${esc(e.name)}"`) : ''}
   <div class="grow"><strong>${esc(e.name)}</strong><p>${esc(S.farm.printers[e.printer]?.name || 'Outside print')} · ${date(e.at)} ${e.failed ? '· Failed' : ''}</p></div>${badge(e.units.length ? 'Linked' : 'Needs review', e.failed ? 'warn' : '')}${owner() ? btn('match ' + id, 'Inspect', 'outline', 'checked') : ''}</div>`
      )
      .join('') || '<p>No prints awaiting inspection.</p>'
  )
}
function todayFarm() {
  const problems = jobs().filter(([, j]) => j.phase === 'unknown')
  const panel = entries(S.farm.printers)
    .map(
      ([k, p]) =>
        `<article class="row entry"><strong class="grow">${esc(p.name)}</strong><div data-status="${k}">${printerStatus(local.farm?.devices?.[k], k)}</div></article>`
    )
    .join('')
  return (
    (panel ? block('Printers', panel, btn('go farm', 'Open farm', 'link')) : '') +
    (problems.length
      ? block('Check the printer before continuing', problems.map(([k, j]) => queueRow(k, j)).join(''))
      : '') +
    (printRecords().length ? block('Check finished prints', printList()) : '')
  )
}
pages.farm = () => {
  const rows = jobs(),
    active = rows.filter(([, j]) => !['finished', 'cancelled', 'failed'].includes(j.phase))
  const logged = rows.filter(([, j]) => !active.some(([id]) => S.farm.queue.jobs[id] === j))
  return (
    title(
      'Farm',
      owner()
        ? (active.some(([, j]) => j.phase === 'queued') ? btn('sendReady', 'Send ready') : '') +
            btn('recordPrint new', 'Outside print') +
            btn('printer new', 'Add printer', 'primary', 'plus')
        : '',
      serviceOn('farm') ? 'Communication available' : 'Manual mode'
    ) +
    `<div class="flow"><div class="grid">${
      entries(S.farm.printers)
        .map(([k, p]) => printerCard(k, p))
        .join('') || empty('Add a printer for bed planning and queue tracking. Connections start off.')
    }</div>
  <div class="split"><div class="flow">${block('Queue', active.map(([id, j]) => queueRow(id, j, true)).join('') || empty('Add sliced files in a build’s Production tab.'), owner() && rows.length ? btn('bulkMove', 'Move selected') + btn('reflow', 'Reflow') + (S.farm.undo_token ? btn('undoQueue', 'Undo', 'link', 'undo') : '') : '')}
    ${block('Match prints', printList(), owner() && printRecords().length ? btn('matchGroup', 'Review matches') + btn('dismissPrints', 'Dismiss selected', 'link') : '')}
    ${block(
      'Job log',
      logged
        .reverse()
        .map(([id, j]) => queueRow(id, j))
        .join('') || '<p>No closed jobs.</p>',
      owner() ? btn('deliveries', 'Delivery log') : ''
    )}
  </div><div class="flow">${enabled('schedule', active.length > 0) ? block('Proposed schedule', '<div id="schedule"></div><p class="small">These times assume each bed is cleared before the next job. Reflow only moves queued work.</p>') : ''}
    ${block('Connection settings', '<p>Only enabled connections read status. The queue waits for you to send each file.</p>' + btn('go settings', 'Open Settings', 'link', 'sliders'))}
  </div></div></div>`
  )
}
function printerEditor(id) {
  const p = S.farm.printers[id]
  modal(
    p ? 'Edit printer' : 'New printer',
    field('name', 'Name', p?.name, 'text', 'required') +
      field('model', 'Machine profile', p?.model, 'text', 'required') +
      select('driver', 'Connection type', entries(driverLabel), p?.driver || 'manual', p ? 'disabled' : '') +
      `<div class="fields">${['width', 'depth', 'height', 'nozzle'].map((k) => field(k, nice(k) + ' (mm)', p?.[k] ?? (k === 'nozzle' ? 0.4 : 250), 'number', 'required step="any"')).join('')}</div>
    ${tick('maintenance', 'In maintenance', p?.maintenance) + tick('offline', 'Unavailable for routing', p?.offline) + area('notes', 'Service notes', p?.notes)}
    <p>Adding a printer saves a profile. Network access requires separate setup.</p>`,
    'Save printer',
    (d) =>
      farmAction({
        kind: 'printer',
        id: p ? id : null,
        printer: {
          ...p,
          ...d,
          width: +d.width,
          height: +d.height,
          depth: +d.depth,
          nozzle: +d.nozzle,
          maintenance: !!d.maintenance,
          offline: !!d.offline,
        },
      })
  )
}

function stage(build) {
  const meta = { build, base: S.version, request: uid() }
  let file,
    number = 0,
    report
  modal(
    'Add sliced file',
    select('printer', 'Printer', printers()) +
      field('file', 'G-code or binary G-code', '', 'file', 'accept=".gcode,.gco,.bgcode" required') +
      field('minutes', 'Estimated minutes', 60, 'number', 'required min=0 max=100000') +
      select('intent', 'When you send', [
        ['upload', 'Upload only'],
        ['start', 'Upload and start print'],
      ]) +
      '<div id="preview"></div><p>Adding a file only queues it. Each upload requires a separate confirmation.</p>',
    'Add to queue',
    async (d) => {
      if (!report || (file !== d.file && file?.name !== d.file?.name))
        throw Error('Wait for the selected file preview.')
      const data = new FormData()
      data.append('file', file)
      data.append(
        'meta',
        JSON.stringify({
          ...meta,
          printer: d.printer,
          minutes: +d.minutes,
          start: d.intent === 'start',
          binding: report.binding,
        })
      )
      busy++
      try {
        await api('toolpath/stage', data)
        await snapshot()
        closeModal()
        render()
        notice('Queued. The file has not been sent.')
      } finally {
        busy--
      }
    }
  )
  const input = $('dialog [name=file]'),
    node = $('#preview')
  const submit = $('dialog [type=submit]')
  submit.disabled = true
  input.onchange = async () => {
    const current = ++number
    file = input.files[0]
    report = null
    submit.disabled = true
    if (!file) {
      node.replaceChildren()
      return
    }
    node.textContent = 'Checking object names…'
    try {
      const data = new FormData()
      data.append('file', file)
      data.append('meta', JSON.stringify({ ...meta, printer: printers()[0][0], minutes: 0 }))
      const response = await api('toolpath/preview', data)
      if (current !== number || !node.isConnected) return
      if (response.version !== meta.base) throw Error('The plan changed. Reopen the queue sheet.')
      report = response.report
      const c = benchData(S.builds[build])
      node.innerHTML = `<p>${esc(nice(report.status))} · ${report.units.length} linked · ${grams(report.grams)}</p><p>${report.units.map((k) => esc(c.name(c.byId.get(k)))).join(', ') || 'No copies linked. Record inspection manually.'}</p>${report.unmatched.length ? '<p class="warn">Unmatched · ' + esc(report.unmatched.slice(0, 30).join(', ')) + '</p>' : ''}`
      submit.disabled = false
    } catch (e) {
      if (current === number) node.textContent = e.message
    }
  }
}
async function dispatch(id) {
  const j = S.farm.queue.jobs[id],
    p = S.farm.printers[j.printer]
  const info = await api('farm'),
    connection = info.devices[j.printer]
  if (!connection.enabled) throw Error('Enable Farm and configure this printer’s connection before sending.')
  if (!['moonraker', 'prusa_link'].includes(p.driver)) throw Error('Use manual handoff for this printer.')
  if (info.base !== S.version) throw Error('Reopen the queue to review the current file and printer.')
  modal(
    j.start ? 'Start a physical print?' : 'Upload this file?',
    `<p><strong>${esc(j.file.path)}</strong> to ${esc(p.name)} · ${esc(p.model)} · ${p.nozzle} mm</p>
    <p>${j.start ? 'The printer will start immediately. Check the bed, material and machine first.' : 'The printer will receive the file. It will wait for a separate start.'}</p>
    <p class="warn">${esc(info.suggestions[id]?.reason)}</p>
    ${tick('ready', 'I checked this printer and file', false, 'required')}`,
    j.start ? 'Upload and start print' : 'Upload only',
    async () => {
      busy++
      try {
        const r = await api('dispatch', {
          base: info.base,
          job: id,
          binding: connection.binding,
          start: j.start,
          confirm: true,
        })
        closeModal()
        notice(r.outcome)
      } finally {
        busy--
        await snapshot()
        render()
      }
    }
  )
}
function moveJobs(list) {
  if (!list.length) throw Error('Select queued files first.')
  modal(
    'Move queued files',
    select('printer', 'Destination', printers()) +
      '<p>Only compatible profiles move. The selected target stays pinned.</p>',
    'Move files',
    (d) => farmAction({ kind: 'move', jobs: list, printer: d.printer })
  )
}
function reviewPrint(id) {
  const e = S.farm.evidence[id]
  const builds = entries(S.builds).filter(([k, b]) => accept(b) && !b.archived && (!e.build || e.build === k))
  if (!builds.length) throw Error('Choose or reopen an accepted build first.')
  modal(
    'Match ' + e.name,
    select(
      'build',
      'Build',
      builds.map(([k, b]) => [k, accept(b).name]),
      e.build
    ) +
      '<p>Confirm which physical pieces came off the bed. Uncertain names start unchecked.</p><div id="matches" class="scroll"></div>',
    'Review pieces',
    async (d, f) => {
      const ids = new FormData(f).getAll('unit')
      if (!ids.length) throw Error('Select the pieces you can identify.')
      await go('build', d.build, 'bench')
      inspect(ids, null, id)
    }
  )
  const input = $('dialog [name=build]')
  input.onchange = () => {
    const b = S.builds[input.value],
      c = benchData(b)
    const choices = b.pieces.filter((u) => !verified(u) && (!e.units.length || e.units.includes(u.id)))
    const fold = (s) => s.toLowerCase().replace(/[^a-z0-9]/g, '')
    $('#matches').innerHTML =
      choices
        .map((u) => {
          const exact = !e.failed && (e.units.includes(u.id) || e.name.includes('__' + u.id + '.'))
          const likely = fold(e.name).includes(fold(c.parts.get(u.part).name))
          return tick(
            'unit',
            c.name(u) + ' · ' + (exact ? 'Exact' : likely ? 'Likely' : 'No suggestion'),
            exact,
            `value="${u.id}"`
          )
        })
        .join('') || empty('No outstanding linked copies. Dismiss this record after reviewing it.')
  }
  input.onchange()
}
function reflow() {
  return api('farm').then(({ suggestions, base }) => {
    const moves = {}
    for (const [k, s] of entries(suggestions)) if (s.printer) moves[k] = s.printer
    modal(
      'Review reflow',
      `<div class="row">${btn('close', 'Keep the plan', 'primary', '', 'autofocus')}${badge(entries(moves).length + ' moves')}</div>${entries(
        suggestions
      )
        .map(([k, v]) => {
          const j = S.farm.queue.jobs[k],
            from = S.farm.printers[j.printer].name
          return `<div class="entry"><strong>${esc(j.file.path)}</strong><p>${esc(from)} ${v.printer ? ' → ' + esc(S.farm.printers[v.printer].name) : ' · stays'} · ${esc(v.reason)}</p></div>`
        })
        .join('')}${schedule(suggestions)}`,
      entries(moves).length ? 'Apply moves' : '',
      () => commit({ op: 'farm', action: { kind: 'reflow', moves } }, null, base),
      true
    )
  })
}
function connectionSettings() {
  return block(
    'Connections',
    `<p>Services are optional and require separate setup. Printer communication never starts a queued job automatically.</p>
    <div class="row">${btn('service farm', serviceOn('farm') ? 'Disable Farm' : 'Enable Farm') + btn('go farm', 'Printers', 'link', 'farm')}</div>
    <div class="row">${btn('alerts', local.notify ? 'Disable bed alerts' : 'Enable bed alerts')}<small>Only while this window is open</small></div>${optionalServices()}`
  )
}
Object.assign(actions, {
  printer: printerEditor,
  stage,
  dispatch,
  reflow,
  match: reviewPrint,
  service: (name) => {
    const active = new Set(S.settings.integrations)
    if (!active.delete(name)) active.add(name)
    return commit({ op: 'settings', settings: { ...S.settings, integrations: [...active] } })
  },
  connect: (id) => {
    if (!serviceOn('farm')) {
      modal('Communication is off', btn('go settings', 'Open Settings'))
      return
    }
    const p = S.farm.printers[id]
    modal(
      'Connect ' + p.name,
      field(
        'endpoint',
        'Local address including protocol and port',
        '',
        'url',
        'required placeholder="http://192.168.1.10:7125"'
      ) +
        (p.driver === 'prusa_link' ? field('user', 'Digest username (leave blank for API key)') : '') +
        (p.driver === 'home_assistant'
          ? field('serial', 'Printer entity ID', '', 'text', 'required placeholder="sensor.printer_state"')
          : '') +
        (p.driver === 'bambu'
          ? field('serial', 'Serial', '', 'text', 'required') +
            area('certificate', 'Trusted LAN CA certificate (PEM)', '', 'required')
          : '') +
        field(
          'secret',
          p.driver === 'bambu'
            ? 'LAN access code'
            : p.driver === 'home_assistant'
              ? 'Long-lived access token'
              : 'API key or password',
          '',
          'password',
          'autocomplete="off"'
        ) +
        '<p>Use only a trusted local network. HTTP transmits data without encryption. Saved credentials stay on this host. A blank key keeps the previous key at the same address.</p>' +
        btn('disablePrinter ' + id, 'Disable communication', 'danger'),
      'Save and enable',
      async (d) => {
        await api('connect/' + id, { ...d, enabled: true })
        closeModal()
        await refreshFarm()
        notice('Communication enabled.')
      }
    )
  },
  disablePrinter: async (id) => {
    await api('connect/' + id, { enabled: false })
    closeModal()
    await refreshFarm()
    notice('Communication disabled.')
  },
  bedCheck: async (id, observed, choice) => {
    await api('bed/' + id, { observed, clear: choice === 'clear' })
    await refreshFarm()
    notice(
      choice === 'clear' ? 'Bed confirmed clear. Print progress is unchanged.' : 'Check this bed before printing.'
    )
  },
  refreshPrinter: async (id) => {
    try {
      await api('status/' + id, {})
    } finally {
      await refreshFarm()
    }
  },
  slots: (id) => {
    const p = S.farm.printers[id],
      slots = Object.keys(p.slots)
    if (!slots.length) slots.push('1')
    const fields = (n) =>
      select(
        'slot' + n,
        'Slot ' + n,
        [['', 'Unknown'], ...entries(S.stock.spools).map(([k, s]) => [k, s.label + ' · ' + s.material])],
        p.slots[n]
      )
    modal(
      'Loaded slots',
      `<div class="fields" id="slots">${slots.map(fields).join('')}</div>${btn('addSlot', 'Add slot', 'link', 'plus')}`,
      'Save slots',
      (d) =>
        farmAction({
          kind: 'printer',
          id,
          printer: { ...p, slots: Object.fromEntries(entries(d).map(([k, v]) => [k.slice(4), v || null])) },
        })
    )
    actions.addSlot = () => {
      const n = String(slots.length + 1)
      slots.push(n)
      $('#slots').insertAdjacentHTML('beforeend', fields(n))
    }
  },
  mapSlots: (id) => {
    const p = S.farm.printers[id],
      roles = [...new Set(accept(S.builds[key]).parts.map((a) => a.role))],
      map = S.farm.mapping[key]?.[id] || {}
    modal(
      'Map roles on ' + p.name,
      roles
        .map((r, i) =>
          select(
            'r' + i,
            r || 'Unassigned',
            [
              ['', 'No assignment'],
              ...entries(p.slots)
                .filter(([, v]) => v)
                .map(([s, v]) => [s, s + ' · ' + S.stock.spools[v].label]),
            ],
            map[r]
          )
        )
        .join(''),
      'Save slot choices',
      (d) =>
        farmAction({
          kind: 'map_slots',
          build: key,
          printer: id,
          roles: Object.fromEntries(roles.map((r, i) => [r, d['r' + i]]).filter(([, v]) => v)),
        })
    )
  },
  orderJob: (job, i, dir) => farmAction({ kind: 'order', job, position: +i + (dir === 'up' ? -1 : 1) }),
  pinJob: (job) => farmAction({ kind: 'lock', job, locked: !S.farm.queue.jobs[job].locked }),
  cancelJob: (job) => farmAction({ kind: 'cancel', job }),
  requeue: (job) => farmAction({ kind: 'requeue', job, printer: null }),
  undoQueue: () => farmAction({ kind: 'undo_queue', receipt: S.farm.undo_token }),
  moveJob: (id) => moveJobs([id]),
  bulkMove: () => moveJobs($$('[name=moveJob]:checked').map((n) => n.value)),
  reconcile: (id) => {
    const j = S.farm.queue.jobs[id]
    modal(
      'Resolve unknown outcome',
      `<p>Check ${esc(S.farm.printers[j.printer].name)} for ${esc(j.file.path)} and its job history first. No file will be sent by this action.</p>${select(
        'answer',
        'What did you find?',
        [
          ['', 'Choose'],
          ['yes', 'Printer received the upload'],
          ['no', 'Printer did not receive it'],
        ],
        '',
        'required'
      )}`,
      'Record outcome',
      async (d) => {
        await api('reconcile', { base: S.version, job: id, attempt: j.attempt, sent: d.answer === 'yes' })
        await snapshot()
        closeModal()
        render()
        notice('Recorded your observation. No request was sent to the printer.')
      }
    )
  },
  finishJob: (job) =>
    modal(
      'Record print outcome',
      select('outcome', 'Outcome', ['Finished', 'Failed']) +
        field('grams', 'Measured weight in grams (optional)', '', 'number', 'step="any" min="0.001"') +
        '<p>Verify the actual pieces separately.</p>',
      'Record',
      (d) =>
        farmAction({ kind: 'finish', job, failed: d.outcome === 'Failed', measured: d.grams ? +d.grams : null })
    ),
  recordPrint: (k) =>
    modal(
      'Outside print',
      field('name', 'Print or file name', '', 'text', 'required') +
        select(
          'build',
          'Build',
          [
            ['', 'Match later'],
            ...entries(S.builds)
              .filter(([, b]) => accept(b) && !b.archived)
              .map(([id, b]) => [id, accept(b).name]),
          ],
          k
        ) +
        select('printer', 'Printer', [['', 'Other'], ...printers()]) +
        tick('failed', 'Failed print'),
      'Record print',
      (d) =>
        farmAction({
          kind: 'evidence',
          name: d.name,
          build: d.build || null,
          printer: d.printer || null,
          units: [],
          failed: !!d.failed,
          grams: null,
        })
    ),
  dismissPrints: async () => {
    const ids = $$('[name=dismiss]:checked').map((n) => n.value)
    const r = await farmAction({ kind: 'dismiss', ids })
    notice(r.message, btn('undoDismiss ' + r.id, 'Undo dismissals', 'link', 'undo'))
  },
  undoDismiss: (receipt) => farmAction({ kind: 'undo_dismiss', receipt }),
})
setInterval(() => {
  if (me && (view === 'farm' || view === 'today' || local.notify) && !dialog.open && !busy)
    refreshFarm().catch(fail)
}, 30000)

actions.matchGroup = () => {
  const request = uid(),
    base = S.version
  const all = printRecords(),
    references = new Map(),
    ids = []
  for (const [, e] of all) for (const id of e.units) references.set(id, (references.get(id) || 0) + 1)
  const cache = new Map()
  const review = all.map(([id, e]) => {
    const b = S.builds[e.build]
    if (b && !cache.has(b)) cache.set(b, benchData(b))
    const c = cache.get(b),
      units = e.units.map((k) => c?.byId.get(k))
    const exact =
      b &&
      !b.archived &&
      !e.failed &&
      units.length &&
      units.every((u) => u && !verified(u) && references.get(u.id) === 1)
    const norm = (s) => s.toLowerCase().replace(/[^a-z0-9]/g, '')
    const likely = c && [...c.parts.values()].some((a) => norm(a.name) && norm(e.name).includes(norm(a.name)))
    if (exact) ids.push(id)
    const summary = exact ? units.map((u) => c.name(u)).join(' · ') : 'Review this print individually.'
    return `<article class="entry"><div class="row"><strong class="grow">${esc(e.name)}</strong>${badge(exact ? 'Exact' : likely ? 'Likely' : 'No suggestion', exact ? 'ok' : '')}</div>
      <p>${esc(accept(b)?.name)} ${esc(summary)}</p>${exact ? tick('verifiedPrint', 'All listed pieces are good', ids.length <= 100, `value="${id}"`) : btn('match ' + id, 'Inspect separately', 'link')}</article>`
  })
  modal(
    'Review finished prints',
    '<p>Check the pieces on each bed. Only complete, distinct matches start checked. Use Inspect for partial or failed prints.</p>' +
      (ids.length
        ? btn('clearMatches', 'Clear selection', 'link') + btn('exactMatches', 'Select exact matches', 'link')
        : '') +
      review.join(''),
    ids.length ? 'Confirm selected prints' : '',
    async (_, form) => {
      const prints = new FormData(form).getAll('verifiedPrint')
      const r = await api('inspections', { base, request, prints, confirm: true })
      await snapshot()
      closeModal()
      render()
      notice(r.confirmed + ' prints verified. Reverse individual inspections from History.')
    },
    true
  )
}
actions.clearMatches = () => $$('[name=verifiedPrint]').forEach((t) => (t.checked = false))
actions.exactMatches = () => $$('[name=verifiedPrint]').forEach((t, i) => (t.checked = i < 100))
function observeStatus(old, current) {
  if (!local.notify || !old || !window.Notification || Notification.permission !== 'granted') return
  for (const [k, d] of entries(current.devices)) {
    const before = old.devices[k]?.status?.state?.toLowerCase(),
      now = d.status?.state?.toLowerCase()
    if (
      d.enabled &&
      ['printing', 'running', 'busy'].includes(before) &&
      ['complete', 'finished', 'error', 'failed', 'paused', 'idle', 'standby'].includes(now)
    ) {
      new Notification('Print Partner', {
        body: S.farm.printers[k].name + ' · ' + nice(now) + '. Check the bed.',
        tag: 'bed-' + k,
      })
    }
  }
}
actions.alerts = async () => {
  if (!('Notification' in window)) throw Error('Browser notifications are unavailable here.')
  if (!local.notify && (await Notification.requestPermission()) !== 'granted')
    throw Error('Allow notifications in the browser first.')
  local.notify = !local.notify
  localStorage.setItem('bedAlerts', local.notify ? 'yes' : 'no')
  if (local.notify) await refreshFarm()
  render()
}

actions.sendReady = async () => {
  const info = await api('farm'),
    seen = new Set()
  if (info.base !== S.version) throw Error('The queue changed. Reopen it before reviewing.')
  const ready = jobs().filter(([, j]) => {
    if (j.phase !== 'queued' || seen.has(j.printer)) return false
    seen.add(j.printer)
    const p = S.farm.printers[j.printer]
    return (
      info.devices[j.printer]?.enabled &&
      !p.maintenance &&
      !p.offline &&
      ['moonraker', 'prusa_link'].includes(p.driver) &&
      !jobs().some(
        ([, other]) =>
          other.printer === j.printer && (other.phase === 'unknown' || (other.phase === 'sent' && other.start))
      )
    )
  })
  const body = ready
    .map(
      ([
        id,
        j,
      ]) => `<article class="entry">${tick('job', S.farm.printers[j.printer].name + ' · ' + j.file.path, false, `value="${id}"`)}
    <p>${j.start ? badge('Starts immediately', 'warn') : badge('Upload only')} ${esc(info.suggestions[id]?.reason)}</p></article>`
    )
    .join('')
  modal(
    'Send ready files',
    `<p>Check each bed, material and file first. Choose up to one file per printer. A change or uncertain result stops this group.</p>${body || empty('No connected target is ready for a new request.')}`,
    ready.length ? 'Send selected files' : '',
    async (_, f) => {
      const selected = new Set(new FormData(f).getAll('job'))
      if (!selected.size) throw Error('Confirm the files you want to send.')
      busy++
      let base = info.base
      const report = []
      try {
        for (const [id, j] of ready.filter(([k]) => selected.has(k))) {
          const r = await api('dispatch', {
            base,
            job: id,
            start: j.start,
            binding: info.devices[j.printer].binding,
            confirm: true,
          })
          report.push(S.farm.printers[j.printer].name + ' · ' + r.outcome)
          await snapshot()
          if (S.version !== base + 2 || S.farm.queue.jobs[id].phase !== 'sent') break
          base = S.version
        }
        modal(
          'Send results',
          report.map((v) => `<p>${esc(v)}</p>`).join('') +
            `<p>${selected.size - report.length} left untouched.</p>`
        )
      } finally {
        busy--
        await snapshot()
        render()
      }
    }
  )
}
