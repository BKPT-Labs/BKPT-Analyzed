#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later

"""Measure an already-open visible BKPT workbench without taking desktop input."""

import argparse
import json
import math
import os
from pathlib import Path
import platform
import socket
import sys
import time
import uuid


class Automation:
    def __init__(self, directory, timeout=45):
        self.directory = Path(directory).resolve(strict=True)
        self.timeout = timeout

    def call(self, action, **arguments):
        request = dict(id=uuid.uuid4().hex, action=action, **arguments)
        temporary = self.directory / (request['id'] + '.tmp')
        temporary.write_text(json.dumps(request), encoding='utf-8')
        deadline = time.monotonic() + self.timeout
        while True:
            try:
                temporary.replace(self.directory / 'automation.txt')
                break
            except PermissionError:
                # Windows can briefly deny replacement while the watcher reads it.
                if time.monotonic() >= deadline:
                    temporary.unlink(missing_ok=True)
                    raise
                time.sleep(.01)
        while time.monotonic() < deadline:
            try:
                reply = json.loads((self.directory / 'automation.out').read_text(encoding='utf-8'))
                if reply['id'] == request['id']:
                    if not reply.get('ok'):
                        raise RuntimeError(reply.get('error', reply))
                    return reply['result']
            except (FileNotFoundError, PermissionError, json.JSONDecodeError):
                pass
            time.sleep(.1)
        raise TimeoutError(f'No reply to {action}; is the automation build still running?')

    def resize(self, width, height, steps):
        motion = self.call('visible-resize', width=width, height=height, steps=steps)
        deadline = time.monotonic() + self.timeout
        while time.monotonic() < deadline:
            status = self.call('automation-status')
            current = status['motion']
            if current['generation'] != motion['generation']:
                raise RuntimeError('Another controller replaced the measured resize')
            if current['completed'] == motion['steps']:
                if abs(status['width'] - width) > 2 or abs(status['height'] - height) > 2:
                    raise RuntimeError(f'Native resize did not reach {width}x{height}: {status}')
                return status
            time.sleep(.1)
        raise TimeoutError('Native resize did not finish')


def workload(snapshot):
    return {key: snapshot['workload'].get(key) for key in (
        'phase', 'panels', 'visibleLanes', 'catalogs', 'symbols', 'watches', 'cores', 'images'
    )}


def validate_sample(stage, minimum):
    problems = []
    sample = stage['sample']
    if sample['workload'].get('busy') or sample['workload'].get('catalogsLoading'):
        problems.append('workload is still loading or busy')
    if workload(stage['start']) != workload(sample):
        problems.append('workload changed during measurement')
    for name in ('window CPU draw', 'dirty to present'):
        stats = sample['windowMs'][name]
        if stats['count'] < minimum:
            problems.append(f'{name}: {stats["count"]} samples; need {minimum}')
        if any(not isinstance(stats.get(key), (int, float)) or not math.isfinite(stats[key])
               for key in ('p50', 'p95')):
            problems.append(f'{name}: missing/invalid timings')
    pacing = sample['pacing']
    drawn = sum(row['drawn'] for row in pacing)
    measured = sum(row['onTime'] + row['late'] for row in pacing)
    if not drawn or measured < drawn * .8:
        problems.append('too few native presentation samples; keep the window visible and unobscured')
    if not stage['window']['visible']:
        problems.append('window is not visible')
    if sample['windowMs'].get('input to frame', {}).get('count', 0):
        problems.append('input occurred during measurement; repeat without manual interaction')
    start_window = stage.get('startWindow')
    if start_window:
        if any(abs(stage['window'][key] - start_window[key]) > 2 for key in ('width', 'height')):
            problems.append('window geometry changed outside the completed resize sweep')
        if stage['window']['active'] != start_window['active']:
            problems.append('window focus changed during measurement')
    return problems


def compare(result, baseline, relative=.15, noise_ms=2.):
    incompatible, regressions = [], []
    for key in ('schema', 'machine', 'configuration', 'layout', 'theme'):
        if result.get(key) != baseline.get(key):
            incompatible.append(f'{key} differs')
    old_stages = {stage['name']: stage for stage in baseline['stages']}
    if set(old_stages) != {stage['name'] for stage in result['stages']}:
        incompatible.append('measurement stages differ')
    for stage in result['stages']:
        old = old_stages.get(stage['name'])
        if old is None:
            continue
        if stage['problems'] or old['problems']:
            incompatible.append(f'{stage["name"]}: invalid samples')
        if workload(stage['sample']) != workload(old['sample']):
            incompatible.append(f'{stage["name"]}: workload differs')
        for key in ('scale', 'active', 'width', 'height'):
            if stage['window'].get(key) != old['window'].get(key):
                incompatible.append(f'{stage["name"]}: {key} differs')
        rates = lambda sample: sorted(row['refreshMs'] or 0 for row in sample['pacing'])
        if rates(stage['sample']) != rates(old['sample']):
            incompatible.append(f'{stage["name"]}: display refresh differs')
        if stage['sample']['build'] != old['sample']['build']:
            incompatible.append(f'{stage["name"]}: build profile differs')
        if stage['sample'].get('refreshMs') != old['sample'].get('refreshMs'):
            incompatible.append(f'{stage["name"]}: overlay cadence differs')
        if stage.get('execution') != old.get('execution'):
            incompatible.append(f'{stage["name"]}: target execution state differs')
        for name in ('window CPU draw', 'dirty to present'):
            for quantile in ('p50', 'p95'):
                before = old['sample']['windowMs'][name][quantile]
                after = stage['sample']['windowMs'][name][quantile]
                if before is not None and after is not None and after > before * (1 + relative) + noise_ms:
                    regressions.append(f'{stage["name"]}: {name} {quantile} {before:.2f} -> {after:.2f} ms')
    return incompatible, regressions


def measure(client, name, operation, minimum):
    def execution():
        return {core['role']: (core['state'], core.get('revision'), core.get('stop'))
                for core in client.call('snapshot').get('cores') or []}
    before = execution()
    start_window = client.call('automation-status')
    start = client.call('performance', operation='reset')
    started = time.monotonic()
    operation()
    sample = client.call('performance', operation='capture')
    stage = dict(name=name, seconds=time.monotonic() - started, start=start,
                 sample=sample, startWindow=start_window, window=client.call('automation-status'),
                 views=client.call('performance', operation='views'))
    stage['problems'] = validate_sample(stage, minimum)
    stage['execution'] = {role: state[0] for role, state in before.items()}
    if before != execution():
        stage['problems'].append('target execution state changed during measurement')
    stats = sample['windowMs']['window CPU draw']
    print(f'{name}: CPU draw {stats["count"]} samples, p50={stats["p50"]} ms, p95={stats["p95"]} ms', flush=True)
    return stage


def parser():
    result = argparse.ArgumentParser(description=__doc__)
    result.add_argument('--automation-dir', required=True, type=Path)
    result.add_argument('--output', required=True, type=Path, help='JSON outside the repository')
    result.add_argument('--baseline', type=Path)
    result.add_argument('--label', default='working tree')
    result.add_argument('--idle-seconds', type=float, default=20)
    result.add_argument('--cycles', type=int, default=2)
    result.add_argument('--steps', type=int, default=120)
    result.add_argument('--size', type=int, nargs=2, default=[1200, 800], metavar=('WIDTH', 'HEIGHT'))
    result.add_argument('--resize-to', type=int, nargs=2, default=[1450, 900], metavar=('WIDTH', 'HEIGHT'))
    result.add_argument('--min-samples', type=int, default=30)
    result.add_argument('--regression-percent', type=float, default=15)
    result.add_argument('--noise-ms', type=float, default=2)
    return result


def main():
    args = parser().parse_args()
    if not (1 <= args.cycles <= 10 and 1 <= args.steps <= 120 and 1 <= args.idle_seconds <= 120
            and args.min_samples > 0 and args.regression_percent >= 0 and args.noise_ms >= 0):
        raise ValueError('Invalid measurement bounds')
    repository = Path(__file__).resolve().parent.parent
    output = args.output.resolve()
    if output.is_relative_to(repository):
        raise ValueError('Keep benchmark evidence outside the repository')
    if output.exists():
        raise ValueError('Choose a new output path to preserve previous measurements')
    client = Automation(args.automation_dir)
    # Exclusive across benchmark runs. Do not run another automation driver at
    # the same time; the app deliberately accepts a single command stream.
    lock = client.directory / 'benchmark.lock'
    descriptor = os.open(lock, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
    os.close(descriptor)
    original = None
    result = dict(schema=1, label=args.label, machine=dict(host=socket.gethostname(), os=platform.platform()),
                  configuration=dict(idleSeconds=args.idle_seconds, cycles=args.cycles, steps=args.steps,
                                     size=args.size, resizeTo=args.resize_to), stages=[])
    try:
        status = client.call('automation-status')
        if not status['visibleOptIn'] or not status['visible'] or status['maximized']:
            raise RuntimeError('Use a visible, restored automation window; no hidden measurements')
        if status['motion']['completed'] != status['motion']['steps']:
            raise RuntimeError('Another resize is in progress')
        original = status
        result['layout'] = client.call('layout')['dock']
        result['theme'] = client.call('ui-theme')
        client.resize(*args.size, 1)
        client.call('performance', operation='on')
        time.sleep(1)
        result['stages'].append(measure(client, 'idle', lambda: time.sleep(args.idle_seconds), args.min_samples))
        def sweep():
            for _ in range(args.cycles):
                client.resize(*args.resize_to, args.steps)
                client.resize(*args.size, args.steps)
        result['stages'].append(measure(client, 'window-resize', sweep, args.min_samples))
        result['measurement'] = ('Visible native rendering; CPU draw and scheduling, not GPU execution time. '
                                 'No synthetic input-latency claim. Keep the app unobscured and stop builds first.')
        result['invalid'] = [f'{stage["name"]}: {problem}' for stage in result['stages'] for problem in stage['problems']]
        result['regressions'] = []
        if args.baseline:
            old = json.loads(args.baseline.read_text(encoding='utf-8'))
            incompatible, regressions = compare(result, old, args.regression_percent / 100, args.noise_ms)
            result['invalid'].extend(incompatible)
            result['regressions'] = regressions
    finally:
        try:
            if original is not None:
                client.call('cancel-motion')
                client.resize(original['width'], original['height'], 1)
                if not original['performanceEnabled']:
                    client.call('performance', operation='off')
        finally:
            lock.unlink()
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(result, indent=2), encoding='utf-8')
    for problem in result['invalid'] + result['regressions']:
        print(problem)
    print(f'Saved {output}')
    return 2 if result['invalid'] else 1 if result['regressions'] else 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, RuntimeError, TimeoutError) as error:
        print(f'Invalid benchmark: {error}', file=sys.stderr)
        sys.exit(2)
