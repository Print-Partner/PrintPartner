const serviceOn = (name) => S.settings.integrations.includes(name)
async function farmAction(action) {
  const anchor = action.job || action.jobs?.[0] || document.activeElement.closest('[data-job]')?.dataset.job
  const receipt = await commit({ op: 'farm', action })
  const id = action.kind === 'requeue' ? receipt.id : anchor
  if (view === 'farm' && id) ($('[data-job="' + CSS.escape(id) + '"]') || $('[data-job]'))?.focus()
  return receipt
}
const printers = () => entries(S.farm.printers).map(([k, p]) => [k, p.name])
const supportsUpload = (id) => ['moonraker', 'prusa_link'].includes(S.farm.printers[id]?.driver)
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
function farmUnavailable(reason) {
  const panel = $('#activityResults') || $('#cameraControls')
  if (!panel) return
  local.activityRequest = null
  if ($('#exportActivity')) $('#exportActivity').disabled = true
  stopCameras()
  for (const tile of $$('#cameraGrid [data-camera]')) resetTile(tile, reason)
  panel.innerHTML = empty(reason, offline ? '' : btn('reload', 'Refresh workshop'))
}
async function refreshFarm() {
  if (offline) return farmUnavailable('Workshop offline')
  const existing = epoch
  let report
  try {
    report = await api('farm')
  } catch (err) {
    if (existing !== epoch || offline || !S) return
    farmUnavailable('Printer status unavailable.')
    throw err
  }
  if (existing !== epoch || !S || offline) return
  if (report.base !== S.version) return farmUnavailable('The workshop changed.')
  observeStatus(local.farm, report)
  local.farm = report
  renderObservations(report)
  for (const [k, data] of entries(report.devices)) {
    const node = $('[data-status="' + CSS.escape(k) + '"]')
    if (node) node.innerHTML = printerStatus(data, k)
  }
  const pane = $('#schedule')
  if (pane && report.base === S.version) pane.innerHTML = schedule(report.suggestions)
  if (view === 'all_production') updateWorkReport(report)
  if (view === 'farm' && key === 'activity') await loadActivity()
  if (view === 'farm' && key === 'cameras') syncCameraTiles()
}
function printerStatus(d, id) {
  const service = values(d?.watch?.service || {})
  const due = service.filter((r) => r.due)
  const prior = lastGeneralService(id)
  const dated = prior?.next && prior.next <= today()
  const overdue = due.some((r) => r.overdue) || (dated && prior.next < today())
  const count = due.length + Number(!!dated)
  const label = overdue ? 'Service overdue' : 'Service due'
  return (
    liveReading(d, id) +
    (count
      ? `<div class="row">${badge(label + ' · ' + count, 'warn')}${owner() && view === 'today' ? btn('maintenance ' + id, 'Review service', 'link') : ''}</div>`
      : '')
  )
}
function signalLabel(s) {
  return `${s.source === 'Hms' ? 'Bambu HMS' : s.source === 'PrintError' ? 'Bambu' : s.source} · ${s.code}`
}
function liveReading(d, id) {
  if (d?.unavailable) return badge('Unlock or replace the saved connection', 'warn')
  if (!d?.enabled) return badge(d?.configured ? 'Communication off' : 'Manual')
  const s = d.status
  if (!s) return badge('Awaiting status')
  const partial = s.job_detail_unavailable || s.hms_reported === false || s.error_reported === false
  const info = [
    s.percent != null ? Math.round(s.percent) + '%' : '',
    s.file,
    s.job_detail_unavailable ? 'Job details unavailable' : '',
    s.hms_reported === false ? 'HMS not reported' : '',
    s.error_reported === false ? 'Print error status unavailable' : '',
    s.bed != null ? 'Bed ' + s.bed + ' °C' : '',
    s.nozzle != null ? 'Nozzle ' + s.nozzle + ' °C' : '',
  ].filter(Boolean)
  return `<div class="row">${d.watch.unread ? badge(plural(d.watch.unread, 'alert'), 'warn') : ''}${badge(s.state, s.state === 'unreachable' || partial || d.watch.signals.length ? 'warn' : 'ok')} ${esc(info.join(' · '))}</div><p class="small">${date(s.at * 1000)}</p>
    ${d.watch.signals.map((signal) => `<p class="warn">${esc(signal.message)} · ${esc(signalLabel(signal))}</p>`).join('')}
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
    <div class="row">${S.farm.rooms[id] ? badge(S.farm.rooms[id]) : ''}${lastGeneralService(id)?.next ? badge('Service ' + lastGeneralService(id).next) : ''}</div><div data-status="${id}">${printerStatus(status, id)}</div>
    ${p.maintenance ? badge('Maintenance', 'warn') : p.offline ? badge('Offline', 'warn') : ''}${p.notes ? `<p class="text">${esc(p.notes)}</p>` : ''}
    <p class="small">${
      entries(p.slots)
        .map(([k, v]) => esc(k + ' · ' + (S.stock.spools[v]?.label || 'unknown')))
        .join(' / ') || 'No slot assignments'
    }</p>
    <div class="row">${owner() ? btn('slots ' + id, 'Loaded slots') + choices + btn('watch ' + id, 'Activity') + btn('maintenance ' + id, 'Service') : ''}</div>`,
    buttons
  )
}
function queueGrid(active) {
  if (!active.length) return empty('Add sliced files in a build’s Production tab.')
  const opts = new Map(active.map(([, j]) => [j.build, accept(S.builds[j.build])]))
  return (
    select('queueFilter', 'Filter by build, kit or order', [
      ['', 'All queued work'],
      ...Array.from(opts, ([id, p]) => [id, [p.name, p.kit, p.order.number].filter(Boolean).join(' · ')]),
    ]) +
    `<div role="grid" aria-label="Print queue" aria-colcount="1">${active.map(([id, j]) => `<div role="row" data-queue-build="${j.build}"><div role="gridcell">${queueRow(id, j, true)}</div></div>`).join('')}</div>`
  )
}
document.addEventListener('change', (e) => {
  if (!e.target.matches('[name=queueFilter]')) return
  for (const row of $$('[data-queue-build]')) {
    row.hidden = !!e.target.value && row.dataset.queueBuild !== e.target.value
    const choice = row.querySelector('[name=moveJob]')
    if (row.hidden && choice) choice.checked = false
  }
})
function queueRow(id, j, full = false) {
  const name = accept(S.builds[j.build]).name,
    printer = S.farm.printers[j.printer]
  const pending = j.phase === 'queued'
  const manual = (pending || j.phase === 'cancelled') && !supportsUpload(j.printer)
  const siblings = jobs().filter(([, job]) => job.printer === j.printer && job.phase === 'queued')
  const pos = siblings.findIndex(([k]) => k === id)
  const linked = benchData(S.builds[j.build])
  const warning = local.farm?.suggestions?.[id]
  const change = owner()
    ? pending
      ? (manual
          ? btn('downloadJob ' + id, 'Download file', 'primary', 'download')
          : btn('dispatch ' + id, 'Send now', 'primary', 'arrow')) +
        btn('moveJob ' + id, 'Move') +
        btn('targets ' + id, 'Compare') +
        btn('pinJob ' + id, j.locked ? 'Unpin' : 'Pin') +
        arrows('orderJob ' + id + ' ' + pos, pos, siblings.length) +
        btn('cancelJob ' + id, 'Remove', 'danger')
      : j.phase === 'unknown'
        ? btn('reconcile ' + id, 'Reconcile', 'outline', 'checked')
        : j.phase === 'sent'
          ? btn('finishJob ' + id, 'Record outcome')
          : btn('requeue ' + id, 'Requeue')
    : ''
  return `<article data-job="${id}" tabindex="0" class="entry" aria-label="${esc(j.file.path + ' · ' + statusWord[j.phase])}"><div class="row">${pending && full && owner() ? tick('moveJob', '', false, `value="${id}" aria-label="Select ${esc(j.file.path)}"`) : ''}
    <div class="grow"><strong>${esc(j.file.path)}</strong><p>${esc(name)} · ${esc(printer.name)} · ${manual ? 'Manual handoff' : j.start ? 'Upload and start' : 'Upload only'}</p>
    ${pending && manual ? '<p class="small">Use the printer’s own controls. After handoff, remove this entry from the queue.</p>' : ''}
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
    '<div id="recognition"></div>' +
    (panel ? block('Printers', panel, btn('go farm', 'Open farm', 'link')) : '') +
    (problems.length
      ? block('Check the printer before continuing', problems.map(([k, j]) => queueRow(k, j)).join(''))
      : '') +
    (printRecords().length
      ? block(
          'Check finished prints',
          printList(),
          owner()
            ? btn('matchGroup', 'Review matches') + btn('dismissPrints', 'Dismiss selected', 'link')
            : ''
        )
      : '')
  )
}
pages.farm = () => {
  const mode = farmModes().find(([name]) => name === key)
  if (key && mode)
    return title(mode[1], btn('go farm', 'Back to farm', 'outline'), 'Farm') + farmNavigation() + mode[2]()
  const rows = jobs(),
    active = rows.filter(([, j]) => !['finished', 'cancelled', 'failed'].includes(j.phase))
  const logged = rows.filter(([, j]) => !active.some(([id]) => S.farm.queue.jobs[id] === j))
  return (
    title(
      'Farm',
      owner()
        ? (active.some(([, j]) => j.phase === 'queued' && supportsUpload(j.printer))
            ? btn('sendReady', 'Send ready')
            : '') +
            btn('recordPrint new', 'Outside print') +
            btn('findPrinter all', 'Find all printers', 'outline', 'search') +
            btn('printer new', 'Add printer', 'primary', 'plus')
        : '',
      serviceOn('farm') ? 'Communication available' : 'Manual mode'
    ) +
    farmNavigation() +
    `<div class="flow"><div id="recognition"></div><div class="grid">${
      entries(S.farm.printers)
        .map(([k, p]) => printerCard(k, p))
        .join('') || empty('Add a printer for bed planning and queue tracking. Connections start off.')
    }</div>
  <div class="split"><div class="flow">${block('Queue', queueGrid(active), owner() && rows.length ? btn('bulkMove', 'Move selected') + btn('reflow', 'Reflow') + (S.farm.undo_token ? btn('undoQueue', 'Undo', 'link', 'undo') : '') : '')}
    ${queueChanges()}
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
    ${block('Connection settings', '<p>Only enabled connections read status. The queue waits for you to send each file.</p>' + (owner() && serviceOn('farm') ? btn('findPrinter one', 'Find by name or address', 'link', 'search') : '') + btn('go settings', 'Open Settings', 'link', 'sliders'))}
  </div></div></div>`
  )
}
function printerEditor(id, setup) {
  const prior = S.farm.printers[id]
  const p = prior || setup?.profile
  const volumes = setup?.volumes
  modal(
    prior ? 'Edit printer' : setup ? 'Review printer' : 'New printer',
    (setup
      ? `<div class="small"><strong>${esc(driverLabel[p.driver])}</strong> · ${esc(setup.endpoint)}<p>Confirm the model, usable bed size and nozzle. Saving this profile leaves communication off. Choose how to save the address next.</p></div>`
      : '') +
      field('name', 'Name', p?.name, 'text', 'required maxlength="96"') +
      field('model', 'Machine profile', p?.model, 'text', 'required maxlength="96"') +
      (setup
        ? ''
        : select(
            'driver',
            'Connection type',
            entries(driverLabel),
            p?.driver || 'manual',
            prior ? 'disabled' : ''
          )) +
      (volumes
        ? `<label class="field">Planning volume<select id="planningVolume">${opts(
            volumes.map(({ id, label }) => [id, label]),
            volumes[0].id
          )}<option value="custom" disabled>Custom dimensions</option></select></label>`
        : '') +
      `<div class="fields printerSize">${['width', 'depth', 'height', 'nozzle'].map((k) => field(k, nice(k) + ' (mm)', p?.[k] ?? (k === 'nozzle' ? 0.4 : setup ? '' : 250), 'number', k === 'nozzle' ? 'required step="any" min="0.05" max="5"' : 'required min="10" max="5000"')).join('')}</div>
    ${tick('maintenance', 'In maintenance', p?.maintenance) + tick('offline', 'Unavailable for routing', p?.offline) + area('notes', 'Service notes', p?.notes)}
    ${!setup && !prior ? '<p>Adding a printer saves a profile. Network access requires separate setup.</p>' : ''}`,
    'Save printer',
    async (d) => {
      const receipt = await farmAction({
        kind: 'printer',
        id: prior ? id : null,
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
      if (setup) await openConnection(receipt.id, setup.endpoint)
    }
  )
  if (volumes) {
    const choice = $('#planningVolume')
    const fields = choice.form.elements
    const axes = ['width', 'depth', 'height']
    choice.onchange = () => {
      const preset = volumes.find((v) => v.id === choice.value)
      for (const k of axes) fields[k].value = preset[k]
    }
    for (const axis of axes)
      fields[axis].oninput = () => {
        choice.value =
          volumes.find((v) => axes.every((k) => fields[k].valueAsNumber === v[k]))?.id ?? 'custom'
      }
  }
}

function stage(build, preferred) {
  const bed = typeof preferred === 'string' ? preferred : ''
  const meta = { build, base: S.version, request: uid() }
  let file,
    number = 0,
    report
  modal(
    'Add sliced file',
    select('printer', 'Printer', printers(), bed) +
      '<p class="warn" id="differentPrinter" hidden>This printer differs from the plate. Check the bed, nozzle and G-code before queuing.</p>' +
      '<div class="toolpath-picker"><label class="button outline"><span id="pickText">Choose sliced file</span><input type="file" name="file" accept=".gcode,.gco,.bgcode" required aria-describedby="pickedName"></label><span id="pickedName" aria-live="polite">G-code or binary G-code</span></div>' +
      field('minutes', 'Estimated minutes', 60, 'number', 'required min=0 max=100000') +
      select('intent', 'When you send', [
        ['upload', 'Upload only'],
        ['start', 'Upload and start print'],
      ]) +
      '<div id="preview"></div><p id="queueHint" aria-live="polite"></p>',
    'Add to queue',
    async (d) => {
      if (!report || file !== input.files[0]) throw Error('Wait for the selected file preview.')
      const data = new FormData()
      data.append('file', file)
      data.append(
        'meta',
        JSON.stringify({
          ...meta,
          printer: d.printer,
          minutes: +d.minutes,
          start: supportsUpload(d.printer) && d.intent === 'start',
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
  const target = $('dialog [name=printer]')
  const intent = $('dialog [name=intent]')
  target.onchange = () => {
    $('#differentPrinter').hidden = !bed || target.value === bed
    const manual = !supportsUpload(target.value)
    intent.closest('label').hidden = manual
    intent.disabled = manual
    if (manual) intent.value = 'upload'
    $('#queueHint').textContent = manual
      ? 'Manual handoff. Download the queued file and use the printer’s own controls. Print Partner cannot send to this printer.'
      : 'Adding a file only queues it. Each upload requires a separate confirmation.'
  }
  target.onchange()
  const input = $('dialog [name=file]'),
    node = $('#preview')
  const submit = $('dialog [type=submit]')
  submit.disabled = true
  input.onchange = async () => {
    const current = ++number
    file = input.files[0]
    $('#pickText').textContent = file ? 'Change sliced file' : 'Choose sliced file'
    $('#pickedName').textContent = file?.name || 'G-code or binary G-code'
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
      data.append('meta', JSON.stringify({ ...meta, printer: target.value, minutes: 0 }))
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
  if (!supportsUpload(j.printer)) throw Error('Use manual handoff for this printer.')
  if (info.base !== S.version) throw Error('Reopen the queue to review the current file and printer.')
  if (j.start && !connection.status?.clear) {
    const current = await api('status/' + j.printer, {})
    if (!current.can_check) throw Error('Printer is busy or needs attention. No file sent.')
    modal(
      'Check the bed',
      `<p>Check that the bed on <strong>${esc(p.name)}</strong> is empty and ready before starting ${esc(j.file.path)}.</p>`,
      'Confirm clear bed',
      async () => {
        await api('bed/' + j.printer, { observed: current.observed, clear: true })
        closeModal()
        await dispatch(id)
      }
    )
    return
  }
  modal(
    j.start ? 'Start a physical print?' : 'Upload this file?',
    `<p><strong>${esc(j.file.path)}</strong> to ${esc(p.name)} · ${esc(p.model)} · ${p.nozzle} mm</p>
    <p>${j.start ? 'The printer will start immediately. Check the bed, material and machine first.' : 'The printer will receive the file. It will wait for a separate start.'}</p>
    <p class="warn">${esc(info.suggestions[id]?.reason)}</p>
    ${tick('ready', 'I checked this printer and file', false, 'required')}`,
    j.start ? 'Hold to start print' : 'Upload only',
    async () => {
      busy++
      try {
        const r = await api('dispatch', {
          base: info.base,
          job: id,
          binding: connection.binding,
          observed: connection.status?.observed,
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
  if (j.start) requireHold()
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
    if (base !== S.version) throw Error('The queue changed. Refresh and review Reflow again.')
    const moves = {}
    for (const [k, s] of entries(suggestions)) if (s.printer) moves[k] = s.printer
    modal(
      'Review reflow',
      `<div class="row">${btn('close', 'Keep the plan', 'primary', '', 'autofocus')}${badge(entries(moves).length + ' moves')}</div><p>Only queued files move. Pinned or incompatible files stay. Undo is available until the next queue or printer change.</p>${entries(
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
  printer: (id) => printerEditor(id),
  stage,
  dispatch,
  downloadJob: async (id) => {
    const { file } = S.farm.queue.jobs[id]
    const response = await api('file/' + file.hash, undefined, true)
    downloadBlob(await response.blob(), file.path)
  },
  reflow,
  match: reviewPrint,
  service: (name) => {
    const active = new Set(S.settings.integrations)
    if (!active.delete(name)) active.add(name)
    return commit({ op: 'settings', settings: { ...S.settings, integrations: [...active] } })
  },
  connect: (id) => openConnection(id),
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
      choice === 'clear'
        ? 'Bed confirmed clear. Print progress is unchanged.'
        : 'Check this bed before printing.'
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
        farmAction({
          kind: 'finish',
          job,
          failed: d.outcome === 'Failed',
          measured: d.grams ? +d.grams : null,
        })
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
  if (
    me &&
    (view === 'farm' || view === 'all_production' || view === 'today' || local.notify) &&
    !dialog.open &&
    !busy
  )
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
    const a = d.watch.recent
    if (d.enabled && a && old.devices[k]?.watch.recent?.id !== a.id && !a.quiet && !a.seen) {
      const alert = new Notification('Print Partner', {
        body: S.farm.printers[k].name + ' · ' + a.message,
        tag: 'bed-' + k,
      })
      alert.onclick = () => {
        window.focus()
        alert.close()
        if (me && !dialog.open && !busy) act(null, () => go('today'))
      }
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
      info.devices[j.printer].status?.can_check &&
      info.devices[j.printer].status.clear &&
      !p.maintenance &&
      !p.offline &&
      supportsUpload(j.printer) &&
      !jobs().some(
        ([, other]) =>
          other.printer === j.printer &&
          (other.phase === 'unknown' || (other.phase === 'sent' && other.start))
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
    `<p>Check each bed, material and file first. Choose up to one file per printer. A change or uncertain result stops this group.</p>${body || empty('Refresh each printer and confirm a clear bed first. No connected target is ready.')}`,
    ready.length ? 'Send selected files' : '',
    async (_, f) => {
      const selected = new Set(new FormData(f).getAll('job'))
      if (!selected.size) throw Error('Confirm the files you want to send.')
      busy++
      let base = info.base
      const report = []
      try {
        for (const [id, j] of ready.filter(([k]) => selected.has(k))) {
          const label = S.farm.printers[j.printer].name
          try {
            const r = await api('dispatch', {
              base,
              job: id,
              start: j.start,
              binding: info.devices[j.printer].binding,
              observed: info.devices[j.printer].status.observed,
              confirm: true,
            })
            report.push(label + ' · ' + r.outcome)
          } catch (e) {
            report.push(
              label + ' · Stopped. ' + e.message + ' Check the queue and printer before any further action.'
            )
            break
          }
          await snapshot().catch((e) => {
            report[report.length - 1] += ' · Could not refresh. ' + e.message
          })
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
  if (ready.some(([, j]) => j.start))
    requireHold(() => $$('dialog input[name=job]:checked').some((n) => S.farm.queue.jobs[n.value]?.start))
}

function requireHold(needed = () => true) {
  const button = $('dialog button[type=submit]'),
    form = button.form,
    original = submit,
    plain = button.textContent
  const hint = document.createElement('p')
  hint.className = 'small'
  hint.setAttribute('role', 'status')
  button.before(hint)
  let held,
    approved = false
  const reset = () => {
    held = null
    button.classList.remove('holding')
    button.textContent = needed() ? 'Hold to start print' : plain
    hint.textContent = needed() ? 'Hold for one second, then release. Use a pointer, Space or Enter.' : ''
  }
  reset()
  submit = (data, f) => {
    if (needed() && !approved) throw Error('Hold to confirm the physical start.')
    approved = false
    return original(data, f)
  }
  const begin = (e, id) => {
    if (!needed() || held || !e.isTrusted || form.dataset.busy) return
    if (!form.reportValidity()) return
    held = { id, at: performance.now() }
    button.classList.add('holding')
    hint.textContent = 'Keep holding until the bar fills, then release.'
  }
  const end = (id) => {
    if (!held || held.id !== id || !button.isConnected || !dialog.open) return
    const enough = performance.now() - held.at >= 1000
    reset()
    if (!enough) {
      hint.textContent = 'Released early. Nothing was sent. Hold for one second.'
      return
    }
    approved = true
    form.requestSubmit(button)
    approved = false
  }
  form.addEventListener('change', reset)
  button.onpointerdown = (e) => {
    if (e.isPrimary && e.button === 0) begin(e, e.pointerId)
  }
  button.onpointerup = (e) => {
    const r = button.getBoundingClientRect()
    if (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom) reset()
    else end(e.pointerId)
  }
  button.onpointercancel = button.onpointerleave = button.onblur = reset
  button.onkeydown = (e) => {
    if (needed() && ['Enter', ' '].includes(e.key)) {
      e.preventDefault()
      if (!e.repeat) begin(e, e.key)
    }
  }
  button.onkeyup = (e) => {
    if (needed() && ['Enter', ' '].includes(e.key)) {
      e.preventDefault()
      end(e.key)
    }
  }
  button.onclick = (e) => {
    if (needed()) e.preventDefault()
  }
}

function queueChanges() {
  const rows = S.history.filter((e) => S.farm.queue_records[e.id]).reverse()
  return `<details class="entry"><summary>Queue history · ${rows.length}</summary><p class="small">Focus a job. Use Alt + ↑ or ↓ to reorder, Q to requeue a failure and Ctrl + Z to undo the latest queue change.</p>
 ${rows.map((r) => `<p>${esc(S.farm.queue_records[r.id])}<br><small>${date(r.at)}</small></p>`).join('')}
 ${!S.farm.undo_token ? '<p>Undo is available after a queue edit, until the next printer or queue action.</p>' : ''}</details>`
}
document.addEventListener('keydown', (e) => {
  if (
    e.defaultPrevented ||
    e.repeat ||
    busy ||
    !me ||
    !owner() ||
    view !== 'farm' ||
    dialog.open ||
    e.target.closest('input,textarea,select,[contenteditable]')
  )
    return
  const id = e.target.closest('[data-job]')?.dataset.job,
    j = S.farm.queue.jobs[id]
  let action
  if ((e.ctrlKey || e.metaKey) && !e.shiftKey && e.key.toLowerCase() === 'z' && S.farm.undo_token)
    action = actions.undoQueue
  else if (j?.phase === 'failed' && e.key.toLowerCase() === 'q' && !e.ctrlKey && !e.altKey && !e.metaKey)
    action = () => actions.requeue(id)
  else if (j?.phase === 'queued' && e.altKey && ['ArrowUp', 'ArrowDown'].includes(e.key)) {
    const siblings = jobs().filter(([, s]) => s.phase === 'queued' && s.printer === j.printer)
    const pos = siblings.findIndex(([k]) => k === id)
    const next = e.key === 'ArrowUp' ? pos - 1 : pos + 1
    if (next >= 0 && next < siblings.length)
      action = () => actions.orderJob(id, pos, next < pos ? 'up' : 'down')
  }
  if (action) {
    e.preventDefault()
    act(e.target, action)
  }
})
actions.targets = async (id) => {
  const report = await api('targets/' + id)
  if (report.base !== S.version) throw Error('Refresh this queue before comparing printers.')
  modal(
    'Compare printers',
    `<p>Start with a compatible profile and loaded stock. Check live readings before sending. Your selection stays in place until you move the file.</p>${report.targets.map((t) => `<article class="entry"><h3>${esc(S.farm.printers[t.printer].name)} ${t.selected ? badge('Selected') : ''}</h3><p>${esc(t.reason)} · ${esc(t.readiness)}</p></article>`).join('')}` +
      btn('moveJob ' + id, 'Move')
  )
}
actions.room = (id) =>
  modal(
    'Printer location',
    field('room', 'Room or bench', S.farm.rooms[id] || '', 'text', 'maxlength=100'),
    'Save location',
    (d) => farmAction({ kind: 'location', printer: id, room: d.room.trim() })
  )
actions.watch = async (id) => {
  const { options, seconds, alerts } = await api('watch/' + id)
  const period = options.quiet || [22, 7]
  modal(
    'Activity · ' + S.farm.printers[id].name,
    `<h3>Last 24 hours</h3><div class="times">${entries(seconds)
      .map(
        ([label, s]) =>
          `<div><strong>${esc(label)}</strong><p>${Math.floor(s / 3600)} h ${Math.floor(s / 60) % 60} min</p><progress max="86400" value="${s}"></progress></div>`
      )
      .join('')}</div>
 <p class="small">Only intervals between recent readings count. Time before monitoring and gaps count as unknown. These estimates never credit pieces.</p>
 ${options.camera ? btn('camera ' + id, 'View snapshot') : ''}
 ${alerts.length ? '<h3>Alerts</h3>' + alerts.map((a) => `<div class="row entry"><div class="grow">${a.signal ? badge(nice(a.signal.kind), a.signal.kind === 'cleared' ? 'ok' : 'warn') : ''} ${esc(a.message)} ${a.signal ? `<span class="small">${esc(signalLabel(a.signal))}</span>` : ''} ${a.quiet ? badge('Quiet') : ''}<p class="small">${date(a.at * 1000)}</p></div>${a.seen ? badge('Seen') : btn('seen ' + id + ' ' + a.id, 'Acknowledge')}</div>`).join('') : ''}
 <h3>Monitoring</h3>${tick('quiet', 'Mute printer alerts during quiet hours', !!options.quiet)}
 <div class="fields">${field('from', 'From hour', period[0], 'number', 'min=0 max=23 required') + field('until', 'Until hour', period[1], 'number', 'min=0 max=23 required')}</div>
 <p class="small">Hours use the workshop host’s local clock. Quiet alerts stay in this list. Enable optional delivery in Settings.</p>
 ${field('camera', 'Snapshot URL (optional)', options.camera, 'url', 'placeholder="http://192.168.1.20/frame.jpg"')}
 <p class="small">Enter a private IP and image path without credentials. Only an owner can fetch a frame. Leave blank to disable.</p>`,
    'Save monitoring',
    async (d) => {
      await api('watch/' + id, { quiet: d.quiet ? [+d.from, +d.until] : null, camera: d.camera })
      closeModal()
      await refreshFarm()
      notice('Monitoring settings saved.')
    }
  )
}
actions.seen = async (id, alert) => {
  await api('watch/' + id + '/' + alert, {})
  await refreshFarm()
  await actions.watch(id)
}
actions.camera = async (id) => {
  const r = await api('photo/' + id, {}, true)
  const url = URL.createObjectURL(await r.blob())
  modal(
    'Snapshot · ' + S.farm.printers[id].name,
    `<img class="frame" alt="Single printer snapshot">${btn('camera ' + id, 'Refresh snapshot')}`
  )
  const img = $('dialog img.frame')
  img.onload = img.onerror = () => URL.revokeObjectURL(url)
  img.src = url
}
