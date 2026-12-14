#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later

import copy
from contextlib import closing
import importlib.util
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('history_benchmark', Path(__file__).with_name('benchmark-bkpt-history.py'))
benchmark = importlib.util.module_from_spec(spec)
spec.loader.exec_module(benchmark)


class HistoryBenchmarkTests(unittest.TestCase):
    def test_generated_calls_and_statistics_agree_without_copying_template_events(self):
        with tempfile.TemporaryDirectory(prefix='bkpt-history-') as temporary:
            root = Path(temporary)
            template = root / 'template'
            template.mkdir()
            (template / 'image.elf').write_bytes(b'test ELF; reader validation is covered by the native run')
            benchmark.save(template / 'source.json', dict(capture_id='original', image_set=dict(images=[dict(elf='old-path')])))
            with closing(sqlite3.connect(template / 'history.vadb')) as database, database:
                database.executescript('''
                    CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT);
                    INSERT INTO meta VALUES ('format','etm-calltree'),('version','1');
                    INSERT INTO meta VALUES ('lost_packets','300');
                    CREATE TABLE functions(id INTEGER PRIMARY KEY,name TEXT,pc INTEGER,size INTEGER,file TEXT,line INTEGER,calls INTEGER,self INTEGER,incl INTEGER,kind INTEGER,exc_num INTEGER);
                    CREATE TABLE invocations(id INTEGER PRIMARY KEY,fn INTEGER,parent INTEGER,depth INTEGER,t0 INTEGER,t1 INTEGER,site_pc INTEGER,site_file TEXT,site_line INTEGER,kind INTEGER,exc_num INTEGER,gap_reconstructed INTEGER);
                    CREATE TABLE edges(caller INTEGER,callee INTEGER,count INTEGER,PRIMARY KEY(caller,callee));
                    CREATE TABLE static_edges(caller INTEGER,callee INTEGER,PRIMARY KEY(caller,callee));
                    CREATE TABLE branches(invocation INTEGER,t INTEGER,pc INTEGER,line INTEGER);
                    INSERT INTO branches VALUES (1,2,3,4);
                    CREATE INDEX i_inv_t0 ON invocations(t0);
                ''')
            destination = root / 'generated'
            manifest = benchmark.generate(template, destination, invocations=103, functions=16, depth=12)
            with closing(sqlite3.connect(destination / 'history.vadb')) as database:
                self.assertEqual(database.execute('SELECT count(*) FROM invocations').fetchone()[0], 104)
                self.assertEqual(database.execute('SELECT sum(calls),sum(self) FROM functions').fetchone(), (104, manifest['positions']))
                self.assertEqual(database.execute('SELECT count(*) FROM branches').fetchone()[0], 0)
                self.assertEqual(database.execute('SELECT sum(count) FROM edges').fetchone()[0], 103)
                self.assertIsNone(database.execute("SELECT value FROM meta WHERE key='lost_packets'").fetchone())
                self.assertEqual(database.execute('SELECT count(*) FROM invocations child JOIN invocations parent ON child.parent=parent.id WHERE child.t0<parent.t0 OR child.t1>parent.t1 OR child.depth!=parent.depth+1').fetchone()[0], 0)
                self.assertEqual(database.execute('SELECT count(*) FROM functions f WHERE f.calls!=(SELECT count(*) FROM invocations WHERE fn=f.id) OR f.incl!=coalesce((SELECT sum(t1-t0) FROM invocations WHERE fn=f.id),0)').fetchone()[0], 0)
                self.assertTrue(database.execute('SELECT count(*) FROM invocations c JOIN invocations p ON c.parent=p.id WHERE c.fn=p.fn').fetchone()[0])
            again = benchmark.generate(template, root / 'again', invocations=103, functions=16, depth=12)
            self.assertEqual(manifest, again)
            with closing(sqlite3.connect(template / 'history.vadb')) as database, database:
                database.execute('CREATE INDEX extra_inv_fn ON invocations(fn)')
            changed = benchmark.generate(template, root / 'changed', invocations=103, functions=16, depth=12)
            self.assertNotEqual(manifest['identity'], changed['identity'])
            self.assertNotEqual(json.loads((destination / 'source.json').read_text())['capture_id'], 'original')
            with self.assertRaises(FileExistsError):
                benchmark.generate(template, destination)

    def test_regression_rejects_changed_workloads_and_catches_slowdown(self):
        baseline = dict(schema=1, fixture=dict(identity='fixed'), machine='test', configuration=dict(scale=1),
                        problems=[], stages=[dict(name='detail-hover', problems=[], sample=dict(windowMs={'window CPU draw': dict(p95=10)}))])
        report = copy.deepcopy(baseline)
        report['stages'][0]['sample']['windowMs']['window CPU draw']['p95'] = 15
        self.assertIn('regressed', benchmark.compare(report, baseline)[0])
        report['fixture']['identity'] = 'different'
        self.assertIn('cannot compare', benchmark.compare(report, baseline)[0])
        report = copy.deepcopy(baseline)
        report['stages'][0]['sample']['windowMs']['window CPU draw']['p95'] = 11
        self.assertEqual(benchmark.compare(report, baseline), [])
        report['stages'][0]['sample']['windowMs']['window CPU draw']['p95'] = float('nan')
        self.assertIn('cannot compare', benchmark.compare(report, baseline)[0])

    def test_timing_pass_cannot_hide_geometry_rebuild_or_sort(self):
        before = dict(historyGraph=dict(geometryBuilds=1, blocks=100, scrub=dict(position=10)))
        after = dict(historyGraph=dict(geometryBuilds=2, blocks=100, scrub=dict(position=9)),
                     historyAnalysis=dict(callers=[], callees=[]))
        sample = dict(debugger=dict(scopes=[dict(name=name, calls=1) for name in (
            'history function sort', 'history flame paint', 'history function rows', 'history call paint')]),
            windowMs={'window CPU draw': dict(count=240, p95=.1)})
        problems = benchmark.stage_problems(before, after, sample, 240, True, True, focus_changes=True)
        self.assertEqual(len(problems), 2)
        self.assertTrue(any('geometry' in problem for problem in problems))
        self.assertTrue(any('sorted' in problem for problem in problems))

    def test_fast_frame_does_not_hide_rebuilding_unchanged_overview(self):
        before = dict(historyGraph=dict(geometryBuilds=1, blocks=100))
        after = dict(historyGraph=dict(geometryBuilds=1, blocks=100), historyAnalysis=dict(callers=[], callees=[]))
        sample = dict(debugger=dict(scopes=[dict(name=name, calls=1) for name in (
            'history call layout', 'history function rows', 'history call paint')]),
            windowMs={'window CPU draw': dict(count=240, p95=.1)})
        self.assertEqual(len(benchmark.stage_problems(before, after, sample, 240, False, False)), 3)


if __name__ == '__main__':
    unittest.main()
