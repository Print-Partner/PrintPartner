function optionalServices() {
  return `<div class="row">${btn('sliceSettings', 'Slicing') + btn('go profiles', 'Slicer profiles') + btn('slices all', 'Slicing jobs', 'link', 'clock')}</div><div class="row">${btn('services', 'Inventory and notifications') + btn('deliveries', 'Delivery log', 'link', 'clock')}</div>`
}
function slicerActions(g) {
  return btn('slices ' + g.id, 'Slice', 'outline', 'cube')
}
async function slices(plate) {
  const [x, catalog] = await Promise.all([api('slicer'), api('profiles')]),
    all = plate === 'all',
    b = S.builds[key]
  const g = all ? null : b.production.plates.find((v) => v.id === plate)
  const jobs = x.jobs.filter((j) => all || (j.build === key && j.plate === plate))
  const items = jobs
    .map((j) => {
      const build = S.builds[j.build]
      const current =
        build &&
        !build.archived &&
        build.revisions.at(-1)?.id === j.plan &&
        build.production.revision === j.layout
      const remote = j.endpoint_id !== 'native'
      const controls =
        remote && x.external
          ? j.state === 'complete' && current
            ? btn('result ' + j.id, 'Download G-code', 'primary', 'download') +
              (printers().length
                ? btn('queueSlice ' + j.id + ' ' + j.build + ' ' + j.plate, 'Queue G-code')
                : '')
            : ['unknown', 'running', 'cancelling', 'cancel_pending'].includes(j.state)
              ? btn('control status ' + j.id + ' ' + plate, 'Refresh') +
                (['running', 'unknown'].includes(j.state)
                  ? btn('control cancel ' + j.id + ' ' + plate, 'Cancel job', 'danger')
                  : '')
              : ''
          : ''
      return `<article class="entry"><div class="row"><strong class="grow">${esc(accept(build)?.name || 'Previous build')}</strong>${badge(nice(j.state))}</div>
      <p>${date(j.at * 1000)} · ${remote ? 'Slicing service' : 'Desktop'}${j.size ? ' · ' + bytes(j.size) : ''} · ${esc(j.id.slice(0, 8))}${j.profile_name ? ' · ' + esc(j.profile_name) : ''}</p>
      ${current ? '' : '<p class="warn">An older plan or layout. Slice the current plate.</p>'}
      ${j.state === 'unknown' ? '<p>Check the slicer before starting another job.</p>' : ''}
      <div class="row">${controls}</div></article>`
    })
    .join('')
  const controls = g
    ? `${plateProfiles(x, catalog)}<div class="row">${x.native ? btn('slice handoff ' + plate, 'Open in desktop slicer') : ''}
    ${x.external ? btn('slice start ' + plate, 'Slice with service', 'primary') : ''}${!x.external ? btn('sliceSettings', 'Set up slicing') : ''}
    ${btn('plateDownload ' + plate, 'Save 3MF', 'link', 'download')}</div>`
    : btn('go profiles', 'Manage slicer profiles', 'link', 'sliders')
  modal(
    g ? 'Slice ' + g.name : 'Slicing jobs',
    `<p>Check bed, material and profile in the slicer before use. Slicing never starts a printer.</p>${controls}${items || empty('No slicing jobs yet.')}`
  )
  if (g) local.sliceAction = bindPlateProfiles(catalog, x)
}
Object.assign(actions, {
  slices,
  sliceSettings: async () => {
    const x = await api('slicer')
    modal(
      'Slicing',
      `<p>${x.native ? 'A desktop slicer is available.' : 'Start the host with --slicer and a trusted executable to open plates on this computer.'}</p>
      <p>Service ${x.external ? 'enabled' : 'off'}. The optional pp-slicer service uses the PrusaSlicer profile set on its host. Credentials stay here.</p>` +
        field(
          'endpoint',
          'Local service address',
          '',
          'url',
          'required placeholder="http://127.0.0.1:8092"'
        ) +
        field('token', 'Service token', '', 'password', 'autocomplete="off" minlength="32" required') +
        (x.external ? btn('disableSlice', 'Disconnect service', 'danger') : ''),
      'Connect service',
      async (d) => {
        await api('slicer', { ...d, enabled: true })
        closeModal()
        notice('Slicing service connected. Open a plate to slice it.')
      }
    )
  },
  disableSlice: async () => {
    await api('slicer', { endpoint: '', token: '', enabled: false })
    closeModal()
    notice('Slicing service disconnected.')
  },
  slice: (mode, plate) => local.sliceAction(mode, plate),
  queueSlice: async (id, build, plate) => {
    const result = await api('slicer/result/' + id, undefined, true)
    const transfer = new DataTransfer()
    transfer.items.add(
      new File([await result.blob()], 'plate-' + id + '.gcode', { type: 'application/octet-stream' })
    )
    stage(build, S.builds[build].production.plates.find((p) => p.id === plate)?.bed.printer)
    const input = $('dialog [name=file]')
    input.files = transfer.files
    await input.onchange()
  },
  control: async (mode, id, plate) => {
    await api('slicer/' + mode + '/' + id, {})
    await slices(plate)
  },
  result: (id) => downloadFile('slicer/result/' + id),
})

const services = { spoolman: 'Spoolman', webhook: 'Local webhook', discord: 'Discord' }
const eventsForDelivery = {
  attention: 'Printer needs attention',
  accepted: 'Plan accepted',
  published: 'Source saved',
  inspected: 'Pieces inspected',
  finished: 'Print finished',
  failed: 'Print failed',
}
actions.services = async () => {
  const { active } = await api('services')
  local.services = active
  modal(
    'Inventory and notifications',
    entries(services)
      .map(
        ([k, name]) => `<article class="entry">
    <div class="row"><strong class="grow">${name}</strong>${badge(active[k] ? 'Connected' : 'Off', active[k] ? 'ok' : '')}</div>
    <p>${k === 'spoolman' ? 'Read spool weights. ' + (active[k]?.automatic ? 'Usage posts after inspection.' : 'Review each deduction in the delivery log.') : 'Choose which workshop events to send. No names, files or order details are included.'}</p>
    <div class="row">${btn('setupService ' + k, active[k] ? 'Replace connection' : 'Set up') + (active[k] && k === 'spoolman' ? btn('readSpools', 'Refresh inventory', 'primary') : '') + (active[k] ? btn('disableService ' + k, 'Disconnect', 'danger') : '')}</div></article>`
      )
      .join('') + btn('deliveries', 'Delivery log', 'link', 'clock')
  )
}
actions.setupService = (name) => {
  const old = local.services[name],
    spool = name === 'spoolman'
  modal(
    services[name],
    field(
      'endpoint',
      spool ? 'Spoolman address' : 'Webhook URL',
      '',
      name === 'discord' ? 'password' : 'url',
      'required autocomplete="off"'
    ) +
      (name === 'discord'
        ? ''
        : field('token', 'Bearer token (if required)', '', 'password', 'autocomplete="off"')) +
      (spool
        ? tick('automatic', 'Automatically deduct usage on confirmed prints', old?.automatic) +
          '<p>Leave this off if your printer also reports usage. Deductions need linked copies, grams and a pinned spool. The log records skipped and uncertain results.</p>'
        : '<p>Send a notification when you record these events.</p>' +
          entries(eventsForDelivery)
            .map(([k, v]) => tick(k, v, old?.events.includes(k)))
            .join('')) +
      (name === 'discord'
        ? '<p>This sends notifications to Discord over the internet.</p>'
        : '<p>Choose a trusted LAN or loopback IP. HTTP sends data without encryption.</p>'),
    'Save and enable',
    async (d) => {
      await api('services/' + name, {
        enabled: true,
        endpoint: d.endpoint,
        token: d.token || '',
        automatic: !!d.automatic,
        events: Object.keys(eventsForDelivery).filter((k) => d[k]),
      })
      if (spool) {
        await snapshot()
        render()
      }
      await actions.services()
    }
  )
}
actions.disableService = async (name) => {
  await api('services/' + name, { enabled: false })
  if (name === 'spoolman') {
    await snapshot()
    render()
  }
  await actions.services()
}
actions.readSpools = async () => {
  let result
  try {
    result = await api('spoolman', {})
  } finally {
    if (me && !offline) {
      await snapshot()
      render()
    }
  }
  const { count, skipped } = result
  closeModal()
  await go('stock')
  notice(
    count +
      ' spools updated. ' +
      skipped +
      ' without a usable color or material. Refresh after posting usage.'
  )
}
actions.deliveries = async (build) => {
  local.deliveryBuild = typeof build === 'string' ? build : ''
  const { history } = await api('services')
  const rows = history
    .filter((x) => !local.deliveryBuild || x.details.build === build)
    .map((x) => {
      const d = x.details,
        spool = x.service === 'spoolman',
        pending = x.status === 'review',
        unknown = x.status === 'unknown'
      const action = (name, label) => btn('answer ' + x.id + ' ' + name, label)
      const control =
        pending || unknown || x.status === 'failed'
          ? `<div class="row">${unknown && spool ? action('deducted', 'Already deducted') : ''}${pending ? action('send', 'Deduct') : action('retry', 'Retry')}${action('dismiss', 'Dismiss')}</div>`
          : ''
      const line = spool
        ? esc(S.stock.spools[d.spool]?.label || 'No pinned spool') +
          ' · ' +
          grams(d.grams) +
          ' for ' +
          (d.units === 1 ? '1 copy' : d.units + ' copies') +
          (d.before != null
            ? ' · before ' + grams(d.before) + ' · last stock ' + grams(S.stock.spools[d.spool]?.grams)
            : '')
        : eventsForDelivery[d.event]
      return `<article class="entry"><div class="row"><strong class="grow">${services[x.service]}</strong>${badge(nice(x.status), x.status === 'applied' ? 'ok' : '')}</div>
      <p>${date(x.at)} · ${line}</p>${unknown ? '<p class="warn">Check the destination before trying again.</p>' : ''}${control}</article>`
    })
    .join('')
  modal(
    'Delivery log',
    btn('deliveries' + (local.deliveryBuild ? ' ' + local.deliveryBuild : ''), 'Refresh', 'link', 'turn') +
      (rows || empty('No deliveries.'))
  )
}
actions.answer = (id, choice) => {
  const send = async () => {
    await api('deliveries/' + id + '/' + choice, {})
    await actions.deliveries(local.deliveryBuild)
  }
  if (choice === 'retry')
    ask(
      'Send again?',
      'Check the destination first. An earlier request may already have succeeded.',
      'Retry',
      send
    )
  else return send()
}
