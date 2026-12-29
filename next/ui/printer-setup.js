async function openConnection(id, suggested = '') {
  if (!serviceOn('farm')) {
    modal('Communication is off', btn('go settings', 'Open Settings'))
    return
  }
  const p = S.farm.printers[id]
  const saved = await api('connect/' + id)
  const discover = lookupDrivers.includes(p.driver)
  const canRemember = discover && !saved.endpoint && !saved.unavailable
  modal(
    'Connect ' + p.name,
    (suggested && canRemember
      ? '<p>Profile saved. Save just the address to keep communication off, or enter the connection details and enable it now.</p>' +
        addressInput(p.driver, suggested)
      : addressFields(p.driver, saved.endpoint)) +
      (p.driver === 'prusa_link'
        ? field('user', 'Digest username (leave blank for API key)', saved.user)
        : '') +
      (p.driver === 'home_assistant'
        ? field(
            'serial',
            'Printer entity ID',
            saved.serial,
            'text',
            'required placeholder="sensor.printer_state"'
          )
        : '') +
      (p.driver === 'bambu'
        ? field('serial', 'Serial', saved.serial, 'text', 'required') +
          area('certificate', 'Trusted LAN CA certificate (PEM)', saved.certificate, 'required')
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
      '<p class="small">Use a trusted network. HTTP is unencrypted. Credentials stay on this host.</p>' +
      (canRemember
        ? '<p class="small">Leave sign-in details blank to save the address with communication off.</p>'
        : '<p class="small">Leave the key blank to keep the saved key at the same address.</p>' +
          btn('disablePrinter ' + id, 'Disable communication', 'danger')),
    'Save and enable',
    async (d) => {
      await api('connect/' + id, { ...d, enabled: true })
      closeModal()
      await refreshFarm()
      notice('Communication enabled.')
    }
  )
  if (discover && !(suggested && canRemember)) watchAddress(p.driver, id)
  else
    $('dialog [name=endpoint]').oninput = () => {
      $('dialog [name=secret]').value = ''
    }
  if (canRemember) {
    const submit = $('dialog button[type=submit]')
    submit.insertAdjacentHTML('beforebegin', btn('rememberAddress ' + id, 'Save address only', 'primary'))
    submit.className = 'outline'
    // Pressing Enter in a text field must not enable polling.
    submit.form.onkeydown = (e) => {
      if (e.key === 'Enter' && e.target.matches('input')) e.preventDefault()
    }
  }
}

const lookupDrivers = ['prusa_link', 'moonraker', 'bambu']

// Editable suggestions from PrusaSlicer's Prusa Research profiles, version 2.4.14.
// A hostname identifies neither the physical printer nor the installed nozzle.
const prusaModels = new Map([
  ['prusa-core-one', ['Prusa CORE One', 250, 220, 270]],
  ['prusa-core-one-l', ['Prusa CORE One L', 300, 300, 330]],
  ['prusa-xl', ['Prusa XL', 360, 360, 360]],
  ['prusa-mk4', ['Prusa MK4', 250, 210, 220]],
  ['prusa-mk3-5', ['Prusa MK3.5', 250, 210, 210]],
  ['prusa-mini', ['Prusa MINI', 180, 180, 180]],
])

// Only the overlap is usable by both H2D nozzles. See docs/discovery.md.
const h2dVolumes = [
  { id: 'dual', label: 'Dual nozzle', width: 300, depth: 320, height: 320 },
  { id: 'single', label: 'Single nozzle', width: 325, depth: 320, height: 325 },
]

actions.findPrinter = (scope) => {
  if (!serviceOn('farm')) {
    modal(
      'Communication is off',
      '<p>Enable Farm in Settings to search your local network. You can still add a printer manually for planning.</p>' +
        `<div class="row">${btn('go settings', 'Open Settings', 'primary') + btn('printer new', 'Add manually')}</div>`
    )
    return
  }
  if (scope === 'all') findAllPrinters()
  else findPrinter('prusa_link')
}

function findPrinter(driver, picked) {
  modal(
    'Find printers',
    select(
      'driver',
      'Connection type',
      lookupDrivers.map((k) => [k, driverLabel[k]]),
      driver
    ) +
      addressFields(driver, '', true) +
      '<p class="small">Compare the address with the printer screen. You can review a printer without contacting it.</p>',
    'Review printer',
    ({ endpoint }) => lookup.review(endpoint)
  )
  const lookup = watchAddress(driver)
  if (picked) lookup.choose(picked)
  $('dialog [name=driver]').onchange = (e) => {
    lookup.stop()
    findPrinter(e.target.value)
  }
}

function addressInput(driver, endpoint) {
  const example =
    driver === 'bambu'
      ? 'https://192.168.1.10:8883'
      : 'http://192.168.1.10' + (driver === 'moonraker' ? ':7125' : '')
  return field(
    'endpoint',
    'Local address including protocol and port',
    endpoint,
    'url',
    'required placeholder="' + example + '"'
  )
}

function addressFields(driver, endpoint, first = false) {
  const discover = lookupDrivers.includes(driver)
  const bambu = driver === 'bambu'
  const hint = bambu
    ? 'Leave blank to listen for Bambu announcements for up to 12 seconds, or enter a short DNS name.'
    : driver === 'prusa_link'
      ? 'Leave blank to check Prusa factory names and local announcements.'
      : 'Leave blank for announcements or enter a name to check local DNS.'
  return (
    (discover
      ? `<div class="printerSearch">
    <div class="row"><label class="field">Local hostname (optional)<input id="printerHost" maxlength="63" autocomplete="off" spellcheck="false" placeholder="e.g. studio-printer"></label>
    <button type="button" class="outline" id="findPrinters">${icon('search')}${first ? 'Search' : 'Find printers'}</button></div>
    <div id="foundPrinters" role="status" class="small">${hint}</div></div>`
      : '') +
    `<div class="row printerAddress">${addressInput(driver, endpoint)}
    ${discover && !bambu ? '<button type="button" class="outline" id="checkAddress">Check address</button>' : ''}</div>`
  )
}

function checkMessage(reply) {
  switch (reply.outcome) {
    case 'status':
      return (
        [
          'Status received',
          driverLabel[reply.driver],
          reply.state,
          reply.version && 'Version ' + reply.version,
          reply.nozzle_mm && 'Nozzle ' + reply.nozzle_mm + ' mm',
        ]
          .filter(Boolean)
          .join(' · ') + '. No settings changed.'
      )
    case 'login_required':
      return 'This address answered and requires a login. Confirm the printer before entering credentials.'
    case 'mismatch':
      return 'The reply did not match ' + driverLabel[reply.driver] + '. Check the connection type and port.'
    case 'unreachable':
      return 'Printer not reachable. Check its address, power and network.'
    default:
      return 'The service did not return status. Check the printer and try again.'
  }
}

function watchAddress(driver, id) {
  const input = $('#printerHost')
  const address = $('dialog [name=endpoint]')
  const find = $('#findPrinters')
  const check = $('#checkAddress')
  const box = $('#foundPrinters')
  let pending, selection, nozzle
  const cancel = () => pending?.abort()
  const closed = () => {
    if (!box.isConnected) stop()
  }
  const stop = () => {
    cancel()
    dialog.removeEventListener('close', closed)
  }
  const reset = () => {
    cancel()
    box.replaceChildren()
    $('dialog #error').replaceChildren()
  }
  const edited = () => {
    const key = $('dialog [name=secret]')
    if (key) key.value = ''
    reset()
    selection = nozzle = undefined
  }
  const choose = (c) => {
    edited()
    address.value = c.endpoint
    selection = c
    box.textContent = id
      ? 'Address selected. Communication settings are unchanged.'
      : 'Address selected. Review the printer to continue.'
    address.focus()
  }
  async function request(path, body, status) {
    reset()
    const controller = (pending = new AbortController())
    box.textContent = status
    try {
      const result = await api(path, body, false, controller.signal)
      if (!controller.signal.aborted && box.isConnected) return result
    } catch (err) {
      if ((controller.signal.aborted || !box.isConnected) && err.status !== 401) return
      box.replaceChildren()
      throw err
    }
  }
  async function lookup(searching) {
    const hostname = input.value.trim()
    if (!searching && !address.reportValidity()) return
    const path = (searching ? 'nearby/' : 'identify/') + (id || 'by-driver/' + driver)
    const status = searching
      ? hostname
        ? 'Looking up the local hostname…'
        : driver === 'bambu'
          ? 'Listening for Bambu announcements for up to 12 seconds…'
          : 'Finding printers on the local network…'
      : 'Checking the address without credentials…'
    const reply = await request(path, searching ? { hostname } : { endpoint: address.value }, status)
    if (!reply) return
    if (!searching) {
      nozzle = reply.nozzle_mm
      box.textContent = checkMessage(reply)
      return
    }
    showCandidates(box, reply, choose, driver === 'bambu' && !hostname ? noBambuResults : undefined)
    if (reply.candidates.some((c) => c.dns))
      box.insertAdjacentHTML('afterbegin', '<p>DNS may list offline printers.</p>')
  }
  find.onclick = () => lookup(true).catch(fail)
  if (check) check.onclick = () => lookup(false).catch(fail)
  dialog.addEventListener('close', closed)
  input.oninput = reset
  address.oninput = edited
  input.onkeydown = (e) => {
    if (e.key === 'Enter') {
      e.preventDefault()
      if (!e.repeat) find.click()
    }
  }
  return {
    stop,
    choose,
    async review(raw) {
      const reviewed = await request('printer-address', { endpoint: raw }, 'Checking address format…')
      if (!reviewed) return
      stop()
      const { endpoint } = reviewed
      const candidate = selection?.endpoint === endpoint ? selection : undefined
      const label = candidate?.label || ''
      const preset = driver === 'prusa_link' && prusaModels.get(candidate?.dns_name)
      const [prusa, width, depth, height] = preset || []
      const volumes = driver === 'bambu' && candidate?.bambu_model === 'H2D' ? h2dVolumes : undefined
      const size = volumes?.[0] || { width, depth, height }
      printerEditor('new', {
        endpoint,
        volumes,
        profile: {
          name: candidate?.mdns ? label : prusa || label,
          model: volumes ? 'Bambu Lab H2D' : prusa,
          width: size.width,
          depth: size.depth,
          height: size.height,
          nozzle,
          driver,
        },
      })
    },
  }
}

actions.rememberAddress = async (id) => {
  const form = $('dialog form')
  const d = formValues(form)
  if (!form.elements.endpoint.reportValidity()) return
  if (d.secret || d.user || d.certificate || d.serial)
    throw Error('Clear the sign-in details to save only the address.')
  await api('connect/' + id, { endpoint: d.endpoint, enabled: false })
  closeModal()
  await refreshFarm()
  notice('Address saved. Communication is off.')
}

const noBambuResults =
  'No Bambu announcements or matching DNS names. Check that the workshop can receive UDP 1990 and 2021 on the printer LAN, or enter a known address.'

function showCandidates(
  box,
  { candidates, warnings },
  choose,
  emptyText = 'No matching printers found. Enter the local address below.'
) {
  const sources = (c) =>
    [c.dns && (c.mdns || c.ssdp ? 'DNS' : 'Local DNS'), c.mdns && 'mDNS', c.ssdp && 'Bambu SSDP']
      .filter(Boolean)
      .join(' + ')
  box.innerHTML =
    warnings.map((w) => `<p class="warn">${esc(w)}</p>`).join('') +
    (candidates.length
      ? candidates
          .map(
            (c, i) => `<div class="row entry">
        <div class="grow"><strong>${esc(c.label)}</strong>${c.bambu_model === 'H2D' ? ' · <span>Bambu Lab H2D</span>' : ''}<p>${esc(c.endpoint)}</p></div>
        ${badge(sources(c))}
        ${c.known ? badge('Already added · ' + c.known) : `<button type="button" class="outline" data-found="${i}">Use address</button>`}
      </div>`
          )
          .join('')
      : `<p>${esc(emptyText)}</p>`)
  for (const button of box.querySelectorAll('[data-found]'))
    button.onclick = () => choose(candidates[button.dataset.found])
}

function findAllPrinters() {
  const title = { prusa_link: 'PrusaLink', moonraker: 'Klipper · Moonraker', bambu: 'Bambu LAN' }
  const empty = {
    prusa_link: 'No PrusaLink announcements or matching DNS names.',
    moonraker: 'No Moonraker results. Try the printer’s local hostname.',
    bambu: noBambuResults,
  }
  modal(
    'Find all printers',
    '<p class="small">Compare each address with the printer screen. DNS can list offline printers. Choosing a result leaves communication off.</p>' +
      `<div id="foundPrinters" class="flow">${lookupDrivers
        .map(
          (driver) => `<section class="printerGroup" data-kind="${driver}">
       <div class="row"><strong class="grow">${title[driver]}</strong><span class="small" role="status">${driver === 'bambu' ? 'Listening · up to 12 seconds' : 'Searching…'}</span></div>
       <div class="small matches"></div></section>`
        )
        .join('')}</div>
     <footer class="row"><button type="button" class="outline" id="onePrinter">Enter name or address</button>
     <button type="button" id="repeatDiscovery">Search again</button>${btn('close', 'Close search', 'plain')}</footer>`,
    '',
    null,
    true
  )
  const results = $('#foundPrinters')
  const controller = new AbortController()
  const { signal } = controller
  const stop = () => {
    controller.abort()
    dialog.removeEventListener('close', closed)
  }
  const closed = () => {
    if (!results.isConnected) stop()
  }
  dialog.addEventListener('close', closed)
  $('#onePrinter').onclick = () => {
    stop()
    findPrinter('prusa_link')
  }
  $('#repeatDiscovery').onclick = () => {
    stop()
    findAllPrinters()
  }
  async function search(driver) {
    const section = results.querySelector('[data-kind="' + driver + '"]')
    const status = section.querySelector('[role=status]')
    const body = section.querySelector('.matches')
    let reply
    try {
      reply = await api('nearby/by-driver/' + driver, { hostname: '' }, false, signal)
    } catch (err) {
      if (signal.aborted || !results.isConnected) return
      if ([401, 403, 409].includes(err.status)) {
        stop()
        results.replaceChildren()
        fail(err)
      } else {
        status.textContent = 'Unavailable'
        body.textContent = err.message
      }
      return
    }
    if (signal.aborted || !results.isConnected) return
    status.textContent =
      reply.warnings.length && !reply.candidates.length ? 'Incomplete' : reply.candidates.length + ' found'
    showCandidates(
      body,
      reply,
      (c) => {
        stop()
        findPrinter(driver, c)
      },
      empty[driver]
    )
  }
  for (const driver of lookupDrivers) search(driver).catch(fail)
}
