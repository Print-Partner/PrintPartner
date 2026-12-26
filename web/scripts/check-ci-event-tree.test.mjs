import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { appendFileSync, chmodSync, copyFileSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import process from 'node:process';
import test from 'node:test';
import { fileURLToPath, URL } from 'node:url';
import YAML from 'yaml';

const root = fileURLToPath(new URL('../../', import.meta.url));
const cli = 'web/scripts/check-ci-tool-pins.mjs';
const contracts = '.github/workflows/desktop-contracts.yml';
const original = readFileSync(join(root, contracts), 'utf8');
const webCI = YAML.parse(readFileSync(join(root, '.github/workflows/web-ci.yml'), 'utf8'));

function fixture(t, mutate = () => {}) {
  const directory = mkdtempSync(join(tmpdir(), 'ci-event-tree-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  mkdirSync(join(directory, '.github/workflows'), { recursive: true });
  mkdirSync(join(directory, 'web/scripts'), { recursive: true });
  copyFileSync(join(root, cli), join(directory, cli));
  const stateCLI = 'web/scripts/check-desktop-workflow-state.mjs';
  copyFileSync(join(root, stateCLI), join(directory, stateCLI));
  mkdirSync(join(directory, 'bin'));
  writeFileSync(join(directory, 'bin/gh'), `#!/usr/bin/env node
if (JSON.stringify(process.argv.slice(2)) !== JSON.stringify(['api', '--hostname', 'github.com', 'repos/Print-Partner/PrintPartner/actions/workflows/desktop-contracts.yml'])) process.exit(9);
console.log(JSON.stringify({ path: '.github/workflows/desktop-contracts.yml', state: process.env.TEST_WORKFLOW_STATE ?? 'active' }));
`);
  chmodSync(join(directory, 'bin/gh'), 0o755);
  symlinkSync(join(root, 'web/node_modules'), join(directory, 'web/node_modules'));
  writeFileSync(join(directory, contracts), original);
  writeFileSync(join(directory, '.github/workflows/web-ci.yml'), YAML.stringify(webCI));
  for (const name of ['desktop-e2e', 'desktop-webkit', 'desktop-runtime', 'desktop-native-macos']) {
    copyFileSync(join(root, `.github/workflows/${name}.yml`), join(directory, `.github/workflows/${name}.yml`));
  }
  const git = (...args) => {
    const result = spawnSync('git', args, { cwd: directory, encoding: 'utf8' });
    assert.equal(result.status, 0, result.stderr);
    return result.stdout.trim();
  };
  git('init', '-q');
  mutate(directory);
  git('add', '.github', cli);
  const commit = () => {
    git('-c', 'user.name=CI test', '-c', 'user.email=ci@example.invalid', 'commit', '--allow-empty', '-qm', 'fixture');
    return git('rev-parse', 'HEAD');
  };
  const sha = commit();
  const run = (eventSha = sha) => spawnSync(process.execPath, [join(directory, cli), '--event-sha', eventSha], {
    cwd: directory, encoding: 'utf8',
  });
  return { directory, git, commit, sha, run };
}

for (const [name, mutate] of [
  ['missing', directory => rmSync(join(directory, contracts))],
  ['renamed', directory => renameSync(join(directory, contracts), join(directory, '.github/workflows/renamed.yml'))],
  ['disabled suffix', directory => renameSync(join(directory, contracts), join(directory, `${contracts}.disabled`))],
  ['uppercase extension', directory => renameSync(join(directory, contracts), join(directory, '.github/workflows/desktop-contracts.YML'))],
  ['symlink', directory => {
    rmSync(join(directory, contracts));
    symlinkSync('other.yml', join(directory, contracts));
    writeFileSync(join(directory, '.github/workflows/other.yml'), original);
  }],
  ['duplicate', directory => writeFileSync(join(directory, '.github/workflows/desktop-contracts.yaml'), original)],
]) {
  test(`event tree rejects ${name} despite restored worktree and HEAD`, t => {
    const f = fixture(t, mutate);
    rmSync(join(f.directory, contracts), { force: true });
    writeFileSync(join(f.directory, contracts), original);
    if (name === 'duplicate') rmSync(join(f.directory, '.github/workflows/desktop-contracts.yaml'));
    f.git('add', '.github');
    f.commit();
    const result = f.run();
    assert.equal(result.status, 1, result.stdout + result.stderr);
    assert.match(result.stderr, /INVALID_EVENT_DESKTOP_CONTRACTS/);
  });
}

const step = (w, name) => w.jobs.parity.steps.find(s => s.name === name);
const hostedOnly = "runner.environment == 'self-hosted'";

const modify = change => directory => {
  const workflow = YAML.parse(original);
  change(workflow);
  writeFileSync(join(directory, contracts), YAML.stringify(workflow));
};

test('event tree rejects unpinned actions in tabbed workflow filename', t => {
  const f = fixture(t, directory => {
    writeFileSync(join(directory, '.github/workflows/probe\t.yml'),
      'jobs: {probe: {steps: [{uses: actions/checkout@main}]}}');
  });
  const result = f.run();
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /UNPINNED_ACTION/);
});

test('event tree does not mistake tabbed filename for required contracts workflow', t => {
  const f = fixture(t, directory => {
    renameSync(join(directory, contracts), join(directory, `${contracts}\tother.yml`));
  });
  const result = f.run();
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /INVALID_EVENT_DESKTOP_CONTRACTS/);
});

test('event tree accepts pinned actions in tabbed workflow filename', t => {
  const f = fixture(t, directory => {
    writeFileSync(join(directory, '.github/workflows/probe\t.yml'),
      `jobs: {probe: {steps: [{uses: actions/checkout@${'a'.repeat(40)}}]}}`);
  });
  const result = f.run();
  assert.equal(result.status, 0, result.stderr);
});

for (const [name, change] of [
  ['pull request trigger', w => { w.on.pull_request = { types: ['opened'] }; }],
  ['push trigger', w => { w.on.push = { branches: ['main'] }; }],
  ['merge group trigger', w => { w.on.merge_group = { types: ['checks_requested'] }; }],
  ['schedule trigger', w => { w.on.schedule = [{ cron: '0 0 * * *' }]; }],
  ['manual trigger removed', w => { delete w.on.workflow_dispatch; }],
  ['trigger list', w => { w.on = ['workflow_dispatch']; }],
  ['job false', w => { w.jobs.parity.if = false; }],
  ['job expression', w => { w.jobs.parity.if = '${{ false }}'; }],
  ['job dependency', w => { w.jobs.parity.needs = ['skipped']; }],
  ['job failure ignored', w => { w.jobs.parity['continue-on-error'] = true; }],
  ['step false', w => { w.jobs.parity.steps[0].if = false; }],
  ['step conditional runner', w => { w.jobs.parity.steps[0].if = "runner.environment == 'self-hosted'"; }],
  ['step conditional always', w => { w.jobs.parity.steps[0].if = 'always() && false'; }],
  ['always step failure ignored', w => { w.jobs.parity.steps[0].if = 'always()'; w.jobs.parity.steps[0]['continue-on-error'] = true; }],
  ['step failure ignored', w => { w.jobs.parity.steps[0]['continue-on-error'] = true; }],
  ['verification only on ephemeral runners', w => { step(w, 'Verify contracts and frozen corpus').if = hostedOnly; }],
  ['hosted Rust install only on ephemeral runners', w => { step(w, 'Install pinned Rust checks').if = hostedOnly; }],
  ['self-hosted bootstrap step', w => { w.jobs.parity.steps.splice(1, 0, { name: 'Set up ephemeral Linux prerequisites', if: hostedOnly, run: 'bash "$GITHUB_WORKSPACE/scripts/setup-ci-linux.sh"' }); }],
  ['verification removed', w => { w.jobs.parity.steps = w.jobs.parity.steps.filter(s => !s.run?.includes('npm run contracts:verify')); }],
]) {
  test(`event tree rejects disabled workflow ${name}`, t => {
    const f = fixture(t, modify(change));
    writeFileSync(join(f.directory, contracts), original);
    const result = f.run();
    assert.equal(result.status, 1, result.stdout + result.stderr);
    assert.match(result.stderr, /INVALID_DESKTOP_TRIGGERS|DISABLED_DESKTOP_|MISSING_DESKTOP_VERIFICATION/);
  });
}

test('desktop contracts does not run on pull requests or main', () => {
  const events = YAML.parse(original).on;
  assert.equal(events.pull_request, undefined);
  assert.equal(events.push, undefined);
  assert.equal(events.merge_group, undefined);
  assert.equal(events.schedule, undefined);
  assert.ok(Object.hasOwn(events, 'workflow_dispatch'));
});

test('event tree allows no runner-conditioned steps', t => {
  const workflow = YAML.parse(original);
  const conditioned = workflow.jobs.parity.steps.filter(s => s.if !== undefined && s.if !== 'always()');
  assert.deepEqual(conditioned.map(s => [s.name, s.if]), []);
  const result = fixture(t).run();
  assert.equal(result.status, 0, result.stderr);
});

test('event tree accepts always-run steps that propagate failure', t => {
  const f = fixture(t, modify(w => {
    const verification = w.jobs.parity.steps.find(s => s.run?.includes('npm run contracts:verify'));
    verification.if = 'always()';
  }));
  const result = f.run();
  assert.equal(result.status, 0, result.stderr);
});

test('event tree accepts original blob despite deleted worktree and moved HEAD', t => {
  const f = fixture(t);
  rmSync(join(f.directory, contracts));
  f.git('add', '.github');
  f.commit();
  const result = f.run();
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'install_declarations=1 tool_specs=1 errors=0\n');
});

test('event tree ignores replacement commit', t => {
  const f = fixture(t, directory => rmSync(join(directory, contracts)));
  writeFileSync(join(f.directory, contracts), original);
  f.git('add', '.github');
  const replacement = f.commit();
  f.git('replace', f.sha, replacement);
  assert.equal(f.run().status, 1);
});

test('event tree ignores replacement workflow blob', t => {
  const f = fixture(t, modify(w => { w.jobs.parity.if = false; }));
  const disabled = f.git('rev-parse', `${f.sha}:${contracts}`);
  writeFileSync(join(f.directory, contracts), original);
  f.git('add', '.github');
  const replacement = f.git('rev-parse', `:${contracts}`);
  f.git('replace', disabled, replacement);
  const result = f.run();
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /DISABLED_DESKTOP_JOB/);
});

test('event tree rejects gitlink at required workflow path', t => {
  const f = fixture(t);
  f.git('update-index', '--add', '--cacheinfo', `160000,${f.sha},${contracts}`);
  const sha = f.commit();
  const result = f.run(sha);
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /INVALID_EVENT_DESKTOP_CONTRACTS/);
});

test('event tree rejects yaml extension despite a dispatch-only workflow', t => {
  const f = fixture(t);
  f.git('mv', contracts, '.github/workflows/desktop-contracts.yaml');
  const sha = f.commit();
  const result = f.run(sha);
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /INVALID_EVENT_DESKTOP_CONTRACTS/);
});

test('event tree accepts the dispatch-only contracts workflow', t => {
  const result = fixture(t).run();
  assert.equal(result.status, 0, result.stderr);
});

for (const sha of ['', 'HEAD', 'a'.repeat(40), '--help', 'a'.repeat(39)]) {
  test(`event tree rejects invalid or unavailable SHA ${JSON.stringify(sha)}`, t => {
    const f = fixture(t);
    const result = f.run(sha);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, /INVALID_EVENT_TREE/);
  });
}

test('replacement UI job lints, tests and builds the UI package', () => {
  const job = webCI.jobs.ui;
  assert.equal(job.needs[0], 'changes');
  assert.match(job.if, /needs\.changes\.outputs\.ui != 'false'/);
  const run = job.steps.find(step => step.name === 'Lint, test and build the replacement UI').run;
  assert.match(run, /npm run lint --workspace @print-partner\/ui/);
  assert.match(run, /npm test -w @print-partner\/rust-client/);
  assert.match(run, /npm run test --workspace @print-partner\/ui/);
  assert.match(run, /npm run build --workspace @print-partner\/ui/);
  assert.doesNotMatch(run, /@print-partner\/web/);
});

test('browser groups overlap independent checks and a failure beats a skip', t => {
  const source = join(root, 'web/apps/ui/test/browser');
  const directory = mkdtempSync(join(tmpdir(), 'ci-browser-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  copyFileSync(join(source, 'all.mjs'), join(directory, 'all.mjs'));
  const checks = readdirSync(source).filter(name => name.endsWith('.browser.mjs')).sort();
  for (const name of checks) {
    writeFileSync(join(directory, name), `console.log(${JSON.stringify(name)});\n`);
  }
  // Observe the launcher's real children. Process start and close events
  // tell us which scripts overlap without sleeps or a timing threshold.
  writeFileSync(join(directory, 'observe.mjs'), `
    import { subscribe } from 'node:diagnostics_channel';
    import { writeFileSync } from 'node:fs';
    import { basename } from 'node:path';
    const active = new Set();
    const starts = [];
    subscribe('child_process', ({ process: child }) => {
      child.once('spawn', () => {
        const name = basename(child.spawnargs[1]);
        starts.push({ name, alongside: [...active] });
        active.add(name);
        child.once('close', () => active.delete(name));
      });
    });
    process.on('exit', () => writeFileSync('starts.json', JSON.stringify(starts)));
  `);
  const launch = (...args) => {
    const result = spawnSync(process.execPath, ['--import', './observe.mjs', 'all.mjs', ...args], {
      cwd: directory, encoding: 'utf8', timeout: 20_000,
    });
    assert.ifError(result.error);
    const starts = JSON.parse(readFileSync(join(directory, 'starts.json'), 'utf8'));
    const reported = result.stdout.trim().split('\n').filter(Boolean).sort();
    assert.deepEqual(starts.map(s => s.name).sort(), reported);
    return { code: result.status, checks: reported, starts, stderr: result.stderr };
  };
  const local = launch();
  assert.equal(local.code, 0);
  assert.deepEqual(local.checks, checks);
  assert.ok(local.starts.every(s => s.alongside.length === 0));
  assert.equal(launch('unknown').code, 1);

  const webkit = launch('webkit');
  const chromium = launch('chromium');
  assert.deepEqual([...webkit.checks, ...chromium.checks].sort(), checks);
  const display = checks.filter(name => readFileSync(join(source, name), 'utf8').includes('runWebKitGtk'));
  assert.ok(display.length > 0 && display.every(name => webkit.checks.includes(name)));
  const serial = [];
  for (const [group, first] of [[webkit, display], [chromium, ['send-now.browser.mjs']]]) {
    assert.equal(group.code, 0);
    assert.ok(group.starts.some(s => s.alongside.length === 1));
    for (const { name, alongside } of group.starts) {
      assert.ok(alongside.length <= 1, name);
      for (const other of alongside) assert.notEqual(first.includes(name), first.includes(other), name);
    }
    const order = group.starts.map(s => s.name);
    serial.push(...order.filter(n => first.includes(n)), ...order.filter(n => !first.includes(n)));
  }
  assert.deepEqual(local.starts.map(s => s.name), serial);

  function expectResult(group, code) {
    const result = launch(group);
    assert.equal(result.code, code);
    assert.deepEqual(result.checks, group === 'webkit' ? webkit.checks : chromium.checks);
  }
  // Skip in one sequence and fail in the other. Both must still finish.
  appendFileSync(join(directory, 'font-requests.browser.mjs'), 'process.exitCode = 77;\n');
  expectResult('webkit', 77);
  appendFileSync(join(directory, 'mobile-sheet.browser.mjs'), 'process.exitCode = 2;\n');
  expectResult('webkit', 2);
  appendFileSync(join(directory, 'reflow.browser.mjs'), 'process.kill(process.pid);\n');
  expectResult('chromium', 1);

  // Force an actual spawn error. Every script must still be attempted.
  appendFileSync(join(directory, 'observe.mjs'), "process.execPath = './missing-node';");
  const missing = launch('chromium');
  assert.equal(missing.code, 1);
  assert.deepEqual(missing.starts, []);
  for (const name of chromium.checks) assert.ok(missing.stderr.includes(name), name);
});

test('replacement UI package job checks rust-client, knip, and @print-partner/ui including test:browser on merge_group', t => {
  assert.ok(webCI.on.merge_group?.types?.includes('checks_requested'));
  const directory = mkdtempSync(join(tmpdir(), 'web-ci-merge-group-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const output = join(directory, 'github-output');
  const summary = join(directory, 'github-summary');
  writeFileSync(output, '');
  writeFileSync(summary, '');
  const filter = spawnSync('python3', [join(root, 'scripts/ci-path-filter.py'), 'ui'], {
    cwd: root,
    encoding: 'utf8',
    env: {
      ...process.env,
      EVENT_NAME: 'merge_group',
      GITHUB_OUTPUT: output,
      GITHUB_STEP_SUMMARY: summary,
    },
  });
  assert.equal(filter.status, 0, filter.stderr);
  assert.match(readFileSync(output, 'utf8'), /^relevant=true$/m);

  const job = webCI.jobs['ui-package'];
  assert.deepEqual(job.needs, ['changes']);
  assert.match(job.if, /needs\.changes\.outputs\.ui != 'false'/);
  const guiDeps = job.steps.find(step => step.uses === './.github/actions/linux-gui-deps');
  assert.ok(guiDeps);
  assert.match(guiDeps.with.packages, /\bpython3-gi\b/);
  assert.match(guiDeps.with.packages, /\bgir1\.2-gtk-3\.0\b/);
  assert.match(guiDeps.with.packages, /\bgir1\.2-webkit2-4\.1\b/);
  assert.match(guiDeps.with.packages, /\bxvfb\b/);
  const setupNodeStep = job.steps.find(step => step.uses?.startsWith('actions/setup-node@'));
  assert.equal(setupNodeStep?.with?.['node-version'], '24.21.0');

  const verifyStep = job.steps.find(step => step.name === 'Verify rust-client and knip');
  assert.equal(verifyStep?.env?.PLAYWRIGHT_CHROMIUM_EXECUTABLE, '/usr/bin/google-chrome');
  assert.match(verifyStep.run, /npm run typecheck -w @print-partner\/rust-client/);
  assert.doesNotMatch(verifyStep.run, /npm test -w @print-partner\/rust-client/);
  assert.match(verifyStep.run, /npm run lint:dead/);

  const chromium = webCI.jobs['ui-chromium'];
  assert.deepEqual(chromium.needs, job.needs);
  assert.equal(chromium.if, job.if);
  const browserStep = lane => lane.steps.find(step => step.name === 'Build and browser-check @print-partner/ui');
  for (const lane of [job, chromium]) {
    assert.equal(browserStep(lane)?.env?.PLAYWRIGHT_CHROMIUM_EXECUTABLE, '/usr/bin/google-chrome');
    assert.match(browserStep(lane).run, /npm run build --workspace @print-partner\/ui/);
  }
  assert.match(browserStep(job).run, /dbus-run-session -- xvfb-run -a -s '-screen 0 1280x1024x24' npm run test:browser --workspace @print-partner\/ui -- webkit$/m);
  assert.match(browserStep(chromium).run, /npm run test:browser --workspace @print-partner\/ui -- chromium$/m);

  // Lint and the unit tests run once, in ui, which has the same condition.
  const ui = webCI.jobs.ui;
  assert.equal(ui.if, job.if);
  for (const lane of [ui, job, chromium]) {
    const installs = lane.steps.flatMap(step => (step.run ?? '').split('\n')).filter(line => line.startsWith('npm ci'));
    assert.deepEqual(installs, ['npm ci --ignore-scripts']);
  }
  for (const script of ['lint', 'test']) {
    assert.ok(ui.steps.some(step => step.run?.includes(`npm run ${script} --workspace @print-partner/ui\n`)), script);
  }
});

test('Release grants its reusable Web CI caller permission to read workflow state', () => {
  const release = YAML.parse(readFileSync(join(root, '.github/workflows/release.yml'), 'utf8'));
  assert.equal(release.jobs.quality.uses, './.github/workflows/web-ci.yml');
  assert.equal(release.jobs.quality.permissions.actions, 'read');
});

for (const lane of ['ui', 'ui-package', 'ui-chromium']) {
  test(`event tree rejects floating Web CI ${lane} Node despite repaired checkout`, t => {
    const f = fixture(t, directory => {
      const workflow = JSON.parse(JSON.stringify(webCI));
      workflow.jobs[lane].steps.find(step => step.uses?.startsWith('actions/setup-node@')).with['node-version'] = '22';
      writeFileSync(join(directory, '.github/workflows/web-ci.yml'), YAML.stringify(workflow));
    });
    writeFileSync(join(f.directory, '.github/workflows/web-ci.yml'), YAML.stringify(webCI));
    f.git('add', '.github');
    f.commit();
    const result = f.run();
    assert.equal(result.status, 1, result.stdout + result.stderr);
    assert.match(result.stderr, new RegExp(`jobs.${lane}: UNPINNED_WEB_NODE:`));
    const repaired = f.run(f.git('rev-parse', 'HEAD'));
    assert.equal(repaired.status, 0, repaired.stderr);
  });
}

for (const [name, mutate] of [
  ['missing', directory => rmSync(join(directory, '.github/workflows/web-ci.yml'))],
  ['renamed', directory => renameSync(join(directory, '.github/workflows/web-ci.yml'), join(directory, '.github/workflows/renamed-web.yml'))],
  ['yaml extension', directory => renameSync(join(directory, '.github/workflows/web-ci.yml'), join(directory, '.github/workflows/web-ci.yaml'))],
  ['uppercase extension', directory => renameSync(join(directory, '.github/workflows/web-ci.yml'), join(directory, '.github/workflows/web-ci.YML'))],
  ['duplicate', directory => copyFileSync(join(directory, '.github/workflows/web-ci.yml'), join(directory, '.github/workflows/web-ci.yaml'))],
  ['symlink', directory => {
    renameSync(join(directory, '.github/workflows/web-ci.yml'), join(directory, '.github/workflows/real-web.yml'));
    symlinkSync('real-web.yml', join(directory, '.github/workflows/web-ci.yml'));
  }],
]) {
  test(`event tree rejects Web CI identity ${name}`, t => {
    const f = fixture(t, mutate);
    const result = f.run();
    assert.equal(result.status, 1, result.stdout + result.stderr);
    assert.match(result.stderr, /INVALID_EVENT_WEB_CI/);
    const scan = spawnSync(process.execPath, [join(f.directory, cli)], { cwd: f.directory, encoding: 'utf8' });
    assert.equal(scan.status, 1, scan.stdout + scan.stderr);
    assert.match(scan.stderr, /INVALID_WEB_CI/);
  });
}

test('default scan rejects untracked Web CI despite repaired worktree', t => {
  const f = fixture(t, directory => rmSync(join(directory, '.github/workflows/web-ci.yml')));
  writeFileSync(join(f.directory, '.github/workflows/web-ci.yml'), YAML.stringify(webCI));
  const result = spawnSync(process.execPath, [join(f.directory, cli)], { cwd: f.directory, encoding: 'utf8' });
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /UNTRACKED_WEB_CI/);
});

test('event tree rejects gitlink at required Web CI path', t => {
  const f = fixture(t);
  f.git('update-index', '--add', '--cacheinfo', `160000,${f.sha},.github/workflows/web-ci.yml`);
  const sha = f.commit();
  const result = f.run(sha);
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /INVALID_EVENT_WEB_CI/);
});

for (const [name, job, diagnostic] of [
  ['desktop-e2e', 'linux-smoke', 'UNPINNED_E2E_NODE'],
  ['desktop-webkit', 'webkit-stl', 'UNPINNED_WEBKIT_NODE'],
  ['desktop-runtime', 'source-artifacts', 'UNPINNED_DESKTOP_NODE'],
  ['desktop-native-macos', 'bundle', 'UNPINNED_DESKTOP_NODE'],
]) {
  test(`event tree rejects floating ${name} despite repaired checkout`, t => {
    const path = `.github/workflows/${name}.yml`;
    const f = fixture(t, directory => {
      const workflow = YAML.parse(readFileSync(join(directory, path), 'utf8'));
      workflow.jobs[job].steps.find(step => step.uses?.startsWith('actions/setup-node@')).with['node-version'] = '22';
      writeFileSync(join(directory, path), YAML.stringify(workflow));
    });
    copyFileSync(join(root, path), join(f.directory, path));
    const result = f.run();
    assert.equal(result.status, 1, result.stdout);
    assert.match(result.stderr, new RegExp(diagnostic));
  });
  for (const variant of ['duplicate', 'symlink', 'gitlink']) {
    test(`event tree rejects ${name} ${variant}`, t => {
      const f = fixture(t, directory => {
        const path = join(directory, `.github/workflows/${name}.yml`);
        if (variant === 'duplicate') copyFileSync(path, join(directory, `.github/workflows/${name}.yaml`));
        else if (variant === 'symlink') {
          renameSync(path, `${path}.source`);
          symlinkSync(`${name}.yml.source`, path);
        }
      });
      if (variant === 'gitlink') {
        f.git('update-index', '--cacheinfo', `160000,${f.sha},.github/workflows/${name}.yml`);
        f.commit();
      }
      const result = f.run(variant === 'gitlink' ? f.git('rev-parse', 'HEAD') : f.sha);
      assert.equal(result.status, 1, result.stdout);
      assert.match(result.stderr, /INVALID_NODE_WORKFLOW/);
    });
  }
  for (const replacement of [null, `${name}.yaml`, `${name}.YML`, `${name}-renamed.yml`]) {
    test(`event tree rejects ${name} identity ${replacement}`, t => {
      const f = fixture(t, directory => {
        const original = join(directory, `.github/workflows/${name}.yml`);
        if (replacement) renameSync(original, join(directory, '.github/workflows', replacement));
        else rmSync(original);
      });
      const result = f.run();
      assert.equal(result.status, 1, result.stdout);
      assert.match(result.stderr, /INVALID_NODE_WORKFLOW/);
    });
  }
}

test('event tree rejects disabled smoke lane despite repaired checkout', t => {
  const path = '.github/workflows/desktop-e2e.yml';
  const f = fixture(t, directory => {
    const workflow = YAML.parse(readFileSync(join(directory, path), 'utf8'));
    workflow.jobs['linux-smoke'].if = false;
    writeFileSync(join(directory, path), YAML.stringify(workflow));
  });
  copyFileSync(join(root, path), join(f.directory, path));
  const result = f.run();
  assert.equal(result.status, 1, result.stdout);
  assert.match(result.stderr, /INVALID_E2E_NODE_SETUP/);
});

for (const [name, lane, code] of [
  ['desktop-e2e', 'linux-smoke', 'E2E'],
  ['desktop-webkit', 'webkit-stl', 'WEBKIT'],
  ['desktop-runtime', 'source-artifacts', 'DESKTOP'],
  ['desktop-native-macos', 'bundle', 'DESKTOP'],
]) {
  test(`event tree rejects missing ${name} assertion despite repaired checkout`, t => {
    const path = `.github/workflows/${name}.yml`;
    const f = fixture(t, directory => {
      const workflow = YAML.parse(readFileSync(join(directory, path), 'utf8'));
      const steps = workflow.jobs[lane].steps;
      const setup = steps.findIndex(step => step.uses?.startsWith('actions/setup-node@'));
      steps.splice(setup + 1, 1);
      writeFileSync(join(directory, path), YAML.stringify(workflow));
    });
    copyFileSync(join(root, path), join(f.directory, path));
    const result = f.run();
    assert.equal(result.status, 1, result.stdout);
    assert.match(result.stderr, new RegExp(`MISSING_${code}_NODE_VERIFICATION`));
  });
}
