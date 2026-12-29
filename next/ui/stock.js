const grams = (v) => (v == null ? 'Unknown' : +v.toFixed(2) + ' g')
const labelItem = (i) => [i.name, i.specification].filter(Boolean).join(' · ')
const stockChange = (change) => commit({ op: 'stock', change })
function availability(id) {
  const item = S.stock.items[id]
  const reserved = values(S.builds).reduce((n, b) => n + (b.supply[id]?.reserved || 0), 0)
  const free = item.on_hand - reserved
  return `<p>${item.on_hand} ${esc(item.unit)} on hand · ${reserved} reserved · ${free < 0 ? badge(-free + ' over-reserved', 'warn') : free + ' available'}</p>`
}
function spoolRow(k, s) {
  const stale = s.provider && s.provider !== local.stockAccount
  const receipts = entries(S.stock.deductions).filter(([, d]) => d[0] === k && d[1] > 0)
  return `<div class="row entry"><div class="grow"><strong><i class="dot" style="background:${s.color}"></i> ${esc(s.label)}</strong><p>${esc(s.material)} · ${esc(s.color)} · ${stale ? 'Stock unknown' : grams(s.grams)}</p>${stale && s.grams != null ? badge('Last recorded · ' + grams(s.grams), 'warn') : ''} ${s.provider ? badge('Spoolman ' + s.remote) : ''}</div>
    ${owner() && !s.provider ? btn('consume ' + k, 'Use') + tool('spool ' + k, 'Edit ' + s.label, 'pen') : ''}</div>
    ${receipts.length ? `<details><summary>Consumption</summary>${receipts.map(([id, d]) => `<div class="row"><span class="grow">${grams(d[1])} used</span>${owner() ? btn('reverseGram ' + id, 'Reverse', 'link', 'undo') : ''}</div>`).join('')}</details>` : ''}`
}
pages.stock = () =>
  title(
    'Stock',
    owner()
      ? btn('item', 'Add hardware', 'outline', 'plus') + btn('spool new', 'Add spool', 'primary', 'plus')
      : ''
  ) +
  `<div class="split">${block(
    'Shared hardware',
    entries(S.stock.items)
      .map(
        ([id, i]) =>
          `<div class="entry"><div class="row"><div class="grow"><strong>${esc(labelItem(i))}</strong>${availability(id)}</div>${owner() ? btn('adjust ' + id, 'Adjust') : ''}</div>${entries(
            S.builds
          )
            .filter(([, b]) => b.supply[id]?.reserved)
            .map(
              ([k, b]) =>
                `<div class="row"><span class="grow">${esc(accept(b).name)} ${b.archived ? '(archived)' : ''} · ${b.supply[id].reserved} reserved</span>${owner() ? btn('releaseStock ' + id + ' ' + k, 'Release', 'link') : ''}</div>`
            )
            .join('')}</div>`
      )
      .join('') || empty('Add hardware here and assign requirements in Plan.')
  )}
    ${block(
      'Filament',
      (values(S.stock.spools).some((s) => s.provider && s.provider !== local.stockAccount)
        ? '<p class="warn">Refresh Spoolman inventory to use saved balances for planning.</p>'
        : '') +
        entries(S.stock.spools)
          .map(([id, s]) => spoolRow(id, s))
          .join('') || empty('Track color, material and grams for each physical spool.'),
      owner() ? btn('services', 'Spoolman') : ''
    )}</div>`
function filamentReport(e) {
  const row = (label, n) => `<article class="entry"><strong>${esc(label)}</strong>
    <p>${n.pieces} pieces · ${grams(n.grams)} known ${n.unknown ? ' · ' + n.unknown + ' unknown weights' : ''}</p><p>Stock ${grams(n.stock)} · matching total ${grams(n.total)} · ${n.short == null ? 'shortfall unknown' : n.short ? badge(grams(n.short) + ' short', 'warn') : badge('Enough', 'ok')}</p></article>`
  return block(
    'Filament for remaining copies',
    (values(S.stock.spools).some(
      (s) =>
        s.provider &&
        s.provider !== local.stockAccount &&
        Object.hasOwn(e.materials, s.color.toUpperCase() + ' · ' + s.material.trim().toLowerCase())
    )
      ? '<p class="warn">Some weights need a Spoolman refresh. Saved balances are in Stock.</p>'
      : '') +
      entries(e.materials)
        .map(([k, n]) => row(k, n))
        .join('') +
      (entries(e.pinned).length
        ? '<h3>Assigned spools</h3>' +
          entries(e.pinned)
            .map(([k, n]) => row(S.stock.spools[k].label, n))
            .join('')
        : '') || '<p>No remaining demand.</p>'
  )
}
function supplyLine(b, id, r) {
  const s = b.supply[id] || {
    received: 0,
    reserved: 0,
    ordered: 0,
    used_kit: 0,
    used_shared: 0,
    installed: 0,
  }
  const used = s.used_kit + s.used_shared
  const need = Math.max(0, r.required - s.received - s.reserved - used)
  return `<div class="entry"><div class="row"><div class="grow"><strong>${esc(labelItem(S.stock.items[id]))}</strong><p>${r.required} required · ${r.expected} expected in kit · ${s.received + s.used_kit} received</p></div>${editable(b) && Object.hasOwn(accept(b).hardware, id) ? btn('buildStock ' + id, 'Record') : owner() && s.reserved ? btn('releaseStock ' + id + ' ' + key, 'Release') : ''}</div>
    <p>${s.received} in kit · ${s.reserved} reserved · ${s.ordered} on order</p><p>${s.used_kit} used from kit · ${s.used_shared} used from shared · ${s.installed} installed</p>
    <div class="row">${badge(need + ' short in hand', need ? 'warn' : 'ok')}${badge(Math.max(0, need - s.ordered) + ' left to source')}</div></div>`
}
sections.hardware = (b, p) =>
  block(
    'Hardware',
    [...new Set([...Object.keys(p.hardware), ...Object.keys(b.supply)])]
      .map((id) => supplyLine(b, id, p.hardware[id] || { required: 0, expected: 0 }))
      .join('') || empty('Add hardware requirements to Plan.'),
    btn('go build ' + key + ' plan', 'Edit in Plan', 'link', 'pen')
  )
sections.overview = (b, p) => {
  const e = estimates[key],
    n = b.pieces.filter((u) => u.mark === 'fitted').length
  return `<div class="split"><div class="flow">${block(
    'Build overview',
    `<p>Revision ${b.revisions.length} · ${plural(p.parts.length, 'part')} · ${n} of ${b.pieces.length} fitted</p>${p.brief ? `<p class="text">${esc(p.brief)}</p>` : ''}${S.settings.orders && p.order.request ? `<h3>Customer request</h3><p class="text">${esc(p.order.request)}</p>` : ''}
    ${p.pending.map((t) => badge(t, 'warn')).join(' ')}<div class="row">${nextLink(key, 'primary') + btn('documents', 'Kit documents', 'outline', 'file')}</div>`
  )}
    ${enabled('quotes', e.grams > 0 || e.minutes > 0) ? block('Remaining cost estimate', `<p>${grams(e.grams)} · ${e.minutes} minutes recorded</p><strong>${e.quote == null ? 'Incomplete estimate' : esc(S.settings.currency || 'USD') + ' ' + e.quote.toFixed(2)}</strong><p>${e.unknown_times} times unknown · ${e.unknown_weights} weights unknown</p><p>Machine time ${S.settings.machine_hour}/h · material ${S.settings.kg_cost}/kg</p>`) : ''}
    ${enabled('hardware', entries(p.hardware).length > 0) ? sections.hardware(b, p) : ''}
    ${block(
      'Pinned sources',
      p.layers
        .map((l) => {
          const s = S.sources[l.source],
            v = s.versions.findIndex((r) => r.id === l.version) + 1
          return `<p>${esc(s.name)} · v${v} ${s.versions.length > v ? badge('Update available') : ''}</p>`
        })
        .join('')
    )}</div>
    <div class="flow">${filamentReport(e)}${owner() ? btn('deliveries ' + key, 'Filament deductions') : ''}${typeof loadedReport === 'function' ? loadedReport(p) : ''}</div></div>`
}
function requirements() {
  return planModal((p) => {
    const rows = entries(S.stock.items)
    if (!rows.length) return actions.item()
    modal(
      'Hardware requirements',
      '<p>Enter expected contents separately. Only receipts count as on hand.</p>' +
        rows
          .map(
            ([id, item]) =>
              `<div class="entry"><strong>${esc(labelItem(item))}</strong><div class="fields">${field(id + '.required', 'Required', p.hardware[id]?.required ?? 0, 'number', 'min="0"') + field(id + '.expected', 'Expected in kit', p.hardware[id]?.expected ?? 0, 'number', 'min="0"')}</div></div>`
          )
          .join('') +
        btn('item', 'Add item', 'link', 'plus'),
      'Save requirements',
      (d) =>
        changePlan((p) => {
          for (const [id] of rows) {
            const required = +d[id + '.required'],
              expected = +d[id + '.expected']
            if (required || expected || S.builds[key].supply[id]) p.hardware[id] = { required, expected }
            else delete p.hardware[id]
          }
        })
    )
  })
}
function adjust(item, build, choices) {
  const i = S.stock.items[item]
  modal(
    labelItem(i),
    availability(item) +
      select('mode', 'Record', choices) +
      field('amount', 'Quantity (' + i.unit + ')', 1, 'number', 'min="0" required'),
    'Record quantity',
    (d) => stockChange({ kind: 'adjust', item, build, mode: d.mode, amount: +d.amount })
  )
}
const movements = [
  ['kit', 'Confirm kit delivery'],
  ['reserve', 'Reserve from shared stock'],
  ['release', 'Release reservation'],
  ['order', 'Place on order'],
  ['receive_order', 'Receive from order'],
  ['use_kit', 'Use from kit'],
  ['use_shared', 'Use reserved stock'],
  ['install', 'Mark used pieces installed'],
  ['uninstall', 'Remove installed hardware'],
  ['correct_kit', 'Correct excess delivery'],
  ['cancel_order', 'Cancel outstanding quantity'],
  ['return_kit', 'Return used to kit'],
  ['return_shared', 'Return used to reservation'],
]
Object.assign(actions, {
  requirements,
  item: () =>
    modal(
      'New hardware',
      field('name', 'Name', '', 'text', 'required') +
        field('specification', 'Specification or size') +
        field('unit', 'Unit', 'pcs', 'text', 'required') +
        field('on_hand', 'Shared stock on hand', 0, 'number', 'min=0 required'),
      'Add item',
      async (d) => {
        await stockChange({ kind: 'hardware', item: { ...d, on_hand: +d.on_hand } })
        if (view === 'build' && tab === 'plan') await requirements()
      }
    ),
  spool: (id) => {
    const old = S.stock.spools[id] || {}
    modal(
      old.label ? 'Update spool' : 'Add spool',
      field('label', 'Label', old.label, 'text', 'required') +
        field('material', 'Material', old.material, 'text', old.label ? 'readonly' : 'required') +
        field('color', 'Color', old.color || '#e75427', 'color', old.label ? 'disabled' : '') +
        field('grams', 'Grams remaining (blank if unknown)', old.grams, 'number', 'min="0" step="any"'),
      'Save spool',
      (d) =>
        stockChange({
          kind: 'spool',
          id: id === 'new' ? null : id,
          spool: { ...old, ...d, grams: d.grams === '' ? null : +d.grams },
        })
    )
  },
  adjust: (i) =>
    adjust(i, null, [
      ['receive', 'Receive more'],
      ['count', 'Correct on-hand total'],
    ]),
  buildStock: (i) => adjust(i, key, movements),
  releaseStock: (i, k) => adjust(i, k, [['release', 'Release reservation']]),
  consume: (k) =>
    modal(
      'Use filament',
      field('grams', 'Grams used', '', 'number', 'step="any" min=".001" required'),
      'Record use',
      (d) => stockChange({ kind: 'consume', spool: k, receipt: uid(), grams: +d.grams })
    ),
  reverseGram: (receipt) => stockChange({ kind: 'return', receipt }),
  bom: () =>
    planModal(() =>
      modal(
        'Import hardware BOM',
        field('file', 'Configurator CSV or tab-separated file', '', 'file', 'required') +
          '<p>Use the bill of materials for your configuration. Sourcing guide quantities can differ. Include Item and Quantity. Use Specification or Size for different versions.</p>',
        'Compare',
        async (d) => {
          const { lines, matched, base } = await api('bom', d.file)
          const requirements = working(S.builds[key]).hardware
          modal(
            'Compare hardware quantities',
            '<p>Only checked requirements change. Receipts and shared stock stay separate.</p>' +
              lines
                .map((l, i) => {
                  const prior = requirements[matched[i]]?.required
                  return tick(
                    'choice',
                    labelItem(l) + ' · ' + (prior ?? 'New') + ' → ' + l.count,
                    prior == null,
                    `value="${i}"`
                  )
                })
                .join(''),
            'Apply selected',
            (_, f) =>
              commit(
                { op: 'bom', build: key, lines: new FormData(f).getAll('choice').map((i) => lines[i]) },
                null,
                base
              )
          )
        }
      )
    ),
})
