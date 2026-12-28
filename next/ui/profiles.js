const slicerNames = { prusa: 'PrusaSlicer', orca: 'OrcaSlicer', bambu: 'Bambu Studio', workshop: 'Workshop' }
const processFields = [
  ['layer_height', 'Layer height (mm)', 0.04, 1, 0.001],
  ['perimeters', 'Walls', 1, 50, 1],
  ['fill_density', 'Infill (%)', 0, 100, 0.1],
  ['top_solid_layers', 'Top layers', 0, 100, 1],
  ['bottom_solid_layers', 'Bottom layers', 0, 100, 1],
]
function processSummary(p) {
  return p.process
    ? processFields
        .filter(([k]) => p.process[k] != null)
        .map(([k, label]) =>
          k === 'layer_height'
            ? p.process[k] + ' mm layers'
            : k === 'fill_density'
              ? p.process[k] + '% infill'
              : p.process[k] + ' ' + label.toLowerCase()
        )
        .join(' / ')
    : p.detail || 'Review in the slicer'
}
pages.profiles = () => {
  if (!owner()) return empty('Only the owner can manage slicer profiles.')
  return (
    title(
      'Slicer profiles',
      btn('go settings', 'Settings', 'outline', 'sliders') +
        btn('rescan', 'Sync now', 'outline', 'turn') +
        btn('editProcess new', 'New profile', 'primary', 'plus'),
      'Slicing'
    ) +
    `<div class="split"><div class="flow">
    <div class="fields">${
      field('findProfile', 'Find a profile', '', 'search', 'placeholder="Search by name"') +
      select('profileApp', 'Source', [['', 'All sources'], ...entries(slicerNames)]) +
      select('profileKind', 'Type', [
        ['', 'All types'],
        ['process', 'Process'],
        ['printer', 'Printer'],
        ['filament', 'Filament'],
      ])
    }</div>
    <div class="small" id="profileCount" role="status">Reading profiles…</div>
    <div id="profileRows" class="flow"></div></div>
    <aside class="flow">${block('Synced folders', '<div id="slicerSources"></div><p class="small">Checks enabled folders every four seconds. Edit the originals in your slicer. New workshop profiles stay on this host.</p>')}
    ${block('Plate settings', '<p>Choose a process when slicing a plate. Only the listed layer heights, walls, infill and solid layers carry over to PrusaSlicer. Check nozzle, material and remaining settings in your slicer.</p>' + btn('sliceSettings', 'Slicing setup', 'link'))}</aside></div>`
  )
}
function drawProfiles() {
  const catalog = local.catalog
  const q = $('[name=findProfile]').value.trim().toLowerCase(),
    app = $('[name=profileApp]').value,
    kind = $('[name=profileKind]').value
  const rows = catalog.profiles.filter(
    (p) => (!app || p.app === app) && (!kind || p.kind === kind) && p.name.toLowerCase().includes(q)
  )
  const limit = local.profileLimit || 80
  $('#profileCount').textContent = plural(rows.length, 'profile')
  $('#profileRows').innerHTML =
    rows
      .slice(0, limit)
      .map((p) => {
        const personal = p.app === 'workshop'
        const main = catalog.preferred === p.id
        return `<article class="panel"><div class="row"><h3 class="grow">${esc(p.name)}</h3>${p.stale ? badge('File unreadable', 'warn') : ''}${main ? badge('Default', 'ok') : ''}${badge(nice(p.kind))}</div>
    <p class="small">${slicerNames[p.app]} · ${esc(processSummary(p))}</p>
    ${p.process && !p.stale ? `<div class="row">${btn('preferProfile ' + (main ? 'none' : p.id), main ? 'Clear default' : 'Use by default', 'link') + btn('editProcess ' + p.id, personal ? 'Edit' : 'Save a copy') + (personal ? btn('removeProcess ' + p.id, 'Delete', 'danger') : '')}</div>` : ''}</article>`
      })
      .join('') || empty('No profiles match. Add a workshop profile or check the synced folders.')
  if (rows.length > limit) $('#profileRows').insertAdjacentHTML('beforeend', btn('moreProfiles', 'Show more'))
  const missing = catalog.preferred && !catalog.profiles.some((p) => p.id === catalog.preferred && !p.stale)
  $('#slicerSources').innerHTML =
    (missing
      ? '<p class="warn">The default profile is unavailable.</p>' +
        btn('preferProfile none', 'Clear default', 'link')
      : '') +
    (catalog.sources
      .map(
        (
          s
        ) => `<div class="entry"><div class="row"><strong class="grow">${slicerNames[s.app]}${s.label.toLowerCase() === slicerNames[s.app].toLowerCase() ? '' : ' · ' + esc(s.label)}</strong>${btn('watchRoot ' + s.id + ' ' + (s.disabled ? 'on' : 'off'), s.disabled ? 'Resume' : 'Pause', 'link')}</div>
  ${s.disabled ? badge('Paused') : s.errors ? badge(plural(s.errors, 'read issue') + ' · Check the folder or file', 'warn') : badge('Synced', 'ok')}</div>`
      )
      .join('') ||
      '<p>Desktop looks for PrusaSlicer, OrcaSlicer and Bambu Studio configuration folders. Use <code>--slicer-profiles prusa=DIR</code> for a custom folder.</p>')
}
async function refreshProfiles(change) {
  const root = $('#profileRows'),
    current = ++local.profileRequest
  const result = await api('profiles', change ? { change, revision: local.catalog.revision } : undefined)
  if (!root?.isConnected || current !== local.profileRequest) return
  if (change) closeModal()
  if (change || JSON.stringify(local.catalog) !== JSON.stringify(result)) {
    local.catalog = result
    drawProfiles()
  }
}
function bindProfiles() {
  if (!owner()) return
  local.catalog = null
  local.profileRequest = 0
  local.profileLimit = 80
  for (const input of $$('.split .fields :is(input,select)'))
    input.oninput = () => {
      if (local.catalog) drawProfiles()
    }
  refreshProfiles().catch(fail)
}
setInterval(() => {
  if (
    me &&
    owner() &&
    view === 'profiles' &&
    !offline &&
    !dialog.open &&
    !busy &&
    local.catalog &&
    !document.hidden
  )
    refreshProfiles().catch(fail)
}, 4000)
Object.assign(actions, {
  moreProfiles: () => {
    local.profileLimit += 80
    drawProfiles()
  },
  rescan: async () => {
    if (!local.catalog) return refreshProfiles()
    await refreshProfiles({ kind: 'sync' })
    notice('Slicer library refreshed.')
  },
  watchRoot: (root, v) => refreshProfiles({ kind: 'watch', root, enabled: v === 'on' }),
  preferProfile: (id) => refreshProfiles({ kind: 'prefer', id: id === 'none' ? null : id }),
  removeProcess: (id) =>
    ask(
      'Delete workshop profile?',
      'This removes the local copy. The installed slicer and earlier jobs stay unchanged.',
      'Delete profile',
      () => refreshProfiles({ kind: 'remove', id })
    ),
  editProcess: (id) => {
    if (!local.catalog) throw Error('Wait for profiles to load.')
    const item = local.catalog.profiles.find((p) => p.id === id)
    const edit = item?.app === 'workshop'
    modal(
      edit ? 'Edit print profile' : 'New print profile',
      field('name', 'Profile name', item?.name || '', 'text', 'required maxlength="96"') +
        `<div class="fields">${processFields.map(([k, label, min, max, step]) => field(k, label, item?.process?.[k] ?? '', 'number', `min="${min}" max="${max}" step="${step}"`)).join('')}</div>
      <p>Leave a field blank to use the slicer’s setting. This profile stays in Print Partner.</p>`,
      'Save profile',
      (d) =>
        refreshProfiles({
          kind: 'save',
          id: edit ? id : null,
          name: d.name.trim(),
          process: Object.fromEntries(processFields.filter(([k]) => d[k] !== '').map(([k]) => [k, +d[k]])),
        })
    )
  },
})
function plateProfiles(x, catalog) {
  const rows = catalog.profiles.filter((p) => p.process && !p.stale)
  const options = rows.map((p) => [p.id, slicerNames[p.app] + ' · ' + p.name])
  const missing = catalog.preferred && !rows.some((p) => p.id === catalog.preferred)
  const supports = x.external || x.apps.some((a) => a.process)
  return (
    (x.native
      ? select(
          'desktopApp',
          'Desktop application',
          x.apps.map((a, i) => [a.id, i + 1 + ' · ' + a.label])
        )
      : '') +
    (supports
      ? select(
          'processId',
          'Print settings',
          [
            ...(missing ? [['missing', 'Default unavailable · choose settings']] : []),
            ['', 'Use slicer settings'],
            ...options,
          ],
          missing ? 'missing' : catalog.preferred
        ) + '<p class="small" id="profileSummary"></p>'
      : '') +
    btn('go profiles', 'Manage slicer profiles', 'link', 'sliders')
  )
}
function bindPlateProfiles(catalog, x) {
  const select = $('dialog [name=processId]'),
    app = $('dialog [name=desktopApp]')
  const update = () => {
    const p = catalog.profiles.find((p) => p.id === select?.value)
    const desktop = x.apps.find((a) => a.id === app?.value)
    if (select) {
      $('#profileSummary').textContent = [
        p ? processSummary(p) : '',
        desktop && !desktop.process
          ? 'Choose settings in ' +
            desktop.label +
            ' after opening the plate. Process selection applies to PrusaSlicer only.'
          : '',
      ]
        .filter(Boolean)
        .join(' ')
      select.dataset.version = p?.version || ''
    }
  }
  if (select) select.onchange = update
  if (app) app.onchange = update
  update()
  return async (mode, plate) => {
    const desktop = mode === 'handoff' ? x.apps.find((a) => a.id === app.value) : null
    const useProfile = !desktop || desktop.process
    if (useProfile && select?.value === 'missing') throw Error('Choose current settings first.')
    const profile = useProfile && select?.value ? { id: select.value, version: select.dataset.version } : null
    await api('slicer/' + mode, {
      base: S.version,
      build: key,
      plate,
      id: uid(),
      profile,
      app: desktop?.id || null,
    })
    await slices(plate)
  }
}
