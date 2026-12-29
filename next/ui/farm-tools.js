function farmModes() {
  return [
    ['', 'Printers and queue'],
    ['rooms', 'Room layout', roomLayout],
    ['activity', 'Activity report', activityView],
    ...(owner() ? [['cameras', 'Cameras', cameraView]] : []),
  ]
}
function farmNavigation() {
  return `<nav class="tabs" aria-label="Farm views">${farmModes()
    .map(([k, label]) =>
      btn(
        k ? 'go farm ' + k : 'go farm',
        label,
        k === key ? 'on' : 'plain',
        '',
        k === key ? 'aria-current="page"' : ''
      )
    )
    .join('')}</nav>`
}
function elapsed(seconds) {
  if (seconds < 60) return seconds + ' s'
  const minutes = Math.floor(seconds / 60)
  return minutes < 60 ? minutes + ' min' : Math.floor(minutes / 60) + ' h ' + (minutes % 60) + ' min'
}
const lastGeneralService = (id) => S.farm.service[id]?.findLast((r) => !r.completed)
function reminderRecord(id, k, r) {
  const reading = local.farm?.base === S.version && local.farm.devices[id]?.watch.service[k]
  const mark = reading?.overdue ? badge('Overdue', 'warn') : reading?.due ? badge('Due', 'warn') : ''
  return `<article class="entry"><div class="row"><strong class="grow">${esc(r.task)}</strong>${mark}</div>
 <p>${reading ? elapsed(reading.seconds) : 'Awaiting readings'} of ${r.hours} h${r.days ? ' · every ' + plural(r.days, 'day') : ''}</p>
 <progress aria-label="${esc(r.task)} hours" value="${reading?.seconds || 0}" max="${r.hours * 3600}"></progress>
 <p class="small">Since ${date(r.since)}${reading?.deadline ? ' · Due ' + esc(reading.deadline) : ''}</p>
 <div class="row">${btn('serviceDone ' + id + ' ' + k, 'Mark done', 'outline', 'checked') + btn('retireReminder ' + id + ' ' + k, 'Stop reminder', 'link')}</div></article>`
}
actions.maintenance = (id) => {
  const records = S.farm.service[id] || []
  const tasks = entries(S.farm.reminders?.[id] || {})
  modal(
    'Service · ' + S.farm.printers[id].name,
    `<div class="row"><h3 class="grow">Recurring tasks</h3>${btn('addReminder ' + id, 'Add reminder', 'outline', 'plus')}</div>
 ${tasks.map(([k, r]) => reminderRecord(id, k, r)).join('')}
 <p class="small">Hours count observed printing on this host. Missed readings and time on other hosts are unknown. Calendar reminders run even when a printer is offline.</p>
 <h3>Log other work</h3>` +
      field('note', 'Work performed', '', 'text', 'required maxlength=500') +
      field('next', 'Next service (optional)', '', 'date') +
      btn('room ' + id, 'Edit location', 'link') +
      (records.length ? '<h3>Service history</h3>' : '') +
      records
        .slice()
        .reverse()
        .map(
          (r) => `<article class="entry"><strong>${esc(r.completed?.task || r.note)}</strong>
 ${r.completed?.parts ? `<p>Parts · ${esc(r.completed.parts)}</p>` : ''}
 ${r.completed && r.note ? `<p>${esc(r.note)}</p>` : ''}
 <p class="small">${date(r.at)}${r.next ? ' · Next ' + esc(r.next) : ''}</p></article>`
        )
        .join(''),
    'Record service',
    (d) => farmAction({ kind: 'service', printer: id, note: d.note, next: d.next || null })
  )
}
actions.addReminder = (id) =>
  modal(
    'New reminder · ' + S.farm.printers[id].name,
    field('task', 'Task', '', 'text', 'required maxlength=100 placeholder="Clean the drive gears"') +
      `<div class="fields">${field('hours', 'Print hours', 100, 'number', 'required min=1 max=100000') + field('days', 'Days (optional)', '', 'number', 'min=1 max=3650')}</div>
 <p>The first interval starts now. The reminder appears when either limit is reached.</p>`,
    'Save reminder',
    (d) =>
      farmAction({
        kind: 'remind',
        printer: id,
        task: d.task.trim(),
        hours: +d.hours,
        days: d.days ? +d.days : null,
      })
  )
actions.serviceDone = (printer, reminder) => {
  const { task } = S.farm.reminders[printer][reminder]
  modal(
    'Complete service · ' + S.farm.printers[printer].name,
    `<p>Record <strong>${esc(task)}</strong> as done now and restart only this reminder.</p>` +
      field('parts', 'Parts used (optional)', '', 'text', 'maxlength=240') +
      field('note', 'Service note (optional)', '', 'text', 'maxlength=500'),
    'Complete service',
    (d) => farmAction({ kind: 'service_done', printer, reminder, parts: d.parts.trim(), note: d.note.trim() })
  )
}
actions.retireReminder = (printer, reminder) =>
  ask(
    'Stop reminder?',
    S.farm.reminders[printer][reminder].task +
      ' will no longer be tracked. Completed service records stay in History.',
    'Stop reminder',
    () => farmAction({ kind: 'retire_reminder', printer, reminder })
  )

const roomName = (id) => S.farm.rooms[id] || ''
const shelfPosition = (id) => S.farm.positions?.[id]
const shelfLabel = (n) => (n ? `Shelf ${Math.ceil(n / 3)} · ${'ABC'[(n - 1) % 3]}` : 'Unplaced')
function shelfTile(id, cell, room) {
  const attrs = `data-cell="${cell}" data-room="${esc(room)}"`
  if (!id)
    return `<div class="shelf empty-cell" ${attrs}><span class="small">${shelfLabel(cell)}</span></div>`
  const p = S.farm.printers[id]
  return `<article class="shelf" ${attrs} data-machine="${id}" draggable="${owner()}">
 <div class="row"><span class="small grow">${shelfLabel(cell)}</span>${owner() ? tool('room ' + id, 'Edit room for ' + p.name, 'pen') : ''}</div>
 <h3>${esc(p.name)}</h3><div data-status="${id}">${printerStatus(local.farm?.devices[id], id)}</div>
 ${p.maintenance ? badge('Maintenance', 'warn') : p.offline ? badge('Offline', 'warn') : ''}
 <div class="slotlist">${
   entries(p.slots)
     .map(([slot, k]) => {
       const spool = S.stock.spools[k]
       return `<span>${esc(slot)} · ${spool ? `<i class="dot" style="background:${spool.color}"></i> ${esc(spool.label)} · ${esc(spool.material)}` : 'Unknown'}</span>`
     })
     .join('') || 'No slot assignments'
 }</div>
 ${owner() ? `<div class="row">${btn('moveShelf ' + id, 'Move', 'outline', '', `aria-label="Move ${esc(p.name)}"`) + btn('slots ' + id, 'Loaded slots', 'link')}</div>` : ''}</article>`
}
function roomLayout() {
  const rooms = new Map()
  for (const [id] of printers()) {
    const room = roomName(id)
    if (!rooms.has(room)) rooms.set(room, [])
    rooms.get(room).push(id)
  }
  if (!rooms.size) return empty('Add printers to arrange them on shelves.', btn('go farm', 'Open farm'))
  return `<div class="flow">${owner() ? '<p>Drag printers onto a shelf or choose Move. Occupied positions swap. Use the pencil to change rooms.</p>' : ''}
 ${[...rooms]
   .sort(([a], [b]) => a.localeCompare(b))
   .map(([room, ids]) => {
     const placed = new Map(ids.filter(shelfPosition).map((id) => [shelfPosition(id), id]))
     const free = ids.filter((id) => !shelfPosition(id))
     const size = Math.min(300, 3 * Math.ceil(Math.max(3, ...placed.keys(), ids.length) / 3))
     return block(
       room || 'No room assigned',
       (free.length
         ? `<div class="shelves unplaced">${free.map((id) => shelfTile(id, 0, room)).join('')}</div>`
         : '') +
         `<div class="shelves">${Array.from({ length: size }, (_, i) => shelfTile(placed.get(i + 1), i + 1, room)).join('')}</div>`,
       badge(plural(ids.length, 'printer'))
     )
   })
   .join('')}</div>`
}
async function placePrinter(printer, cell) {
  if ((shelfPosition(printer) || null) === cell) {
    closeModal()
    return
  }
  await farmAction({ kind: 'place', printer, cell })
  $(`[data-machine="${CSS.escape(printer)}"] button[data-act^="moveShelf"]`)?.focus()
}
actions.moveShelf = (id) => {
  const positions = new Map(
    printers()
      .filter(([k]) => roomName(k) === roomName(id) && shelfPosition(k))
      .map(([k, name]) => [shelfPosition(k), name])
  )
  const positionsList = Array.from({ length: 300 }, (_, i) => [
    i + 1,
    shelfLabel(i + 1) + (positions.has(i + 1) ? ' · ' + positions.get(i + 1) : ''),
  ])
  modal(
    'Move ' + S.farm.printers[id].name,
    select('position', 'Position', [['', 'Unplaced'], ...positionsList], shelfPosition(id) || '') +
      '<p>Choosing an occupied position swaps the two printers.</p>',
    'Save position',
    (d) => placePrinter(id, +d.position || null)
  )
}
let movingShelf
document.addEventListener('dragstart', (e) => {
  const tile = e.target.closest('[data-machine]')
  if (!tile || !owner()) return
  movingShelf = tile.dataset.machine
  e.dataTransfer.effectAllowed = 'move'
  e.dataTransfer.setData('text/plain', movingShelf)
})
document.addEventListener('dragend', () => {
  movingShelf = null
})
function shelfTarget(e) {
  const target = e.target.closest('.shelf[data-cell]')
  if (!movingShelf || !target || target.dataset.room !== roomName(movingShelf) || !owner()) return
  e.preventDefault()
  return target
}
document.addEventListener('dragover', shelfTarget)
document.addEventListener('drop', (e) => {
  const target = shelfTarget(e)
  const id = movingShelf
  movingShelf = null
  if (target) act(target, () => placePrinter(id, +target.dataset.cell || null))
})
