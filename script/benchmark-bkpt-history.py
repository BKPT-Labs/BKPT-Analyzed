#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later

"""Generate and benchmark large synthetic instruction-history recordings.

Example (use paths outside the checkout for all generated files):
  python script/benchmark-bkpt-history.py --template /saved/decoded \
      --output /tmp/history-large --invocations 2000000 --functions 4096 \
      --app /build/bkpt-analyzed-studio --toolkit /toolkit/bkpt
  python script/benchmark-bkpt-history.py --recording /tmp/history-large/recording \
      --output /tmp/history-next --app /build/next --toolkit /toolkit/bkpt \
      --baseline /tmp/history-large/report.json

An existing schema-1 recording supplies the frozen ELF and SQLite schema only.
All calls/statistics are synthetic. This exercises the real recording reader and
native UI, not ETM decoding or source correctness. No hardware or OS input is used.
The hidden window measures CPU draw via Perf; it cannot qualify presentation/GPU.
Use benchmark-bkpt.py separately for visible presentation measurements.
"""

import argparse
from collections import Counter
from contextlib import closing
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import platform
import shutil
import sqlite3
import subprocess
import time

REPO = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location('benchmark_bkpt', Path(__file__).with_name('benchmark-bkpt.py'))
hooks = importlib.util.module_from_spec(spec)
spec.loader.exec_module(hooks)


class HistoryAutomation(hooks.Automation):
    def __init__(self, directory, full_snapshots=False):
        super().__init__(directory, timeout=120)
        self.full_snapshots = full_snapshots

    def call(self, action, **arguments):
        if action != 'history-state' or not self.full_snapshots:
            return super().call(action, **arguments)
        snapshot = super().call('snapshot', **arguments)
        data = snapshot['history'].get('analysis')
        if data:
            data['functions'] = len(data['functions'])
            data['edges'] = len(data['edges'])
        snapshot['historyAnalysis'].setdefault('ready', bool(data))
        snapshot['views'] = [view['kind'] for view in snapshot['views']]
        return snapshot


def save(path, value):
    path.write_text(json.dumps(value, indent=2) + '\n', encoding='utf-8')


def generate(template, destination, invocations=2_000_000, functions=4096, depth=12, label_width=96):
    if not 1 <= invocations < 2**31 - 1 or not 4 <= functions <= 100_000:
        raise ValueError('Require 1..2147483646 invocations and 4..100000 functions')
    if not 3 <= depth <= 1024 or not 16 <= label_width <= 1024:
        raise ValueError('Require depth 3..1024 and label width 16..1024')
    template = Path(template).resolve(strict=True)
    if template.is_file():
        template = template.parent
    source = json.loads((template / 'source.json').read_text(encoding='utf-8'))
    if len(source['image_set']['images']) != 1:
        raise ValueError('Use a single-image template; synthetic fixtures do not model image routing')
    with closing(sqlite3.connect((template / 'history.vadb').as_uri() + '?mode=ro', uri=True)) as original:
        metadata = dict(original.execute('SELECT key,value FROM meta'))
        schema = original.execute("SELECT type,sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'").fetchall()
    if metadata.get('format') != 'etm-calltree' or metadata.get('version') != '1':
        raise ValueError('Expected native instruction-history schema 1')
    destination = Path(destination)
    destination.mkdir(parents=True, exist_ok=False)
    shutil.copyfile(template / 'image.elf', destination / 'image.elf')
    elf_hash = hashlib.sha256((destination / 'image.elf').read_bytes()).hexdigest()
    source['capture_id'] = 'synthetic-ui-regression'
    source['image_set']['images'][0]['elf'] = 'image.elf'
    metadata = {key: metadata[key] for key in ('format', 'version', 'unit', 'cpu_hz') if key in metadata}
    template_identity = hashlib.sha256(json.dumps(dict(schema=sorted(schema), metadata=metadata, source=source), sort_keys=True).encode()).hexdigest()
    configuration = dict(generator=2, invocations=invocations + 1, functions=functions, template_identity=template_identity,
                         depth=depth, label_width=label_width, elf_sha256=elf_hash)
    identity = hashlib.sha256(json.dumps(configuration, sort_keys=True).encode()).hexdigest()
    source['capture_id'] = 'synthetic-ui-regression-' + identity[:16]
    save(destination / 'source.json', source)
    stride = depth * 4 + 100
    groups = (invocations + depth - 1) // depth
    total = groups * stride
    metadata.update(total=str(total), decoder='synthetic UI regression fixture', branches_recorded='0',
                    snapshot_wrapped='0', has_etm='1', has_va='0', rtos='none',
                    elf='image.elf', elf_sha256=elf_hash, capture_source='synthetic-ui')
    rows = [[index, ('synthetic_%05d_' % index).ljust(label_width, 'x'), 0, 0, '', 0,
             0, 0, 0, int(index % 37 == 0 and index > 1), -1] for index in range(functions)]
    rows[0][6:9] = [1, groups * 2, total]
    edges = Counter()
    static_edges = set()
    with closing(sqlite3.connect(destination / 'history.vadb')) as database, database:
        for kind, sql in schema:
            if kind == 'table':
                database.execute(sql)
        database.executemany('INSERT INTO meta(key,value) VALUES (?,?)', metadata.items())
        insert = 'INSERT INTO invocations(id,fn,parent,depth,t0,t1,site_pc,site_file,site_line,kind,exc_num,gap_reconstructed) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)'
        batch = [(0, 0, -1, 0, 0, total, 0, '', 0, 0, -1, 0)]
        for group in range(groups):
            first = group * depth + 1
            count = min(depth, invocations - group * depth)
            parent_function = 0
            for level in range(1, count + 1):
                # A shared hub stresses fan-in/out; adjacent repeated IDs exercise recursion.
                function = 1 if level == 2 else 2 + (group * (1 if level == 1 else 17) + level // 2) % (functions - 2)
                start, end = group * stride + level, (group + 1) * stride - level
                invocation = first + level - 1
                batch.append((invocation, function, 0 if level == 1 else invocation - 1,
                              level, start, end, 0, '', 0, rows[function][9], -1, 0))
                rows[function][6] += 1
                rows[function][7] += end - start if level == count else 2
                rows[function][8] += end - start
                edges[parent_function, function] += 1
                static_edges.add((function, 2 + (function + 103) % (functions - 2)))
                parent_function = function
            if len(batch) >= 10_000:
                database.executemany(insert, batch)
                batch.clear()
        database.executemany(insert, batch)
        database.executemany('INSERT INTO functions(id,name,pc,size,file,line,calls,self,incl,kind,exc_num) VALUES (?,?,?,?,?,?,?,?,?,?,?)', rows)
        database.executemany('INSERT INTO edges(caller,callee,count) VALUES (?,?,?)', ((a, b, count) for (a, b), count in sorted(edges.items())))
        database.executemany('INSERT INTO static_edges(caller,callee) VALUES (?,?)', sorted(static_edges))
        for kind, sql in schema:
            if kind == 'index':
                database.execute(sql)
        database.execute('ANALYZE')
    manifest = dict(configuration, identity=identity, edges=len(edges), static_edges=len(static_edges),
                    positions=total, stride=stride, description='Synthetic UI workload; not a captured or decoded trace')
    save(destination / 'fixture.json', manifest)
    return manifest


def settle(client, analysis=True):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        snapshot = client.call('history-state')
        history = snapshot.get('history', {})
        if history.get('analysis_error') or history.get('error'):
            raise RuntimeError(history.get('analysis_error') or history['error'])
        if history.get('selected') and not history.get('pending') and (not analysis or (history.get('analysis') and snapshot['historyAnalysis']['ready'])):
            return snapshot
        time.sleep(.2)
    raise TimeoutError('History queries did not settle')


def sweep(client, frames, row, shift=False, reverse=False):
    client.call('history-graph', operation='sweep', frames=frames, row=row, shift=shift, reverse=reverse)
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        time.sleep(.5)
        snapshot = client.call('history-state')
        if snapshot.get('historyGraphSweep') == frames:
            return snapshot
    raise TimeoutError('History sweep did not finish')


def stage_problems(before, after, sample, frames, shift, reverse, focus_changes=False, retained_overview=True):
    problems = []
    if after['historyGraph']['geometryBuilds'] != before['historyGraph']['geometryBuilds']:
        problems.append('Pointer motion rebuilt flame geometry')
    if not 0 < after['historyGraph']['blocks'] <= 8192:
        problems.append('Flame exceeded its node bound')
    if after['historyGraph'].get('labels', 0) > 8192:
        problems.append('Flame exceeded its label cache bound')
    analysis = after['historyAnalysis']
    if len(analysis['callers']) > 64 or len(analysis['callees']) > 64:
        problems.append('Call graph exceeded its connection bound')
    scopes = {entry['name']: entry for entry in sample['debugger']['scopes']}
    if not focus_changes and retained_overview:
        for name in ('history call paint', 'history call layout', 'history function rows'):
            if scopes.get(name, {}).get('calls', 0):
                problems.append(f'Unchanged overview rebuilt {name}')
    if scopes.get('history function sort', {}).get('calls', 0):
        problems.append('Pointer motion sorted the unchanged function table')
    # An unchanged overview hover should reuse the cached child views entirely.
    required = (['history flame paint'] if shift else []) + (['history function rows', 'history call paint'] if focus_changes else [])
    for name in required:
        if not scopes.get(name, {}).get('calls', 0):
            problems.append(f'{name} was not exercised')
    timing = sample['windowMs']['window CPU draw']
    if timing['count'] < frames or not isinstance(timing['p95'], (int, float)) or not math.isfinite(timing['p95']):
        problems.append('Insufficient/invalid native CPU draw samples')
    if shift:
        if 'Code' in after.get('views', []):
            problems.append('Shift scrub opened Code over the flame')
        span = after['historyGraph'].get('scrub')
        if not span:
            problems.append('Shift sweep did not produce a reveal span')
        elif reverse and span['position'] >= before['historyGraph']['scrub']['position']:
            problems.append('Backward scrub did not move the reveal boundary back')
    return problems


def compare(report, baseline):
    if any(report[key] != baseline.get(key) for key in ('schema', 'fixture', 'machine', 'configuration')):
        return ['Baseline differs in fixture, machine, build profile, scale or workload; cannot compare']
    if [stage['name'] for stage in report['stages']] != [stage['name'] for stage in baseline.get('stages', [])]:
        return ['Baseline stages differ; cannot compare']
    problems = []
    if baseline.get('problems') or any(stage.get('problems') for stage in baseline['stages']):
        return ['Baseline contains failures; cannot compare']
    for stage, previous in zip(report['stages'], baseline['stages']):
        current = stage['sample']['windowMs']['window CPU draw']['p95']
        old = previous['sample']['windowMs']['window CPU draw']['p95']
        if any(not isinstance(value, (int, float)) or not math.isfinite(value) or value < 0 for value in (current, old)):
            problems.append(f'{stage["name"]}: invalid timing; cannot compare')
            continue
        if current > max(old * 1.25, old + 2):
            problems.append(f'{stage["name"]}: CPU draw p95 regressed {old:.2f} -> {current:.2f} ms')
    if 'open_seconds' in report and 'open_seconds' in baseline:
        current, old = report['open_seconds'], baseline['open_seconds']
        if not math.isfinite(current) or not math.isfinite(old):
            problems.append('Invalid recording load time; cannot compare')
        elif current > max(old * 1.5, old + 2):
            problems.append(f'Recording load regressed {old:.2f} -> {current:.2f} seconds')
    return problems


def run(args, recording, output):
    run_directory = output / 'run'
    run_directory.mkdir()
    settings = run_directory / 'settings'
    settings.mkdir()
    project = run_directory / 'project'
    project.mkdir()
    save(settings / 'bkpt-debugger.json', dict(toolkitPath=str(args.toolkit.resolve(strict=True))))
    def tile(name):
        return dict(type='tile', items=[name], active=0)
    layout = dict(type='split', axis='Horizontal', weights=[.5, .5], children=[tile('etm_history'),
        dict(type='split', axis='Vertical', weights=[.52, .48], children=[tile('etm_functions'), tile('etm_call_graph')])])
    save(settings / 'layout-default.json', dict(dock=dict(version=1, root=layout), code_mode='source', code_ratio=.6))
    environment = dict(os.environ, BKPT_ZED_AUTOMATION_DIR=str(run_directory), BKPT_ZED_PROJECT=str(project),
                       BKPT_ZED_SETTINGS_DIR=str(settings), BKPT_AUTOMATION_BACKGROUND='1')
    environment.pop('BKPT_AUTOMATION_VISIBLE', None)
    client = HistoryAutomation(run_directory, args.full_snapshots)
    fixture = json.loads((recording / 'fixture.json').read_text(encoding='utf-8'))
    report = dict(schema=1, fixture=fixture, machine=dict(node=platform.node(), system=platform.platform()),
                  measurement='Hidden native CPU draw via Perf; GPU and presentation excluded',
                  executable=str(args.app.resolve(strict=True)), stages=[], problems=[])
    with (run_directory / 'app.log').open('w', encoding='utf-8') as log:
        process = subprocess.Popen([report['executable'], '--foreground', '--user-data-dir', str(run_directory / 'profile')],
                                   cwd=REPO, env=environment, stdout=log, stderr=log,
                                   creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
        try:
            status = client.call('automation-status')
            if status['visible'] or status['active']:
                raise RuntimeError('Expected a hidden, inactive benchmark window')
            client.call('test-window-size', width=1800, height=1100)
            opened = time.monotonic()
            client.call('history', operation='open', path=str(recording / 'history.vadb'))
            settle(client, False)
            for view in ('Trace Functions', 'Trace Call Graph', 'Instruction History'):
                client.call('view', view=view)
                settle(client)
            report['open_seconds'] = time.monotonic() - opened
            snapshot = settle(client)
            data = snapshot['history']['analysis']
            if data['functions'] != min(fixture['functions'], 8192):
                raise RuntimeError('Analysis did not load the expected bounded function count')
            if data['dynamic_complete'] != (fixture['edges'] <= 8192):
                raise RuntimeError('Recorded-call completeness does not match the generated fixture')
            report['loaded'] = dict(functions=data['functions'], edges=data['edges'], warnings=data['warnings'])
            client.call('performance', operation='on')
            for zoomed in (False, True):
                if zoomed:
                    for attempt in range(24):
                        span = snapshot['historyGraph']['end'] - snapshot['historyGraph']['start']
                        if span <= fixture['stride'] * 128:
                            break
                        bounds = snapshot['historyGraph']['bounds']
                        client.call('history-graph', operation='input', event='wheel', x=bounds['x'] + 1, y=bounds['y'] + 2, dy=150)
                        time.sleep(.3)
                        snapshot = settle(client)
                        if snapshot['historyGraph']['end'] - snapshot['historyGraph']['start'] >= span:
                            raise RuntimeError('Detail zoom stopped making progress')
                    else:
                        raise RuntimeError('Detail zoom exceeded 24 gestures')
                row = 1 if zoomed else 0
                sweep(client, 24, row)
                for gesture, shift, reverse in [('hover', False, False), ('reveal', True, False), ('rewind', True, True)]:
                    sweep(client, 24, row, shift, reverse)
                    before = settle(client)
                    client.call('performance', operation='reset')
                    after = sweep(client, args.frames, row, shift, reverse)
                    sample = client.call('performance', operation='capture')
                    problems = stage_problems(before, after, sample, args.frames, shift, reverse,
                                              focus_changes=zoomed, retained_overview=not args.full_snapshots)
                    untaken = any(edge['count'] == 0 for edge in after['historyAnalysis']['callers'] + after['historyAnalysis']['callees'])
                    if not data['dynamic_complete'] and untaken:
                        problems.append('Partial call data incorrectly marked a connection untaken')
                    if zoomed and data['dynamic_complete'] and not untaken:
                        problems.append('Complete fixture did not exercise dashed untaken connections')
                    stage = dict(name=('detail-' if zoomed else 'overview-') + gesture, sample=sample, problems=problems,
                                 geometry_builds=[before['historyGraph']['geometryBuilds'], after['historyGraph']['geometryBuilds']],
                                 blocks=after['historyGraph']['blocks'], scrub=after['historyGraph'].get('scrub'))
                    if args.max_p95_ms and sample['windowMs']['window CPU draw']['p95'] > args.max_p95_ms:
                        problems.append(f'CPU draw p95 exceeded {args.max_p95_ms} ms')
                    report['stages'].append(stage)
                    print(stage['name'], sample['windowMs']['window CPU draw'], problems, flush=True)
                bounds = after['historyGraph']['bounds']
                client.call('history-graph', operation='input', event='down', button='right', x=bounds['x'] + 1, y=bounds['y'] + 1)
                snapshot = settle(client)
                if snapshot['historyGraph'].get('scrub') is not None:
                    report['problems'].append('Right-click did not clear the reveal span')
            report['configuration'] = dict(width=1800, height=1100, scale=status['scale'], frames=args.frames,
                                          build=sample['build'], layout=layout, full_snapshots=args.full_snapshots, warmup_per_stage=24)
            report['configuration']['toolkit_sha256'] = hashlib.sha256(args.toolkit.read_bytes()).hexdigest()
            if args.baseline:
                report['problems'].extend(compare(report, json.loads(args.baseline.read_text(encoding='utf-8'))))
            save(output / 'report.json', report)
            client.call('screenshot')
        except Exception as error:
            report['problems'].append(str(error))
            save(output / 'report.json', report)
            raise
        finally:
            try:
                client.call('quit')
                process.wait(timeout=30)
            except (RuntimeError, TimeoutError, subprocess.TimeoutExpired):
                process.terminate()
                process.wait(timeout=15)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument('--template', type=Path, help='Existing decoded single-image recording (schema and ELF only)')
    source.add_argument('--recording', type=Path, help='Reuse a generated fixture directory')
    parser.add_argument('--output', required=True, type=Path, help='New directory outside a Git checkout')
    parser.add_argument('--invocations', type=int, default=2_000_000, help='Non-root calls; default 2000000')
    parser.add_argument('--functions', type=int, default=4096)
    parser.add_argument('--depth', type=int, default=12)
    parser.add_argument('--label-width', type=int, default=96)
    parser.add_argument('--generate-only', action='store_true')
    parser.add_argument('--app', type=Path, help='Development build with bkpt-automation enabled')
    parser.add_argument('--toolkit', type=Path)
    parser.add_argument('--frames', type=int, default=240)
    parser.add_argument('--baseline', type=Path)
    parser.add_argument('--full-snapshots', action='store_true', help='Compatibility with older automation builds; use for BOTH sides of a comparison')
    parser.add_argument('--max-p95-ms', type=float, help='Optional machine-specific CPU draw limit')
    args = parser.parse_args()
    if not args.generate_only and (not args.app or not args.toolkit):
        parser.error('--app and --toolkit are required unless --generate-only')
    if not 30 <= args.frames <= 500:
        parser.error('--frames must be between 30 and 500')
    output = args.output.resolve()
    if any((parent / '.git').exists() for parent in [output, *output.parents]):
        parser.error('Generated fixtures/results must stay outside Git checkouts')
    output.mkdir(parents=True, exist_ok=False)
    recording = args.recording.resolve(strict=True) if args.recording else output / 'recording'
    if args.template:
        print(generate(args.template, recording, args.invocations, args.functions, args.depth, args.label_width), flush=True)
    if not args.generate_only:
        report = run(args, recording, output)
        if report['problems'] or any(stage['problems'] for stage in report['stages']):
            raise SystemExit('History regression failed; see ' + str(output / 'report.json'))


if __name__ == '__main__':
    main()
