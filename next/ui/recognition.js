const outcomeLabels = { complete: 'Reported complete', failed: 'Reported failed', uncertain: 'Check outcome' }
function observationMatch(r) {
  if (r.unknown) return 'Resolve the unknown send first'
  if (r.jobs.length === 1) {
    const job = S.farm.queue.jobs[r.jobs[0]]
    return (job.finished ? 'Another run · ' : 'Sent file · ') + accept(S.builds[job.build]).name
  }
  if (r.jobs.length) return 'Several sends share this name'
  if (r.recorded) return 'Outcome already recorded'
  if (r.stale) return 'The sent file or its linked pieces changed'
  if (r.hint)
    return (r.hint.unit ? 'Copy ID' : 'Possible match') + ' · ' + accept(S.builds[r.hint.build]).name
  return 'Choose a build or match later'
}
function observedName(r) {
  return `<strong>${esc(r.file || 'Unnamed print')}</strong><p>${esc(S.farm.printers[r.printer].name)} · Observed ${date(r.at * 1000)}</p><p class="small">${esc(observationMatch(r))}</p>`
}
function renderObservations(report) {
  const target = $('#recognition')
  if (!target) return
  if (!owner() || !report.reviews.length) {
    target.replaceChildren()
    return
  }
  if (report.base !== S.version) {
    target.innerHTML = btn('reload', 'Refresh to review printer reports', 'outline', 'turn')
    return
  }
  const list = report.reviews.slice(0, 50)
  target.innerHTML = block(
    'Detected prints',
    list
      .map(
        (r) => `<div class="entry row">
    <div class="grow">${observedName(r)}</div>${badge(outcomeLabels[r.outcome], r.outcome === 'complete' ? 'ok' : 'warn')}
    ${r.unknown ? btn('reconcile ' + r.unknown, 'Resolve send') : r.recorded && !r.jobs.length ? '' : btn('resolvePrint ' + r.id, 'Review print', 'outline', 'checked')}
    ${tool('ignorePrint ' + r.id, 'Dismiss report for ' + (r.file || 'unnamed print'), 'x')}</div>`
      )
      .join('') +
      (report.reviews.length > 50 ? '<p>Showing the first 50 reports. Review these to see more.</p>' : '')
  )
}
actions.ignorePrint = (id) =>
  ask(
    'Dismiss printer report?',
    'Remove this report from the inbox. The queue and inspection history stay unchanged.',
    'Dismiss report',
    async () => {
      await api('observations/' + id, { kind: 'dismiss' })
      closeModal()
      await refreshFarm()
      notice('Printer report dismissed.')
    }
  )
actions.resolvePrint = (id) => {
  const r = local.farm.reviews.find((item) => item.id === id)
  if (!r || local.farm.base !== S.version) throw Error('Refresh to review the latest printer reports.')
  const base = S.version
  const jobs = r.jobs.map((k) => {
    const j = S.farm.queue.jobs[k]
    return [
      'job/' + k,
      (j.finished ? 'Another run · ' : 'Sent · ') +
        accept(S.builds[j.build]).name +
        ' · ' +
        date(j.at) +
        ' · ' +
        j.units.length +
        ' linked',
    ]
  })
  const builds = entries(S.builds)
    .filter(([, b]) => accept(b) && !b.archived)
    .map(([k, b]) => ['build/' + k, 'Outside print · ' + accept(b).name])
  const target =
    jobs.length === 1 && r.started && !r.recorded ? jobs[0][0] : r.hint ? 'build/' + r.hint.build : ''
  modal(
    'Review detected print',
    observedName(r) +
      (!r.started
        ? '<p class="warn">Only the end was observed. Check the time and file against the printer history.</p>'
        : '') +
      select(
        'match',
        'Match to',
        [
          ['', 'Choose a record'],
          ...jobs,
          ...(r.recorded ? [] : [...builds, ['later', 'Outside print · match later']]),
        ],
        target,
        'required'
      ) +
      select(
        'outcome',
        'What happened?',
        [
          ['', 'Choose the outcome'],
          ['complete', 'Finished'],
          ['failed', 'Failed or cancelled'],
        ],
        r.outcome === 'uncertain' ? '' : r.outcome,
        'required'
      ) +
      field('grams', 'Measured weight in grams (optional)', '', 'number', 'step="any" min="0.001"') +
      '<p>This saves a print record. Inspect the physical pieces separately before counting them.</p>',
    'Save print record',
    async (d) => {
      const [kind, key] = d.match.split('/')
      const { receipt } = await api('observations/' + id, {
        kind: 'record',
        base,
        job: kind === 'job' ? key : null,
        build: kind === 'build' ? key : null,
        failed: d.outcome === 'failed',
        measured: d.grams ? +d.grams : null,
      })
      await snapshot()
      closeModal()
      render()
      notice(
        'Recorded. No inspection credit yet.',
        btn('match ' + receipt.id, 'Inspect now', 'link', 'checked')
      )
    }
  )
}
