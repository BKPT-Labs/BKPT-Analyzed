#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later

import copy
import importlib.util
import json
import tempfile
from unittest.mock import patch
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('benchmark', Path(__file__).with_name('benchmark-bkpt.py'))
benchmark = importlib.util.module_from_spec(spec)
spec.loader.exec_module(benchmark)


def report():
    sample = dict(workload=dict(phase='Attached', cores=2, images=3, symbols=337, busy=None),
                  windowMs={name: dict(count=100, p50=10., p95=15.) for name in
                            ('window CPU draw', 'dirty to present')},
                  pacing=[dict(refreshMs=16.67, drawn=100, onTime=80, late=20)], build='development')
    return dict(schema=1, machine='test', configuration={}, layout={}, stages=[
        dict(name='resize', start=copy.deepcopy(sample), sample=sample,
             window=dict(visible=True, scale=1.), problems=[])])


class BenchmarkTests(unittest.TestCase):
    def test_transient_command_file_lock_retries_the_same_request(self):
        with tempfile.TemporaryDirectory(prefix='bkpt-benchmark-') as directory:
            client = benchmark.Automation(directory, timeout=1)
            replace = Path.replace
            attempts = []
            def locked_then_delivered(source, destination):
                request = json.loads(source.read_text(encoding='utf-8'))
                attempts.append(request['id'])
                if len(attempts) < 3:
                    raise PermissionError('reader still holds the command file')
                result = replace(source, destination)
                (Path(directory) / 'automation.out').write_text(json.dumps(
                    dict(id=request['id'], ok=True, result={'delivered': True})), encoding='utf-8')
                return result
            with patch.object(Path, 'replace', locked_then_delivered):
                self.assertEqual(client.call('snapshot'), {'delivered': True})
            self.assertEqual(len(attempts), 3)
            self.assertEqual(len(set(attempts)), 1)
            self.assertEqual(list(Path(directory).glob('*.tmp')), [])

    def test_permanent_command_file_lock_times_out_without_partial_delivery(self):
        with tempfile.TemporaryDirectory(prefix='bkpt-benchmark-') as directory:
            with patch.object(Path, 'replace', side_effect=PermissionError('locked')):
                with self.assertRaises(PermissionError):
                    benchmark.Automation(directory, timeout=0).call('snapshot')
            self.assertFalse((Path(directory) / 'automation.txt').exists())
            self.assertEqual(list(Path(directory).glob('*.tmp')), [])

    def test_regression_and_noise_budget(self):
        old = report()
        current = copy.deepcopy(old)
        current['stages'][0]['sample']['windowMs']['window CPU draw']['p95'] = 22.
        incompatible, regressions = benchmark.compare(current, old)
        self.assertEqual(incompatible, [])
        self.assertEqual(len(regressions), 1)
        current['stages'][0]['sample']['windowMs']['window CPU draw']['p95'] = 16.
        self.assertEqual(benchmark.compare(current, old), ([], []))

    def test_different_workload_cannot_pass(self):
        old = report()
        current = copy.deepcopy(old)
        current['stages'][0]['sample']['workload']['images'] = 1
        self.assertTrue(benchmark.compare(current, old)[0])
        self.assertTrue(benchmark.validate_sample(current['stages'][0], 30))

    def test_hidden_or_sparse_presentation_is_invalid(self):
        stage = report()['stages'][0]
        self.assertEqual(benchmark.validate_sample(stage, 30), [])
        stage['sample']['pacing'][0].update(onTime=0, late=0)
        self.assertTrue(benchmark.validate_sample(stage, 30))
        stage['window']['visible'] = False
        stage['sample']['windowMs']['window CPU draw'].update(count=0, p50=None, p95=None)
        self.assertGreater(len(benchmark.validate_sample(stage, 30)), 2)

    def test_manual_input_or_changed_window_invalidates_capture(self):
        stage = report()['stages'][0]
        stage['sample']['windowMs']['input to frame'] = dict(count=1)
        self.assertTrue(benchmark.validate_sample(stage, 30))
        stage['sample']['windowMs']['input to frame']['count'] = 0
        stage['startWindow'] = dict(width=1200, height=800, active=False)
        stage['window'].update(width=2334, height=800, active=True)
        self.assertEqual(len(benchmark.validate_sample(stage, 30)), 2)

    def test_different_focus_or_geometry_is_not_a_comparable_baseline(self):
        old = report()
        current = copy.deepcopy(old)
        old['stages'][0]['window'].update(width=1200, height=800, active=True)
        current['stages'][0]['window'].update(width=1450, height=900, active=False)
        self.assertEqual(len(benchmark.compare(current, old)[0]), 3)


if __name__ == '__main__':
    unittest.main()
