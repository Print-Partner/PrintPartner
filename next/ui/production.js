async function downloadFile(path, body) {
  const response = await api(path, body, true)
  const name = response.headers.get('content-disposition')?.match(/filename="([^"]+)"/)?.[1] || 'PrintPartner.zip'
  const uri = URL.createObjectURL(await response.blob()),
    a = document.createElement('a')
  a.href = uri
  a.download = name
  document.body.append(a)
  a.click()
  a.remove()
  setTimeout(() => URL.revokeObjectURL(uri), 60000)
}
const exportFile = (k, kind, options = {}) =>
  downloadFile('export/' + k + '/' + kind, { version: S.version, ...options })
function exportsDialog(k) {
  const b = S.builds[k],
    selection = view === 'build' && key === k && tab === 'bench' ? local.bench.ids : []
  const left = b.pieces.filter((u) => !verified(u))
  const scopes = [
    ['all', 'All ' + b.pieces.length + ' copies'],
    ['remaining', 'Remaining ' + left.length],
    ...(selection.length ? [['selection', 'Selected ' + selection.length]] : []),
    ...b.batches.map((g) => ['batch.' + g.id, g.name + ' · ' + g.ids.length]),
  ]
  modal(
    'Export accepted plan',
    `<p>${esc(accept(b).name)} · revision ${b.revisions.length}. Downloads never change inspection credit.</p>${
      select('scope', 'Copies', scopes, selection.length ? 'selection' : 'all') +
      select('format', 'Format', [
        ['stl', 'STL pack with manifest'],
        ['kit', 'Reusable kit ZIP with assembly steps'],
        ['checklist', 'Printable offline checklist'],
        ['csv', 'CSV'],
        ['xlsx', 'Excel workbook'],
        ['manifest', 'Manifest JSON'],
      ]) +
      select('group', 'STL folders', ['role', 'part', 'material', 'color', 'source', 'flat'])
    }
    ${b.production.plates.length ? btn('platePack ' + k, 'All saved plates · 3MF ZIP', 'outline', 'download') : ''}`,
    'Download',
    async (d) => {
      const units =
        d.scope === 'selection'
          ? selection
          : d.scope.startsWith('batch.')
            ? b.batches.find((g) => g.id === d.scope.slice(6)).ids
            : []
      await exportFile(k, d.format, { units, remaining: d.scope === 'remaining', group: d.group })
      closeModal()
      notice('Download prepared. Check pieces after printing.')
    }
  )
}
const layout = (change) => commit({ op: 'layout', build: key, change })
function bedForm(mode) {
  const b = S.builds[key],
    p = accept(b),
    c = benchData(b)
  const old = b.production.plates.at(-1)?.bed
  const printers = entries(S.farm?.printers || {}).map(([id, s]) => [id, s.name])
  const scopes = [
    ['all', 'All remaining'],
    ...p.parts.map((a) => ['part.' + a.key, a.name]),
    ...new Set(p.parts.map((a) => 'role.' + a.role)),
    ...p.layers.map((l) => ['source.' + l.source, S.sources[l.source].name]),
    ...b.batches.map((g) => ['batch.' + g.id, g.name]),
  ]
  const choices = scopes.map((o) => (typeof o === 'string' ? [o, 'Role · ' + o.slice(5)] : o))
  const empty = mode === 'empty',
    assign = mode === 'assign'
  modal(
    empty ? 'Add empty plate' : assign ? 'Assign bed' : 'Arrange plates',
    (empty
      ? field('plate', 'Plate name', 'Plate ' + (b.production.plates.length + 1), 'text', 'required')
      : select('scope', 'Copies', choices)) +
      select('printer', 'Printer', [['', 'Manual bed'], ...printers], old?.printer) +
      field('name', 'Bed name', old?.name || 'Workshop', 'text', 'required') +
      `<div class="fields">${field('width', 'Width (mm)', old?.width || 250, 'number', 'min=10 max=5000 step="any" required') + field('depth', 'Depth (mm)', old?.depth || 250, 'number', 'min=10 max=5000 step="any" required') + field('margin', 'Edge margin (mm)', old?.margin ?? 5, 'number', 'min=0 step="any" required')}</div>` +
      (mode === 'arrange'
        ? tick('separate', 'Separate colors and materials', true) +
          '<p>Pinned and verified copies stay in place. Existing bed assignments take precedence. Allow 2 mm between parts.</p>'
        : ''),
    empty ? 'Create plate' : assign ? 'Assign' : 'Arrange',
    (d) => {
      const printer = S.farm?.printers?.[d.printer]
      const bed = {
        name: d.name,
        printer: d.printer || null,
        model: printer?.model || '',
        width: +d.width,
        depth: +d.depth,
        margin: +d.margin,
      }
      if (empty) return layout({ kind: 'empty', name: d.plate, bed })
      const units = b.pieces
        .filter((u) => {
          const part = c.parts.get(u.part)
          return (
            !verified(u) &&
            [
              'all',
              'part.' + u.part,
              'role.' + part.role,
              'source.' + part.source,
              'batch.' + c.batch.get(u.id)?.id,
            ].includes(d.scope)
          )
        })
        .map((u) => u.id)
      if (!units.length) throw Error('Choose a group with outstanding copies.')
      return layout(
        assign ? { kind: 'assign', units, bed } : { kind: 'arrange', units, bed, separate: !!d.separate }
      )
    }
  )
  const f = $('dialog form')
  f.elements.printer.onchange = (e) => {
    const printer = S.farm?.printers?.[e.target.value]
    if (printer) for (const k of ['width', 'depth', 'name']) f.elements[k].value = printer[k]
  }
}
function plateCanvas(plate, c, p) {
  const bed = plate.bed
  const boxes = plate.items
    .map((a, i) => {
      const u = c.byId.get(a.unit),
        part = c.parts.get(u.part)
      const dims = layerFiles(p.layers.find((l) => l.source === part.source)).find(
        (f) => f.path === part.path
      ).dimensions
      const [w, h] = a.angle % 180 ? [dims[1], dims[0]] : dims
      const label = c.name(u) + (a.pinned ? ' · pinned' : '')
      return `<button type="button" class="pieceBox" data-drag="${a.unit}" data-act="position ${a.unit}" aria-label="${esc(label)}" title="${esc(label)}"
      style="left:${(a.x / bed.width) * 100}%;bottom:${(a.y / bed.depth) * 100}%;width:${(w / bed.width) * 100}%;height:${(h / bed.depth) * 100}%;background:${part.color}">${a.pinned ? '◆' : i + 1}</button>`
    })
    .join('')
  return `<div class="bed" data-plate="${plate.id}" style="aspect-ratio:${bed.width}/${bed.depth}">${boxes}</div>`
}
function platePanel(b, p, g, c) {
  const { bed } = g
  const left = c.left(g.items.map((i) => i.unit))
  const rows = g.items.map((d, i) => {
    const u = c.byId.get(d.unit)
    return `<div class="entry row"><div class="grow">${i + 1}. ${esc(c.name(u))} ${d.pinned ? '◆' : ''}<p class="small">${+d.x.toFixed(2)}, ${+d.y.toFixed(2)} mm · ${d.angle}° · ${nice(u.mark)}</p></div>${editable(b) && !verified(u) ? tool('position ' + u.id, 'Move ' + c.name(u), 'pen') : ''}</div>`
  })
  return block(
    g.name,
    `<p>${esc(bed.name)} · ${bed.width} × ${bed.depth} mm · ${bed.margin} mm edge</p>${plateCanvas(g, c, p)}
    <details><summary>${g.items.length} copies · ${left.length} outstanding</summary>${rows.join('')}</details>
    <div class="row">${g.items.length ? btn('plateDownload ' + g.id, '3MF', 'outline', 'download') : ''}${editable(b) && left.length ? btn('plateCheck ' + g.id, 'Check plate', 'primary', 'checked') : ''}${g.items.length && editable(b) && enabled('slicing', true) ? slicerActions(g) : ''}</div>`
  )
}
sections.production = (b, p) => {
  const c = benchData(b),
    prod = b.production
  const placed = new Set(prod.plates.flatMap((g) => g.items.map((i) => i.unit)))
  const free = b.pieces.filter((u) => !verified(u) && !placed.has(u.id))
  const prior = prod.saved.filter((r) => r.plan === b.revisions.at(-1).id)
  const buttons = editable(b)
    ? btn('bed assign', 'Assign bed') +
      btn('bed empty', 'New plate', 'outline', 'plus') +
      btn('bed arrange', 'Arrange plates', 'primary', 'grid')
    : ''
  return `<div class="row strip"><span class="grow">${prod.plates.length} plates · ${free.length} unplaced · ${entries(prod.assigned).length} assigned</span>${buttons}</div>
    ${typeof buildJobs === 'function' ? buildJobs(key) : ''}
    <div class="grid plates">${prod.plates.map((g) => platePanel(b, p, g, c)).join('')}</div>
    ${prod.plates.length ? `<div class="row sub">${btn('platePack ' + key, 'Download plate bundle', 'outline', 'download')}${prior.length ? btn('pastLayouts', 'Earlier layouts', 'link', 'clock') : ''}</div>` : empty('Arrange unverified pieces on a bed. Download or check a plate without connecting a printer.')}
    ${
      free.length && prod.plates.length
        ? block(
            'Unplaced',
            `<div class="row">${free
              .slice(0, 150)
              .map((u) => btn('position ' + u.id, c.name(u), 'outline', 'plus'))
              .join('')}</div>`
          )
        : ''
    }`
}
function position(id, override) {
  const b = S.builds[key],
    c = benchData(b),
    plates = b.production.plates
  if (verified(c.byId.get(id)) || !editable(b)) return
  const g = plates.find((p) => p.items.some((x) => x.unit === id)),
    p = g || plates[0]
  const old = override ||
    g?.items.find((i) => i.unit === id) || { x: p.bed.margin, y: p.bed.margin, angle: 0, pinned: false }
  modal(
    'Move ' + c.name(c.byId.get(id)),
    select(
      'plate',
      'Plate',
      plates.map((p) => [p.id, p.name + ' · ' + p.bed.name]),
      p.id
    ) +
      `<div class="fields">${field('x', 'X (mm)', old.x, 'number', 'min="0" step="any" required') + field('y', 'Y (mm)', old.y, 'number', 'min="0" step="any" required') + select('angle', 'Rotation', [0, 90, 180, 270], old.angle)}</div>${tick('pin', 'Pin when arranging', old.pinned)}${g ? btn('unplace ' + id, 'Unplace copy', 'link') : ''}`,
    'Save position',
    (d) =>
      layout({
        kind: 'position',
        plate: d.plate,
        item: { unit: id, x: +d.x, y: +d.y, angle: +d.angle, pinned: !!d.pin },
      })
  )
}
document.addEventListener('pointerdown', (e) => {
  const node = e.target.closest('[data-drag]')
  if (!node || e.button !== 0) return
  const bed = node.parentNode,
    rect = bed.getBoundingClientRect(),
    id = node.dataset.drag
  const plate = S.builds[key].production.plates.find((p) => p.id === bed.dataset.plate)
  const item = plate.items.find((i) => i.unit === id)
  node.setPointerCapture(e.pointerId)
  const reset = () => {
    node.style.translate = ''
    node.onpointermove = node.onpointerup = node.onpointercancel = null
  }
  node.onpointermove = (ev) => {
    node.style.translate = `${ev.clientX - e.clientX}px ${ev.clientY - e.clientY}px`
  }
  node.onpointercancel = reset
  node.onpointerup = (ev) => {
    const dx = ev.clientX - e.clientX,
      dy = ev.clientY - e.clientY
    reset()
    if (Math.hypot(dx, dy) < 4) return
    node.addEventListener('click', (v) => v.stopPropagation(), { once: true })
    position(id, {
      ...item,
      x: +(item.x + (dx * plate.bed.width) / rect.width).toFixed(2),
      y: +(item.y - (dy * plate.bed.depth) / rect.height).toFixed(2),
    })
  }
})
Object.assign(actions, {
  exports: exportsDialog,
  pack: () => exportFile(key, 'stl', { units: local.bench.ids }),
  platePack: (k) => exportFile(k, 'plates'),
  bed: bedForm,
  position: (id) => position(id),
  unplace: (unit) => layout({ kind: 'unplace', unit }),
  pastLayouts: () =>
    modal(
      'Earlier layouts',
      S.builds[key].production.saved
        .filter((r) => r.plan === S.builds[key].revisions.at(-1).id)
        .map((r) =>
          btn(
            'restoreLayout ' + r.id,
            date(S.history.find((e) => e.id === r.id).at) + ' · ' + r.plates.length + ' plates'
          )
        )
        .join('')
    ),
  restoreLayout: (revision) => layout({ kind: 'restore', revision }),
  plateDownload: (plate) => exportFile(key, 'plate', { plate }),
  pickPlate: () =>
    modal(
      'Check a plate',
      S.builds[key].production.plates.map((g) => btn('plateCheck ' + g.id, g.name)).join('') ||
        empty('Arrange a plate in Production first.')
    ),
  plateCheck: (id) => {
    const b = S.builds[key],
      g = b.production.plates.find((g) => g.id === id),
      ids = benchData(b).left(g.items.map((x) => x.unit))
    if (!ids.length) throw Error('There are no outstanding copies on this plate.')
    inspect(ids, null, null, null, id)
  },
})
