#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later

"""Exercise ordinary native-editor gutters across setup reload, without attaching hardware."""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--app', required=True, type=Path, help='Build with bkpt-automation')
    parser.add_argument('--toolkit', type=Path)
    args = parser.parse_args()
    repository = Path(__file__).resolve().parent.parent
    spec = importlib.util.spec_from_file_location('bkpt_benchmark', repository / 'script/benchmark-bkpt.py')
    benchmark = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(benchmark)
    directory = Path(tempfile.mkdtemp(prefix='bkpt-native-gutter-'))
    project = directory / 'project'
    settings = project / '.bkpt'
    settings.mkdir(parents=True)
    source = project / 'main.c'
    source.write_text('// SPDX-License-Identifier: GPL-3.0-or-later\nint main(void) {\n    return 0;\n}\n', encoding='utf-8')
    def git(*arguments):
        subprocess.run(['git', '-c', 'user.name=BKPT test', '-c', 'user.email=test@example.invalid',
            '-c', 'commit.gpgsign=false', '-c', 'core.autocrlf=false', *arguments],
            cwd=project, check=True, capture_output=True,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0)
    git('init', '--quiet')
    git('add', 'main.c')
    git('commit', '--quiet', '-m', 'Source fixture')
    source.write_text(source.read_text(encoding='utf-8').replace('return 0', 'return 1'), encoding='utf-8')
    (settings / 'bkpt.json').write_text(json.dumps({'debug': {'session': {
        'schemaVersion': 1, 'cores': [{'role': 'test', 'label': 'Test core',
            'images': [{'id': 'app', 'elf': 'firmware.elf'}], 'primaryImage': 'app'}],
        'breakpoints': [], 'recorder': {'enabled': False}}}}), encoding='utf-8')
    profile = directory / 'profile'
    (profile / 'config').mkdir(parents=True)
    if args.toolkit:
        (profile / 'config/bkpt-debugger.json').write_text(
            json.dumps({'toolkitPath': str(args.toolkit.resolve(strict=True))}), encoding='utf-8')
    environment = dict(os.environ, BKPT_ZED_AUTOMATION_DIR=str(directory),
                       BKPT_ZED_PROJECT=str(project), BKPT_AUTOMATION_BACKGROUND='1')
    for name in ('BKPT_AUTOMATION_VISIBLE', 'BKPT_ZED_SETTINGS_DIR'):
        environment.pop(name, None)
    client = benchmark.Automation(directory)
    process = None

    def until(predicate):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            snapshot = client.call('snapshot')
            if predicate(snapshot):
                return snapshot
            time.sleep(.1)
        raise AssertionError(f'Expected state not reached: {snapshot}')

    def points(snapshot):
        return snapshot['setup']['session']['breakpoints']

    try:
        with (directory / 'app.log').open('w', encoding='utf-8') as output:
            process = subprocess.Popen([str(args.app.resolve(strict=True)), '--foreground',
                '--user-data-dir', str(profile)], cwd=repository, env=environment,
                stdout=output, stderr=subprocess.STDOUT,
                creationflags=subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0)
            until(lambda snapshot: snapshot.get('setup') and not snapshot['busy'])
            client.call('open-native-file', path=str(source))
            deadline = time.monotonic() + 30
            while True:
                editors = client.call('host-snapshot')['nativeEditors']
                if any(editor.get('diffReady') for editor in editors):
                    break
                assert time.monotonic() < deadline, 'Git diff was not loaded'
                time.sleep(.1)
            for reload in (False, True):
                if reload:
                    client.call('reload-project')
                    until(lambda snapshot: snapshot.get('setup') and not snapshot['busy'])
                assert client.call('snapshot')['setup']['session']['cores'][0]['role'] == 'test'
                host = client.call('host-snapshot')
                editor = next(editor for editor in host['nativeEditors'] if Path(editor['path']) == source)
                assert editor['registered'], host
                assert editor['sourceUnchanged'], host
                selector = f"bkpt-gutter-{editor['id']}-2"
                client.call('ui-click', selector=selector)
                snapshot = until(lambda snapshot: len(points(snapshot)) == 1)
                assert points(snapshot)[0]['source'] == 'main.c'
                assert points(snapshot)[0]['line'] == 3
                client.call('ui-click', selector=selector, button='right')
                client.call('ui-click', selector='MENU_ITEM-Toggle source breakpoint')
                until(lambda snapshot: not points(snapshot))
            client.call('ui-focus-editor')
            client.call('ui-key', key='ctrl-end')
            client.call('ui-key', key='x')
            host = client.call('host-snapshot')
            editor = next(editor for editor in host['nativeEditors'] if Path(editor['path']) == source)
            assert not editor['sourceUnchanged'], host
            # An unsaved edit does not refuse a breakpoint: the click maps to the
            # saved line, and an edit below the line leaves its number alone.
            client.call('ui-click', selector=selector)
            snapshot = until(lambda snapshot: len(points(snapshot)) == 1)
            assert points(snapshot)[0]['line'] == 3, snapshot
            client.call('ui-click', selector=selector)
            until(lambda snapshot: not points(snapshot))
            client.call('ui-key', key='ctrl-z')
            assert client.call('snapshot')['session'] is None
            print('PASS: Git diff preserves fresh source; unsaved edit keeps saved line numbers; ordinary editor, reload, gutter and context menu; no hardware session')
    finally:
        if process is not None and process.poll() is None:
            try:
                client.call('quit')
                process.wait(timeout=15)
            finally:
                if process.poll() is None:
                    process.terminate()
                    process.wait(timeout=15)
        print(f'Test artifacts: {directory}')


if __name__ == '__main__':
    main()
