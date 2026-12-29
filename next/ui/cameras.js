let cameraSession
function cameraView() {
  return `<div class="flow"><div class="row"><p class="grow">Refresh private snapshots every 10 seconds while this page is visible. Check each bed in person.</p><div id="cameraControls"></div></div>
 <div class="grid" id="cameraGrid">${
   printers()
     .map(([id, name]) =>
       block(
         name,
         `<div data-camera="${id}">
 <div class="viewfinder"></div>
 <p class="small" data-feed-note></p>
 <div data-status="${id}">${printerStatus(local.farm?.devices[id], id)}</div>
 </div>`,
         btn('watch ' + id, 'Activity', 'link')
       )
     )
     .join('') || empty('Add printers to set up snapshots.', btn('go farm', 'Open farm'))
 }</div></div>`
}
function cameraReason(id) {
  if (!serviceOn('farm')) return 'Communication off. Enable Farm in Settings.'
  if (S.farm.printers[id].offline) return 'Printer offline'
  if (!local.farm?.devices[id]?.watch.camera) return 'No camera. Add a snapshot in Activity.'
  return ''
}
function cameraControls() {
  const controls = $('#cameraControls')
  if (!controls) return
  const ready = printers().some(([id]) => !cameraReason(id))
  controls.innerHTML = cameraSession
    ? btn('stopCameras', 'Stop cameras')
    : btn('startCameras', 'Start cameras', 'primary', '', ready && !offline ? '' : 'disabled')
}
function resetTile(tile, note) {
  const img = tile.querySelector('img')
  if (img) URL.revokeObjectURL(img.src)
  tile.querySelector('.viewfinder').innerHTML = icon('farm')
  tile.querySelector('[data-feed-note]').textContent = note
}
function syncCameraTiles() {
  if (!$('#cameraGrid')) return
  for (const tile of $$('#cameraGrid [data-camera]')) {
    const reason = cameraReason(tile.dataset.camera)
    if (!cameraSession || reason) resetTile(tile, reason || 'Ready for snapshots')
  }
  cameraControls()
}
function stopCameras() {
  const current = cameraSession
  if (!current) return
  cameraSession = null
  clearTimeout(current.timer)
  current.controller.abort()
  if ($('dialog .enlarged')) closeModal()
  syncCameraTiles()
}
actions.stopCameras = stopCameras
actions.startCameras = () => {
  if (cameraSession || document.hidden || offline || !owner() || !$('#cameraGrid')) return
  const session = (cameraSession = { controller: new AbortController() })
  cameraControls()
  return readCameras(session)
}
async function readCameras(session) {
  if (session !== cameraSession) return
  if (!dialog.open) {
    const tiles = $$('#cameraGrid [data-camera]').filter((tile) => !cameraReason(tile.dataset.camera))
    const worker = async () => {
      while (tiles.length && session === cameraSession && !dialog.open) {
        const tile = tiles.shift(),
          id = tile.dataset.camera
        const note = tile.querySelector('[data-feed-note]')
        const previous = note.textContent
        let url
        try {
          note.textContent = 'Reading snapshot…'
          const response = await api('photo/' + id, {}, true, session.controller.signal)
          url = URL.createObjectURL(await response.blob())
          const frame = new Image()
          frame.alt = 'Enlarge ' + S.farm.printers[id].name
          frame.src = url
          await frame.decode()
          if (session !== cameraSession || cameraReason(id) || !tile.isConnected) continue
          if (dialog.open) {
            note.textContent = previous
            continue
          }
          const button = document.createElement('button')
          button.type = 'button'
          button.dataset.act = 'enlarge ' + id
          button.append(frame)
          const old = tile.querySelector('img')
          if (old) URL.revokeObjectURL(old.src)
          const viewer = tile.querySelector('.viewfinder')
          const focused = viewer.contains(document.activeElement)
          viewer.replaceChildren(button)
          url = null
          if (focused) button.focus({ preventScroll: true })
          note.textContent = 'Snapshot · ' + new Date().toLocaleTimeString()
        } catch (e) {
          if (session === cameraSession) {
            if (e.status === 401) {
              stopCameras()
              fail(e)
              return
            }
            resetTile(tile, 'Snapshot unavailable. Retrying every 10 seconds.')
          }
        } finally {
          if (url) URL.revokeObjectURL(url)
        }
      }
    }
    await Promise.all([worker(), worker(), worker()])
  }
  if (session === cameraSession) session.timer = setTimeout(() => readCameras(session), 10000)
}
actions.enlarge = (id) => {
  const tile = $(`[data-camera="${CSS.escape(id)}"]`)
  const img = tile?.querySelector('img')
  if (!img || !owner()) return
  modal(
    S.farm.printers[id].name,
    '<div class="enlarged"></div><p>' + esc(tile.querySelector('[data-feed-note]').textContent) + '</p>',
    '',
    null,
    true
  )
  const frame = img.cloneNode()
  frame.alt = 'Printer snapshot'
  $('dialog .enlarged').append(frame)
}
document.addEventListener('visibilitychange', () => {
  if (document.hidden) stopCameras()
})
window.addEventListener('pagehide', stopCameras)
