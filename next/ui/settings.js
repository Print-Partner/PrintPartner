pages.settings = () =>
  title('Settings', btn('logout', 'Sign out')) +
  `<div class="split"><div class="flow">${block('Workshop', `<p>${esc(me.name)} · ${nice(me.access)}</p><p class="small">Print Partner Next · <span>${esc(local.release.tag)}</span> · ${esc(local.release.platform)} ${esc(local.release.architecture)}</p>${owner() ? btn('preferences', 'Preferences', 'primary', 'sliders') + btn('devices', 'Paired devices', 'outline', 'grid') + btn('changePassword', 'Change password', 'link') : ''}`)}
  ${owner() && local.desktop ? block('This desktop', `<p>Network access is off until you enable sharing here. The same workshop serves each device.</p><div class="row">${btn('sharing', 'Network sharing') + btn('browserLink', 'Open in browser') + btn('startup', 'Launch options')}</div>`) : ''}
  ${owner() ? block('Backup and transfer', `<p>Full backups include your private build history and files. Light transfers require matching source files on the other workshop. Sign-in credentials stay on this device.</p><div class="row"><a class="button outline" href="/api/backup/full" download>Full backup</a><a class="button outline" href="/api/backup/light" download>Light transfer</a>${btn('restore', 'Inspect backup') + btn('sync', 'Sync copies') + btn('legacy', 'Import previous workshop')}</div>`) : ''}
  ${owner() && typeof connectionSettings === 'function' ? connectionSettings() : ''}</div>
  <div class="flow">${block('Using the workshop', `<p>Each revision keeps a record of what was accepted. A new draft stays separate until you review it.</p>${btn('help', 'Workflow and keys', 'link', 'help') + (owner() ? btn('demo', 'Add example build', 'link', 'cube') : '')}`)}
  ${owner() ? block('Assistant access', `<p>Generate an access key for an authenticated assistant on this host. Review proposed edits before applying them. Revoke the key in Paired devices.</p><div class="row">${local.desktop && local.release.platform === 'linux' ? btn('codex', 'Codex', 'outline') : ''}${btn('assistant', 'Issue assistant key') + btn('proposals', 'Review proposals')}</div>`) : ''}</div></div>`
const toolsShown = ['hardware', 'machine', 'quotes', 'slicing', 'schedule']
Object.assign(actions, {
  preferences: () => {
    const s = S.settings
    modal(
      'Preferences',
      tick('orders', 'Enable Orders', s.orders) +
        `<div class="fields">${
          select('theme', 'Theme', ['system', 'light', 'dark'], s.theme) +
          select(
            'home',
            'Start page',
            Object.keys(nav).map((k) => [k, nice(k)]),
            s.home
          )
        }</div>
    <h3>Planning tools</h3><p>Auto shows a tool when a build has relevant data. Showing a tool never connects a device.</p><div class="fields">${toolsShown.map((n) => select(n, nice(n), ['Auto', 'Show', 'Hide'], s.modules[n] === undefined ? 'Auto' : s.modules[n] ? 'Show' : 'Hide')).join('')}</div>
    <h3>Cost estimate</h3><div class="fields">${field('currency', 'Currency', s.currency || 'USD') + field('kg_cost', 'Per kg', s.kg_cost, 'number', 'min="0" step=".01"') + field('machine_hour', 'Per hour', s.machine_hour, 'number', 'min="0" step=".01"')}</div>`,
      'Save settings',
      (d) => {
        const modules = Object.fromEntries(
          toolsShown.filter((n) => d[n] !== 'Auto').map((n) => [n, d[n] === 'Show'])
        )
        local.filters = {}
        return commit({
          op: 'settings',
          settings: {
            ...s,
            modules,
            orders: !!d.orders,
            currency: d.currency,
            kg_cost: +d.kg_cost,
            machine_hour: +d.machine_hour,
            theme: d.theme,
            home: d.home,
          },
        })
      }
    )
  },
  changePassword: () =>
    modal(
      'Change password',
      field('current', 'Current password', '', 'password', 'required autocomplete="current-password"') +
        field(
          'replacement',
          'New password',
          '',
          'password',
          'required autocomplete="new-password" minlength="12"'
        ) +
        field(
          'repeat',
          'Repeat new password',
          '',
          'password',
          'required autocomplete="new-password" minlength="12"'
        ) +
        '<p>Choose at least 12 characters. This signs out all devices and revokes pairing codes and assistant keys. Sign in again with the new password.</p>',
      'Change and sign out',
      async ({ current, replacement, repeat }) => {
        if (replacement !== repeat) throw Error('New passwords must match.')
        await api('password', { current, replacement })
        clearSession()
        await start()
      }
    ),
  devices: async () => {
    const devices = await api('devices')
    modal(
      'Paired devices',
      devices
        .map(
          (d) =>
            `<div class="row entry"><div class="grow"><strong>${esc(d.name)}</strong><p>${nice(d.access)} · expires ${date(d.expires * 1000)}</p></div>${d.id === me.id ? badge('This device') : btn('revoke ' + d.id, 'Revoke', 'danger')}</div>`
        )
        .join('') +
        tick('write', 'Grant full owner access, including backups and connections') +
        '<p>Pairing is read-only by default. Use a code once within five minutes.</p>',
      'Create pairing code',
      async (d) => {
        const { code, origin, qr } = await api('pair', { write: !!d.write })
        modal(
          'Pair a device',
          `<p>On the other device open ${esc(origin)} and choose Use a pairing code.</p>${origin.includes('127.0.0.1') || origin.includes('localhost') ? '<p>This address is local. Enable network sharing to use another device.</p>' : `<img alt="Workshop address" width="180" height="180" src="data:image/svg+xml,${encodeURIComponent(qr)}">`}<h2>${esc(code)}</h2><p>${d.write ? 'Owner' : 'Read only'} · expires in five minutes</p>`
        )
      }
    )
  },
  revoke: async (k) => {
    await api('revoke/' + k, {})
    await actions.devices()
  },
  codex: async () => {
    const { enabled } = await api('codex')
    modal(
      'Codex on this desktop',
      enabled
        ? '<p class="strip">Connected for this sign-in</p><p>Disconnect to stop new requests. You can still review or dismiss pending proposals.</p>'
        : '<p>Allow the local Print Partner plugin to read build records, orders, stock, saved printers and the queue. It can compare sheets and propose edits. Only you can apply its proposals here.</p>' +
          '<p class="small">Any process running as your Linux user can use this access. Codex may send requested data to its model. Disconnect here, sign out of this session or quit Print Partner to stop access.</p>',
      enabled ? 'Disconnect Codex' : 'Connect Codex',
      async () => {
        const result = await api('codex', { enabled: !enabled })
        closeModal()
        notice(result.enabled ? 'Codex connected for this sign-in.' : 'Codex disconnected.')
      }
    )
  },
  assistant: async () => {
    const { key } = await api('assistant-key', {})
    modal(
      'Assistant credentials',
      `<p>Use ${esc(location.origin)}/mcp with a Bearer token. Store the key privately. It is shown once and expires in 14 days.</p>${field('key', 'Assistant key', key, 'password', 'readonly autocomplete="off"') + btn('copyKey', 'Copy key')}`
    )
  },
  copyKey: async () => {
    await navigator.clipboard.writeText($('[name=key]').value)
    closeModal()
    notice('Copied. Keep the key private.')
  },
  legacy: () =>
    modal(
      'Import previous workshop',
      field('file', 'Full Print Partner backup (.tar.gz)', '', 'file', 'required') +
        '<p>Inspect a full backup from the previous app. The original stays untouched. Keep it until you have checked your work here.</p>',
      'Inspect copy',
      async (d) => {
        const r = await api('legacy/inspect', d.file)
        modal(
          'Review previous workshop',
          `<p>Schema ${r.schema} · ${plural(r.sources, 'source')} · ${plural(r.files, 'file')}</p>
      <h3>${plural(r.builds, 'build')} · ${plural(r.revisions, 'accepted plan')} · ${plural(r.drafts, 'draft')}</h3>
      <p>${plural(r.copies, 'copy', 'copies')} · ${r.verified} verified · ${r.fitted} fitted · ${plural(r.plates, 'plate')}</p>
      <p>${plural(r.history, 'record')} · ${plural(r.printers, 'offline printer profile')}</p>
      ${r.warnings.map((s) => `<p class="small">${esc(s)}</p>`).join('')}
      ${S.version ? '<strong>Choose an empty workshop before importing.</strong>' : ''}`,
          S.version ? '' : 'Import into empty workshop',
          async () => {
            await api('legacy/' + r.digest, d.file)
            await snapshot()
            await go('builds')
            notice('Imported. Review the builds before making changes.')
          }
        )
      }
    ),
  restore: () =>
    modal(
      'Inspect a backup',
      field('file', 'Full backup or transfer', '', 'file', 'required') +
        '<p>Restoring needs an empty workshop. Inspection leaves your data intact.</p>',
      'Inspect',
      async (d) => {
        const r = await api('preflight', d.file)
        modal(
          'Backup contents',
          `<p>${plural(r.builds, 'build')} · ${plural(r.events, 'change')} · ${plural(r.files, 'file')} · ${bytes(r.bytes)}</p><p>${r.complete ? 'Full backup' : 'Light transfer · ' + r.missing.length + ' files missing'}</p>${S.version ? '<p>Start Print Partner with a new data directory to restore. You can also use Sync copies for a related workshop.</p>' : ''}`,
          !S.version && r.complete ? 'Restore into empty workshop' : '',
          async () => {
            await api('restore/' + r.digest, d.file)
            await snapshot()
            await go('builds')
            notice('Workshop restored.')
          }
        )
      }
    ),
})

function proposalSummary(cmd) {
  if (!S.builds[cmd.build]) return ''
  const current = working(S.builds[cmd.build])
  if (cmd.op === 'note') return `<div class="text">${esc(current.name)}<p>${esc(cmd.text)}</p></div>`
  if (cmd.op === 'add_tasks')
    return `<div class="text">${esc(current.name)}<ul>${cmd.items.map((t) => '<li>' + esc(t) + '</li>').join('')}</ul></div>`
  if (cmd.op !== 'draft') return ''
  const old = new Map(current.parts.map((p) => [p.key, p]))
  const rows = []
  for (const part of cmd.plan.parts) {
    const before = old.get(part.key)
    if (!before) continue
    const edits = []
    if (part.quantity !== before.quantity) edits.push(`Copies ${before.quantity} → ${part.quantity}`)
    if (part.role !== before.role) edits.push(`${esc(before.role)} → ${esc(part.role)}`)
    if (part.color !== before.color) edits.push(`${esc(before.color)} → ${esc(part.color)}`)
    if (edits.length)
      rows.push(`<p class="text entry"><strong>${esc(part.path)}</strong><br>${edits.join(' · ')}</p>`)
  }
  return rows.length
    ? `<div class="strip"><strong>${esc(current.name)} · ${counts(current)} → ${counts(cmd.plan)} copies</strong><div class="scroll">${rows.join('')}</div></div>`
    : ''
}

actions.proposals = async () => {
  const items = await api('proposals')
  local.proposals = items
  modal(
    'Assistant proposals',
    items
      .map((p) => {
        const id = p.request.request,
          stale = p.request.base !== S.version
        const cmd = p.request.command
        const title =
          cmd.op === 'header'
            ? 'Rename ' + (accept(S.builds[cmd.build])?.name || 'build') + ' to ' + cmd.name
            : p.summary
        return `<article class="entry flow"><div class="row"><strong class="grow">${esc(title)}</strong>${p.owner_only ? badge('Codex') : ''}</div>
    <p class="small">${date(p.at)} · Awaiting review</p>
    ${stale ? '<p class="warn">The workshop changed. Ask for a new proposal.</p>' : proposalSummary(cmd)}
    <details><summary>Exact changes</summary><pre class="text">${esc(JSON.stringify(p.request.command, null, 2))}</pre></details>
    <div class="row">${stale ? '' : btn('decide ' + id + ' apply', 'Review and apply', 'primary')}${btn('decide ' + id + ' dismiss', 'Dismiss', 'plain')}</div></article>`
      })
      .join('') || empty('No pending proposals.'),
    '',
    null,
    true
  )
}
actions.decide = (id, choice) => {
  const request = local.proposals.find((p) => p.request.request === id).request
  const draft = ['header', 'draft'].includes(request.command.op)
  const apply = async () => {
    const result = await api('proposals/' + id + '/' + choice, {})
    await snapshot()
    closeModal()
    if (result.applied && draft && S.version === request.base + 1) {
      await go('build', request.command.build, 'plan')
      await reviewPlan()
      return
    }
    render()
    notice(result.applied ? result.applied.message : 'Dismissed proposal.')
  }
  if (choice === 'apply')
    ask(
      'Apply this proposal?',
      draft
        ? 'Save the proposed changes in a draft and review the plan before accepting it.'
        : 'Only this reviewed proposal will be applied. A stale proposal is refused.',
      'Apply proposal',
      apply
    )
  else return apply()
}

actions.sync = () =>
  modal(
    'Sync offline copies',
    field('file', 'Transfer from the other copy', '', 'file', 'required') +
      '<p>Start both copies from one full backup. Import a recent transfer from the other workshop, review it and export a fresh copy back. Use a full transfer for new files. Sign-ins, network destinations and printer requests stay local.</p>',
    'Compare',
    async (d) => {
      const form = new FormData()
      form.append('file', d.file)
      const r = await api('sync', form)
      const rows = r.incoming
        .map((v, i) => {
          const choices = [
            ['', 'Choose'],
            ['keep', 'Keep local and retain their change in history'],
          ]
          if (!v.reason) choices.push(['take', 'Apply incoming change'])
          return `<article class="entry flow"><div class="row"><strong class="grow">${esc(receiptLabel(v))}</strong>${v.conflict ? badge('Review', 'warn') : badge('Independent', 'ok')}</div>
        ${v.reason ? `<p class="warn">${esc(v.reason)}</p>` : ''}
        <details ${v.conflict ? 'open' : ''}><summary>Compare changes</summary><div class="fields"><div>Here<pre class="text">${esc(JSON.stringify(v.local, null, 2))}</pre></div><div>Incoming<pre class="text">${esc(JSON.stringify(v.command, null, 2))}</pre></div></div></details>
        ${select('d' + i, 'Decision', choices, v.conflict ? '' : 'take', 'required')}</article>`
        })
        .join('')
      modal(
        'Compare offline changes',
        `<p>${r.common} shared records · ${r.local} local changes to return · ${r.incoming.length} incoming</p>
      ${rows || empty(r.local ? 'Export this workshop back to complete the exchange.' : 'The two copies have the same records.')}`,
        r.incoming.length ? 'Apply reviewed changes' : '',
        async (picks) => {
          const take = Object.fromEntries(r.incoming.map((v, i) => [v.id, picks['d' + i] === 'take']))
          form.set('choices', JSON.stringify({ base: r.base, digest: r.digest, take }))
          const result = await api('sync', form)
          await snapshot()
          closeModal()
          render()
          notice(
            result.applied +
              ' applied · ' +
              result.kept +
              ' kept locally. Send the updated transfer back to the other installation.'
          )
        },
        true
      )
    }
  )

actions.sharing = async () => {
  const state = await api('sharing')
  if (state.origin) {
    const port = new URL(state.origin).port || (state.tls ? '443' : '80')
    modal(
      'Network sharing',
      `<h3>${esc(state.origin)}</h3>
    <p>${state.tls ? 'HTTPS' : 'Unencrypted HTTP'} · ${state.config.advertise ? 'Advertising on the local network' : 'No service announcement'}</p>
    ${+port !== state.config.port ? `<p>Port ${state.config.port} was unavailable. Use ${port} instead.</p>` : ''}
    <p>Check this computer first, then open the same address on a device on your private network. Allow the app through the firewall only for this network. On macOS, check Local Network access.</p>
    <div class="row">${btn('testShare', 'Check address') + btn('devices', 'Paired devices')}</div>
    <p id="selfTest" role="status"></p><p>Stopping closes the shared connections. Paired devices stay registered until revoked.</p>`,
      'Stop sharing',
      async () => {
        await api('sharing', { enabled: false })
        closeModal()
        notice('Network sharing stopped.')
      }
    )
    return
  }
  const body = `<p>Sharing is off. Only use a trusted private network. Everyone must sign in or pair. The host will remember your choice when you reopen the desktop.</p>`
  if (!state.addresses.length)
    return modal(
      'Network sharing',
      body +
        '<p>No private IPv4 interface is available. Connect to your home network and check again.</p>' +
        btn('sharing', 'Check again')
    )
  modal(
    'Share on your home network?',
    body +
      select('address', 'This computer', state.addresses) +
      field('port', 'Preferred port', 8080, 'number', 'min=1 max=65535 required') +
      tick('advertise', 'Announce this workshop on this network') +
      (state.tls
        ? '<p>Using the configured TLS certificate. Each device must trust it.</p>'
        : tick(
            'approved',
            'I understand that HTTP exposes my password, files and activity to anyone who can read this traffic.',
            false,
            'required'
          )),
    'Start sharing',
    async (d) => {
      await api('sharing', {
        enabled: true,
        address: d.address,
        port: +d.port,
        advertise: !!d.advertise,
        https: state.tls,
        plain_http_approved: !!d.approved,
      })
      await actions.sharing()
    }
  )
}
actions.testShare = async () => {
  const node = $('#selfTest')
  const report = await api('sharing/check', {})
  node.textContent =
    'This computer reached ' + report.origin + '. Check from the other device to confirm network access.'
}

actions.browserLink = async () => {
  await api('browser', {})
  notice('Opening in your browser. The one-use link expires in 45 seconds.')
}
actions.startup = async () => {
  const info = await api('desktop')
  modal(
    'Launch options',
    tick('login', 'Launch this workshop at login', info.login) +
      (info.tray
        ? tick('background', 'Keep monitoring after closing the window', info.background)
        : '<p>No system tray detected. Closing this window stops the desktop host.</p>') +
      '<p>Background monitoring never sends queued files. Quit from the tray to stop the host. To connect to a different workshop, close this one and launch with <code>--desktop --choose</code>.</p>',
    'Save options',
    async (d) => {
      await api('desktop', { login: !!d.login, background: !!d.background })
      closeModal()
      notice('Launch options saved.')
    }
  )
}
