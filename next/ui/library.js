function upload(source) {
  const old = S.sources[source]
  const inPlan = view === 'build' && tab === 'plan'
  modal(
    old ? 'New source revision' : 'Add local files',
    field('name', 'Source name', old?.name, 'text', 'required maxlength="128"') +
      field('category', 'Category', old?.category) +
      field('origin', 'Printables, MakerWorld or Thangs URL (optional)', '', 'url') +
      field('files', 'Files or ZIP', '', 'file', 'multiple') +
      field('folder', 'Or select a folder', '', 'file', 'webkitdirectory multiple') +
      '<p>Up to 5,000 files and 512 MiB in total. Adding a revision keeps earlier build files intact.</p>',
    inPlan ? 'Add to plan' : 'Save source',
    async (d, f) => {
      await flushDraft()
      const files = [...f.elements.files.files, ...f.elements.folder.files]
      if (!files.length) throw Error('Choose files or a folder.')
      const data = new FormData(),
        request = uid()
      data.append(
        'meta',
        JSON.stringify({
          base: S.version,
          request,
          name: d.name,
          category: d.category,
          origin: d.origin,
          source: source || null,
          paths: files.map((x) => x.webkitRelativePath || x.name),
        })
      )
      for (const file of files) data.append('file', file)
      busy++
      try {
        await api('source', data)
        await snapshot()
        closeModal()
        if (inPlan) await changePlan((p) => addLayer(p, request))
        else {
          render()
          actions.source(source || request)
        }
      } finally {
        busy--
      }
    }
  )
}
function showSource(id, v) {
  const s = S.sources[id],
    rev = s.versions[v] || s.versions.at(-1)
  const uses = entries(S.builds).filter(([, b]) => working(b).layers.some((l) => l.source === id))
  modal(
    s.name,
    `<div class="row">${badge(s.category || 'Local')}${badge(rev.reference)}${badge(plural(rev.files.length, 'file'))}</div>
    ${s.repository ? `<p>${esc(s.repository)} · ${esc(s.pin)}</p>` : ''}
    ${select(
      'version',
      'Saved revision',
      s.versions.map((r, i) => [i, 'v' + (i + 1) + ' · ' + date(r.at)]),
      s.versions.indexOf(rev)
    )}
    ${owner() ? `<div class="row">${!s.archived ? btn('startFrom ' + id, 'New build', 'primary', 'plus') + (s.repository ? btn('syncSource ' + id, 'Check update') : btn('revisionFiles ' + id, 'Update files')) : ''}${btn('sourceInfo ' + id, 'Details', 'outline', 'pen')}</div>` : ''}
    ${uses.length ? '<div class="row">Used by ' + uses.map(([k, b]) => btn('go build ' + k, working(b).name, 'link')).join('') + '</div>' : ''}
    ${rev.files.some((f) => ['manifest', 'document'].includes(f.kind)) ? btn('knowledge ' + id + ' ' + rev.id, 'Download document bundle', 'link', 'download') : ''}${field('paths', 'Search files', '', 'search')}<div id="sourceFiles" class="scroll"></div>`,
    '',
    null,
    true
  )
  $('[name=version]').onchange = (e) => showSource(id, +e.target.value)
  const input = $('dialog [name=paths]')
  input.oninput = () => {
    $('#sourceFiles').innerHTML = fileRows(
      rev.files.filter((f) => f.path.toLowerCase().includes(input.value.toLowerCase()))
    )
    paint($('#sourceFiles'))
  }
  input.oninput()
}
function fileRows(files) {
  return (
    files
      .slice(0, 200)
      .map(
        (f) => `<article class="entry row">
    ${f.dimensions ? model({ ...f, name: f.path, color: '#7785aa' }) : icon('file')}<div class="grow"><strong>${esc(f.path)}</strong><p class="small">${bytes(f.bytes)} · ${esc(f.dimensions ? f.dimensions.map((x) => +x.toFixed(2)).join(' × ') + ' mm' : f.kind)}</p></div>
    ${f.kind === 'step' ? btn('tree ' + f.hash, 'Part tree') + btn('stepMesh ' + f.hash, '3D preview', 'link', 'cube') : ''}${['manifest', 'document'].includes(f.kind) ? btn('document ' + f.hash, 'Read', 'link') : ''}
    <a class="button" href="/api/file/${f.hash}" download="${esc(f.path.split('/').at(-1))}" aria-label="Download ${esc(f.path)}">${icon('download')}</a></article>`
      )
      .join('') + (files.length > 200 ? '<p>Filter to see more files.</p>' : '') || empty('No matching files.')
  )
}
function libraryRows(q = '', category = '', archived = false) {
  q = q.trim().toLowerCase()
  const data = entries(S.sources).filter(
    ([, s]) => s.archived === archived && (!category || s.category === category)
  )
  return (
    data
      .map(([k, s]) => {
        const v = s.versions.at(-1)
        const files = v.files.filter((f) => [f.path, ...f.labels].join(' ').toLowerCase().includes(q))
        if (q && !s.name.toLowerCase().includes(q) && !files.length) return ''
        const f = files.find((x) => x.dimensions) || v.files.find((x) => x.dimensions)
        return `<article class="entry row">${f ? model({ ...f, name: s.name, color: '#6074aa' }) : icon('shelves')}<div class="grow"><button type="button" class="name" data-act="source ${k}">${esc(s.name)}</button><p class="small">${esc(s.category)} · v${s.versions.length} · ${plural(v.files.length, 'file')} ${s.watch ? '· watching' : ''}</p>${
          q
            ? `<p>${esc(
                files
                  .slice(0, 3)
                  .map((f) => f.path)
                  .join(', ')
              )}</p>`
            : ''
        }</div>${owner() && !s.archived ? btn('startFrom ' + k, 'New build', 'outline', 'plus') : ''}${tool('source ' + k, 'Open ' + s.name, 'right')}</article>`
      })
      .join('') || empty('No matching sources. Add models, documents or a kit folder.')
  )
}
pages.library = () =>
  title(
    'Library',
    owner()
      ? btn('monitor', 'Monitoring') +
          btn('imports', 'Source jobs') +
          btn('repository', 'GitHub repository') +
          btn('upload', 'Add files', 'primary', 'plus')
      : ''
  ) +
  `<div class="split"><div class="panel"><div id="libraryFilters" class="row">${
    field('global', 'Find sources and parts', '', 'search') +
    select('category', 'Category', [
      ['', 'All categories'],
      ...new Set(
        values(S.sources)
          .map((s) => s.category)
          .filter(Boolean)
      ),
    ]) +
    tick('archived', 'Archived')
  }</div><div id="folderUpdates"></div><div id="watchUpdates"></div><div id="libraryList">${libraryRows()}</div></div>
<div class="flow">${block(
    'Saved kits',
    entries(S.presets)
      .map(
        ([id, p]) =>
          `<div class="entry"><strong>${esc(p.name)}</strong><p>${esc([p.plan.kit, p.plan.size, p.plan.variant].filter(Boolean).join(' · '))}</p>${owner() ? btn('fromPreset ' + id, 'New build from preset', 'link', 'plus') + btn('tunePreset ' + id, 'Edit preset', 'link', 'pen') : ''}</div>`
      )
      .join('') || empty('Save a preset from any plan to use it here.')
  )}</div></div>`
document.addEventListener('input', (e) => {
  if (!e.target.closest('#libraryFilters')) return
  const value = (n) => $('#libraryFilters [name=' + n + ']')
  $('#libraryList').innerHTML = libraryRows(
    value('global').value,
    value('category').value,
    value('archived').checked
  )
  paint($('#libraryList'))
})
function docs(p) {
  return p.layers.flatMap((l) => layerFiles(l).filter((f) => ['document', 'manifest'].includes(f.kind)))
}
Object.assign(actions, {
  source: (k) => showSource(k),
  startFrom: (k) => newBuild(k),
  fromPreset: (k) => newBuild('', k),
  upload: () => upload(),
  revisionFiles: (k) => upload(k),
  document: async (id) => {
    const d = await api('document/' + id)
    if (!d.pages) return modal('Source document', `<div class="text">${esc(d.text)}</div>`, '', null, true)
    modal(
      'Source document',
      select(
        'page',
        'Page',
        d.pages.map((_, i) => [i, String(i + 1)])
      ) +
        field('find', 'Search pages', '', 'search') +
        '<div id="pdfText" class="text"></div>',
      '',
      null,
      true
    )
    const page = $('dialog [name=page]'),
      q = $('dialog [name=find]'),
      body = $('#pdfText')
    function draw() {
      const term = q.value.trim().toLowerCase()
      const match = d.pages
        .map((s, i) => ({ s, i }))
        .filter(({ s, i }) => (term ? s.toLowerCase().includes(term) : i === +page.value))
      body.innerHTML =
        match
          .map(
            ({ s, i }) =>
              `<h3>Page ${i + 1} of ${d.pages.length}</h3>${esc(s || 'No readable text. Download the original to view this page.')}`
          )
          .join('') || empty('No matching pages.')
    }
    page.onchange = () => {
      q.value = ''
      draw()
    }
    q.oninput = draw
    draw()
  },
  documents: () => modal('Kit documents', fileRows(docs(working(S.builds[key])))),
  sourceInfo: (k) => {
    const s = S.sources[k]
    modal(
      'Source details',
      field('name', 'Name', s.name, 'text', 'required') +
        field('category', 'Category', s.category) +
        (s.repository
          ? ''
          : `<p class="small">For local monitoring, start the host with <code>--watch ${esc(k)}=/absolute/folder</code>. Only you can publish a change.</p>`) +
        (s.repository
          ? field('pin', 'Branch, tag or commit', s.pin) +
            tick('watch', 'Include this repository in scheduled monitoring', s.watch)
          : '') +
        tick('archived', 'Archive source', s.archived),
      'Save details',
      (d) =>
        commit({
          op: 'source',
          source: k,
          name: d.name,
          category: d.category,
          pin: d.pin || '',
          watch: !!d.watch,
          archived: !!d.archived,
        })
    )
  },
})

async function syncSource(k, d) {
  const { repository, pin, name, category } = d
  const response = await api('github', {
    source: k,
    base: S.version,
    request: uid(),
    repository,
    pin,
    name,
    category,
  })
  await snapshot()
  closeModal()
  render()
  if (response.current) notice('Repository is already current.')
  else {
    await sourceQueue()
    notice('Pinned revision queued. You can leave the Library while it downloads.')
  }
}
async function monitorReport() {
  const folders = $('#folderUpdates')
  if (owner() && folders) {
    const report = await api('folders')
    if (!folders.isConnected) return
    folders.innerHTML = entries(report)
      .map(
        ([id, r]) =>
          `<div class="entry row"><div class="grow"><strong>${esc(S.sources[id]?.name)} · Watched folder</strong><p>${r.error ? esc(r.error) : r.at ? plural(r.added.length + r.removed.length + r.changed.length, 'change') + ' · ' + date(r.at * 1000) : 'Checking files…'}</p></div>${btn('folderReview ' + id, 'Check folder')}</div>`
      )
      .join('')
  }
  const node = $('#watchUpdates'),
    { versions, hours } = await api('monitor')
  if (!node?.isConnected || !+hours) return
  node.innerHTML = entries(versions)
    .filter(([k]) => S.sources[k]?.watch && !S.sources[k].archived)
    .map(([k, d]) => {
      const s = S.sources[k]
      return `<p class="small">${esc(s.name)} · ${!d.sha ? 'Check failed' : s.versions.at(-1).reference === d.sha ? 'Current' : 'Update available'} · ${date(d.at * 1000)}</p>`
    })
    .join('')
}
Object.assign(actions, {
  repository: () =>
    modal(
      'Add a GitHub repository',
      field('repository', 'Owner/repository', '', 'text', 'required') +
        field('pin', 'Branch, tag or commit', 'main', 'text', 'required') +
        btn('refs', 'Browse branches and tags', 'link') +
        '<div id="references"></div>' +
        field('name', 'Source name', '', 'text', 'required') +
        field('category', 'Category') +
        `<p>This contacts GitHub to download the selected revision. Existing builds keep their files.</p>`,
      'Download revision',
      (d) => syncSource(null, d)
    ),
  syncSource: (k) => syncSource(k, S.sources[k]),
  monitor: async () => {
    const { hours } = await api('monitor')
    modal(
      'Source monitoring',
      select(
        'hours',
        'On this host',
        [
          [0, 'Off'],
          [1, 'At startup and hourly'],
          [6, 'At startup and every six hours'],
          [24, 'At startup and daily'],
        ],
        +hours
      ) +
        '<p>Enable monitoring per repository in Source details. Checks contact GitHub. New versions require your action to download, review and accept.</p>',
      'Save schedule',
      async (d) => {
        await api('monitor', { hours: +d.hours })
        closeModal()
        await monitorReport()
        notice('Saved monitoring schedule.')
      }
    )
  },
})

sections.machine = (b, p) =>
  block(
    'Machine',
    `<p>Explore the product structure of each STEP assembly. Build progress stays with the accepted pieces.</p>${
      p.layers
        .map((l) => {
          const rows = layerFiles(l).filter((f) => f.kind === 'step')
          return rows.length ? `<h3>${esc(S.sources[l.source].name)}</h3>${fileRows(rows)}` : ''
        })
        .join('') || empty('Attach a STEP file in Plan.')
    }`
  )
function chooseKit(mode) {
  const b = S.builds[key],
    plan = mode === 'steps' ? accept(b) : working(b)
  const files = plan.layers.flatMap((l) =>
    layerFiles(l)
      .filter((f) => f.kind === 'manifest')
      .map((f) => [l.source, f])
  )
  modal(
    'Source manifests',
    files
      .map(([source, f]) =>
        btn(
          'manifest ' + source + ' ' + f.hash + ' ' + mode,
          S.sources[source].name + ' / ' + f.path,
          'outline',
          'file'
        )
      )
      .join('') || empty('Add a YAML or JSON file with rules or phases to a source.')
  )
}
Object.assign(actions, {
  tree: async (hash) => {
    modal('Part tree', '<p>Reading product structure…</p>')
    const marker = $('#dialogTitle')
    let rows
    try {
      rows = await api('machine/' + hash)
    } catch (err) {
      if (dialog.open && marker === $('#dialogTitle'))
        modal(
          'Cannot read part tree',
          `<p>${esc(err.message)}</p><p>The source is unchanged.</p>${btn('tree ' + hash, 'Try again')}`
        )
      return
    }
    if (!dialog.open || marker !== $('#dialogTitle')) return
    modal(
      'Part tree',
      field('find', 'Search names, IDs and instances', '', 'search') +
        `<p>${rows.length} occurrences · ${esc(hash.slice(0, 12))}</p><div id="selectedPart" role="status"></div><div class="scroll" id="tree"></div><div id="treePages" class="row"></div>`,
      '',
      null,
      true
    )
    const input = $('dialog input'),
      tree = $('#tree')
    let offset = 0
    const draw = () => {
      const q = input.value.toLowerCase(),
        list = rows
          .map((r, i) => [r, i])
          .filter(([r]) => [r.name, r.product_id, r.instance].join(' ').toLowerCase().includes(q))
      tree.innerHTML =
        list
          .slice(offset, offset + 200)
          .map(
            ([r, i]) =>
              `<div style="padding-left:${Math.min(r.depth, 12) * 12}px">${btn('occurrence ' + i, (r.depth ? '↳ ' : '') + r.name + ' · ' + (r.instance || r.product_id), 'link')}</div>`
          )
          .join('') || empty('No matching components.')
      $('#treePages').innerHTML =
        (offset ? btn('treePage -200', 'Previous') : '') +
        badge(list.length + ' matches') +
        (offset + 200 < list.length ? btn('treePage 200', 'Next') : '')
      tree.scrollTop = 0
    }
    actions.treePage = (n) => {
      offset += Number(n)
      draw()
    }
    actions.occurrence = (n) => {
      const r = rows[n],
        parents = [r.name]
      for (let i = +n - 1, depth = r.depth; i >= 0 && depth; i--)
        if (rows[i].depth < depth) {
          parents.unshift(rows[i].name)
          depth = rows[i].depth
        }
      $('#selectedPart').innerHTML =
        `<strong>${esc(parents.join(' / '))}</strong><p>Product ${esc(r.product_id)} · Instance ${esc(r.instance || 'root')} · ${rows.filter((x) => x.product_id === r.product_id).length} in assembly</p>`
    }
    input.oninput = () => {
      offset = 0
      draw()
    }
    draw()
  },
  fromManifest: () => planModal(() => chooseKit('plan')),
  importSteps: () => chooseKit('steps'),
  manifest: async (source, hash, mode) => {
    const { base, result: r } = await api(['kit', key, source, hash, mode].join('/'))
    const steps = mode === 'steps'
    if (steps && !r.steps.length) throw Error('This file has no assembly steps.')
    const p = r.plan
    const rows = steps
      ? r.steps.map((s) => s.name + ' · ' + s.parts.length + ' parts')
      : p.parts
          .filter((a) => a.source === source)
          .map((a) => a.name + ' × ' + a.quantity + ' · ' + a.color + ' ' + a.material)
    modal(
      steps ? 'Review source steps' : 'Review kit choices',
      `<p>${steps ? 'Merge this sequence into Assembly. Matching source steps are replaced. Other steps stay in order.' : esc([p.kit, p.size, p.variant].filter(Boolean).join(' · '))}</p><div class="scroll">${[...r.messages, ...rows].map((t) => `<p>${esc(t)}</p>`).join('')}</div>`,
      steps ? 'Apply steps' : 'Apply to draft',
      () => {
        if (!steps) return commit({ op: 'draft', build: key, plan: p }, null, base)
        const existing = S.builds[key].steps.filter((s) => !s.id.startsWith(source + '.s'))
        const assigned = new Set(r.steps.flatMap((s) => s.parts))
        const next = existing.map((s) => ({ ...s, parts: s.parts.filter((k) => !assigned.has(k)) }))
        return commit({ op: 'steps', build: key, steps: [...next, ...r.steps] }, null, base)
      }
    )
  },
  editNote: (id) =>
    modal(
      'Edit note',
      area('body', 'Note', S.builds[key].notes.find((n) => n.id === id).body, 'required maxlength="16000"') +
        btn('removeNote ' + id, 'Remove note', 'danger'),
      'Save changes',
      (d) => commit({ op: 'edit_note', build: key, note: id, body: d.body })
    ),
  removeNote: (id) =>
    ask('Remove this note?', 'The earlier entry remains in your private history.', 'Remove', () =>
      commit({ op: 'edit_note', build: key, note: id, body: null })
    ),
})

actions.stepMesh = async (hash) => {
  modal('Assembly preview', '<p>Preparing a display mesh. Large assemblies can take up to two minutes.</p>')
  const marker = $('#dialogTitle')
  const response = await api('machine/' + hash + '/stl', undefined, true)
  const points = readSTL(new Uint8Array(await response.arrayBuffer()))
  if (!dialog.open || marker !== $('#dialogTitle')) return
  modal(
    'Assembly preview',
    `<canvas id="assembly" width="820" height="494" aria-label="STEP model" role="img" style="width:100%"></canvas>
    <div class="row">${btn('turnAssembly', 'Rotate', 'outline', 'turn')}${btn('tree ' + hash, 'Part tree')}<a class="button outline" href="/api/machine/${hash}/glb" download>Download GLB</a></div>
    <p>${points.length / 9} display triangles. Use original models for printing.</p>`,
    '',
    null,
    true
  )
  let angle = -0.6
  const canvas = $('#assembly')
  const draw = () => drawPart(canvas, points, '#4472ce', angle)
  draw()
  actions.turnAssembly = () => {
    angle += 0.55
    draw()
  }
  dialog.addEventListener(
    'close',
    () => {
      delete actions.turnAssembly
    },
    { once: true }
  )
}

async function sourceQueue() {
  const data = await api('github')
  modal(
    'Source jobs',
    `<div class="row">${btn('imports', 'Refresh', 'outline', 'turn')}${btn('githubToken', data.token ? 'Change GitHub token' : 'Set GitHub token', 'link')}</div>
    ${
      data.jobs
        .map(
          (
            j
          ) => `<article class="entry"><div class="row"><strong class="grow">${esc(j.input.name)}</strong>${badge(nice(j.phase))}</div>
      <p>${esc(j.input.repository)} · ${esc(j.sha.slice(0, 10))} · ${date(j.at * 1000)}</p>
      ${j.phase === 'complete' ? btn('source ' + (j.input.source || j.input.request), 'Open source', 'link') : j.phase === 'changed' ? '<p>The library changed during import. Review the latest revision and download again.</p>' : j.phase === 'failed' ? '<p>Check repository access, archive paths, size and file types before trying again.</p>' : ''}</article>`
        )
        .join('') || empty('No repository downloads yet.')
    }`
  )
  if (data.jobs.some((j) => ['waiting', 'downloading', 'reading'].includes(j.phase))) {
    const label = $('#dialogTitle')
    setTimeout(() => {
      if (dialog.open && label === $('#dialogTitle')) sourceQueue().catch(fail)
    }, 1600)
  }
}
actions.imports = sourceQueue
actions.githubToken = () =>
  modal(
    'GitHub access',
    field('token', 'Read-only token', '', 'password', 'autocomplete="off"') +
      '<p>Only used for GitHub API requests on this host. A blank value removes the token.</p>',
    'Save',
    async (d) => {
      await api('github/token', d)
      await sourceQueue()
    }
  )
actions.refs = async () => {
  const box = $('#references'),
    repo = $('dialog [name=repository]').value
  const result = await api('github/refs', { repository: repo })
  if (!box.isConnected) return
  box.innerHTML = select('ref', 'Branches and tags (up to 1,000 each)', [
    ['', 'Choose'],
    ...entries(result).flatMap(([kind, items]) => items.map((n) => [n, n + ' · ' + kind])),
  ])
  box.querySelector('select').onchange = (e) => {
    if (e.target.value) $('dialog [name=pin]').value = e.target.value
  }
}
actions.knowledge = (source, version) => downloadFile('knowledge/' + source + '/' + version)

actions.folderReview = async (id) => {
  const base = S.version
  const r = await api('folders/' + id)
  const sections = ['added', 'changed', 'removed'].filter((k) => r[k].length)
  modal(
    'Folder changes · ' + S.sources[id].name,
    '<p>Save a new source revision. Existing plans stay on their current versions until you compare and accept changes.</p>' +
      (sections
        .map(
          (k) =>
            `<h3>${nice(k)} · ${r[k].length}</h3><div class="scroll">${r[k].map((name) => `<p>${esc(name)}</p>`).join('')}</div>`
        )
        .join('') || empty('No changes found.')),
    sections.length ? 'Save revision' : '',
    async () => {
      await api('folders/' + id, { base, digest: r.digest, request: uid() })
      await snapshot()
      closeModal()
      render()
      notice('Saved a new revision. Compare it from Plan.')
    }
  )
}
