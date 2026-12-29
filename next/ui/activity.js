const activityRanges = [
  ['day', 'Last 24 hours'],
  ['week', 'Last 7 days'],
  ['month', 'Last 30 days'],
]
const activityColumns = [
  ['name', 'Printer'],
  ['utilization', 'Utilization'],
  ['printing', 'Printing'],
  ['ready', 'Ready'],
  ['longest_ready', 'Longest ready'],
  ['unknown', 'Unknown'],
  ['coverage', 'Coverage'],
]
const activityColors = [
  ['printing', 'Printing'],
  ['ready', 'Ready'],
  ['occupied', 'Bed unchecked'],
  ['paused', 'Paused'],
  ['fault', 'Fault'],
  ['unknown', 'Unknown'],
]
const percentText = (value) => (value == null ? 'No readings' : Number(value.toFixed(1)) + '%')
function activityView() {
  return block(
    'Printer activity',
    `<div class="row">${select('range', 'Time period', activityRanges, local.range || 'day')}
 <p class="grow small">Utilization is printing time divided by observed time. Ready time needs a confirmed clear bed. Gaps and time before monitoring stay unknown.</p></div>
 <div id="activityResults" aria-live="polite"><p>Reading observations…</p></div>`,
    btn('exportActivity', 'Export CSV', 'outline', 'download', 'disabled id="exportActivity"')
  )
}
document.addEventListener('change', (e) => {
  if (e.target.name === 'range' && $('#activityResults')) {
    local.range = e.target.value
    act(e.target, loadActivity)
  }
})
async function loadActivity() {
  const range = local.range || 'day',
    container = $('#activityResults')
  if (!container) return
  if (offline) return farmUnavailable('Workshop offline')
  const seq = (local.activityRequest = uid())
  const button = $('#exportActivity')
  button.disabled = true
  let report
  try {
    report = await api('activity?range=' + range)
  } catch (e) {
    if (container.isConnected && local.activityRequest === seq) {
      container.innerHTML = empty('Activity unavailable.', btn('retryActivity', 'Retry'))
      throw e
    }
    return
  }
  if (!container.isConnected || seq !== local.activityRequest) return
  if (report.base !== S.version) {
    container.innerHTML = empty('The workshop changed.', btn('reload', 'Refresh workshop'))
    return
  }
  const { duration, at } = report
  const rows = printers().map(([id, name]) => {
    const { seconds, ready, waiting } = report.devices[id]
    const observed = duration - seconds.unknown
    return {
      ...seconds,
      name,
      id,
      available: ready,
      waiting,
      coverage: (100 * observed) / duration,
      utilization: observed ? (100 * seconds.printing) / observed : null,
    }
  })
  local.activity = { rows, duration, at, range }
  button.disabled = !rows.length
  renderActivity()
}
actions.retryActivity = loadActivity
actions.sortActivity = (col) => {
  local.activityDescending =
    col === (local.activitySort || 'name') ? !local.activityDescending : col !== 'name'
  local.activitySort = col
  renderActivity()
  $(`[data-act="sortActivity ${col}"]`).focus()
}
function renderActivity() {
  const { rows, duration, at } = local.activity
  const col = local.activitySort || 'name',
    descending = local.activityDescending
  const result = $('#activityResults')
  if (!rows.length) {
    result.innerHTML = empty('No printer profiles yet.', btn('go farm', 'Open farm'))
    return
  }
  rows.sort((a, b) => {
    if (a[col] == null || b[col] == null) return Number(a[col] == null) - Number(b[col] == null)
    return (
      (descending ? -1 : 1) * (col === 'name' ? a.name.localeCompare(b.name) : a[col] - b[col]) ||
      a.name.localeCompare(b.name)
    )
  })
  const headers = activityColumns
    .map(
      ([k, label]) =>
        `<th scope="col" ${col === k ? `aria-sort="${descending ? 'descending' : 'ascending'}"` : ''}>${btn('sortActivity ' + k, label, 'link')}${col === k ? (descending ? '↓' : '↑') : ''}</th>`
    )
    .join('')
  const body = rows
    .map(
      (r) => `<tr data-report="${r.id}"><th scope="row">${esc(r.name)}
 ${r.waiting ? badge('Queued match', 'ok') : r.available ? badge('Bed clear') : ''}
 </th>${activityColumns
   .slice(1)
   .map(
     ([k, label]) =>
       `<td data-label="${label}">${['coverage', 'utilization'].includes(k) ? percentText(r[k]) : elapsed(r[k])}</td>`
   )
   .join('')}</tr>`
    )
    .join('')
  const chart = rows
    .map(
      (r) =>
        `<div class="activity-line"><strong>${esc(r.name)}</strong><div class="timebar" role="img" aria-label="${esc(activityColors.map(([k, label]) => label + ' ' + elapsed(r[k])).join(', '))}">${activityColors.map(([k, label]) => (r[k] ? `<span class="time-${k}" style="width:${(100 * r[k]) / duration}%" title="${label} · ${elapsed(r[k])}"></span>` : '')).join('')}</div></div>`
    )
    .join('')
  result.innerHTML = `<p class="small">Through ${date(at * 1000)} · ${plural(rows.length, 'printer')}</p>
 <div class="activity-key">${activityColors.map(([k, label]) => `<span><i class="time-${k}"></i>${label}</span>`).join('')}</div>
 ${chart}<table class="activity-table"><thead><tr>${headers}</tr></thead><tbody>${body}</tbody></table>
 <p class="small">A queued match needs a fresh clear-bed reading, compatible printer, loaded material and sufficient known stock. This report never sends work or verifies pieces.</p>`
}
actions.exportActivity = () => {
  const { rows, range, duration, at } = local.activity
  const quote = (v) => {
    const text = String(v ?? '')
    return '"' + (/^\s*[=+@-]/.test(text) ? "'" : '') + text.replaceAll('"', '""') + '"'
  }
  const csv = [
    [
      'printer',
      'from_utc',
      'to_utc',
      'window_seconds',
      'printing_seconds',
      'ready_seconds',
      'longest_ready_seconds',
      'bed_unchecked_seconds',
      'paused_seconds',
      'fault_seconds',
      'unknown_seconds',
      'coverage_percent',
      'utilization_percent',
      'bed_clear_now',
      'queued_match',
    ],
    ...rows.map((r) => [
      r.name,
      new Date((at - duration) * 1000).toISOString(),
      new Date(at * 1000).toISOString(),
      duration,
      r.printing,
      r.ready,
      r.longest_ready,
      r.occupied,
      r.paused,
      r.fault,
      r.unknown,
      r.coverage.toFixed(4),
      r.utilization?.toFixed(4),
      r.available,
      r.waiting,
    ]),
  ]
  downloadBlob(
    new Blob([csv.map((row) => row.map(quote).join(',')).join('\r\n') + '\r\n'], {
      type: 'text/csv;charset=utf-8',
    }),
    'print-partner-' + range + '.csv'
  )
}
