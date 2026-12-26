"""Run preparation prerequisite mutants against the Node parity tests.

Use --check-anchors to validate source anchors without Cargo or target setup.
The default run requires rust/target and cargo-nextest.
"""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

rust = Path(__file__).resolve().parents[4]
manifest = Path('crates/pp-storage/src/working_drafts/manifest.rs')
read_model = Path('crates/pp-storage/src/read_model.rs')
context = Path('crates/pp-storage/src/read_model/context.rs')
mutants = [
    ('optional invalid is fatal', manifest, 'Err(ReadFailure::InvalidDocument) => b.check().map(|()| None)', 'Err(ReadFailure::InvalidDocument) => Err(ReadFailure::InvalidDocument)'),
    ('kit ignores stored selections', manifest, '.selection_projection();', '.selection_projection();\n    let selections = if selections.is_empty() { selections } else { Vec::new() };'),
    ('manifest defaults override kit', manifest, 'if !selections.iter().any(|(k, _)| k == key)', 'if selections.iter().any(|(k, _)| k == key)'),
    ('project filtering omitted', manifest, 'if d.project.as_ref().is_some_and', 'if false && d.project.as_ref().is_some_and'),
    ('matched requirement omitted', manifest, 'part.manifest.requirement = Some(v.clone())', 'part.manifest.requirement = None'),
    ('explicit group membership ignored', manifest, 'explicit == id', 'false'),
    ('group minimum ignored', manifest, '(ids.len() as u64) >= g.min.unwrap_or(0)', 'true'),
    ('group maximum ignored', manifest, '(ids.len() as u64) <= max', 'true'),
    ('exclusion omitted', manifest, 'if excluded {', 'if false && excluded {'),
    ('stale base reused', read_model, 'if !context::draft_freshness_current', 'if false && !context::draft_freshness_current'),
    ('accepted validation bypassed', read_model, 'let accepted = graph::read(tx, tenant, profile, repos, &mut budget)?;\n    preparation.check()?;', 'let accepted = AcceptedRead::Empty { profile: Profile { id: profile, name: String::new(), order_number: None, special_request: None, archived_at: None } };\n    preparation.check()?;'),
    ('freshness always current', context, 'FreshnessFacts::Current { .. }\n    ))', 'FreshnessFacts::Current { .. } | FreshnessFacts::Untracked { .. }\n    ))'),
    ('path entry budget omitted', manifest, '        b.entry(0, key.len())?;', ''),
    ('comparison work uncharged', manifest, '    b.comparison(work)?;', ''),
    ('raw comparison input uncharged', manifest, '    b.comparison(pattern.units().len().saturating_add(key.len()))?;', ''),
    ('matcher steps uncounted', manifest, '        (matched, work)', '        (matched, self.text.units().len() + key.len())'),
    ('comparisons charged to document bytes', manifest, '    b.comparison(work)?;', '    b.comparison(work)?;\n    b.expansion(work.saturating_mul(2))?;'),
]


def validate_anchors(root):
    errors = []
    for name, path, before, _ in mutants:
        try:
            count = (root / path).read_text().count(before)
            detail = ''
        except FileNotFoundError:
            count = 0
            detail = ' (missing file)'
        if count != 1:
            errors.append(f'{name}: {path}: expected 1 anchor occurrence, found {count}{detail}')
    if errors:
        raise SystemExit('\n'.join(errors))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check-anchors', action='store_true', help='validate anchors without running mutants')
    args = parser.parse_args()
    validate_anchors(rust)
    if args.check_anchors:
        print(f'Validated {len(mutants)} mutation anchors')
        return
    with tempfile.TemporaryDirectory(prefix='pp-preparation-mutants-', dir=rust / 'target') as directory:
        scratch = Path(directory) / 'rust'
        shutil.copytree(rust, scratch, ignore=shutil.ignore_patterns('target'))
        for sibling in rust.parent.iterdir():
            if sibling.name not in ('rust', '.git'):
                (scratch.parent / sibling.name).symlink_to(sibling)
        env = {**os.environ, 'CARGO_TARGET_DIR': str(rust / 'target/preparation-mutants-target')}
        command = ['cargo', 'nextest', 'run', '--locked', '--manifest-path', str(scratch / 'Cargo.toml'), '-p', 'pp-storage', '--lib', '-E', 'test(preparation_tests)', '--test-threads=2']
        def run():
            return subprocess.run(command, env=env, capture_output=True, text=True)
        baseline = run()
        if baseline.returncode:
            raise SystemExit(baseline.stdout + baseline.stderr)
        killed = 0
        for name, path, before, after in mutants:
            target = scratch / path
            original = target.read_text()
            if original.count(before) != 1:
                raise SystemExit(f'Mutation target is not unique: {name}')
            try:
                target.write_text(original.replace(before, after))
                result = run()
                output = result.stdout + result.stderr
                if result.returncode == 100 and 'FAIL [' in output:
                    killed += 1
                    print(f'KILLED {name}', flush=True)
                elif result.returncode == 0:
                    print(f'SURVIVED {name}', flush=True)
                else:
                    raise SystemExit(output)
            finally:
                target.write_text(original)
        print(f'{killed}/{len(mutants)} mutants killed')
        if killed != len(mutants):
            raise SystemExit(1)


if __name__ == '__main__':
    main()
