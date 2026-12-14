#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later

"""Exercise standalone Flash through a populated Studio window with a recorder in place of a programmer."""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--app', required=True, type=Path)
    parser.add_argument('--directory', required=True, type=Path)
    args = parser.parse_args()
    root = args.directory.resolve()
    root.mkdir(parents=True, exist_ok=False)
    project = root / 'firmware'
    config = project / '.bkpt'
    config.mkdir(parents=True)
    profile = root / 'profile'
    (profile / 'config').mkdir(parents=True)
    (profile / 'config/settings.json').write_text(json.dumps({'session': {'trust_all_worktrees': True}}))
    paths = {'main/boot': 'boot image.elf', 'main/app': 'main/app.elf', 'peer/app': 'peer/app.elf'}
    for relative in paths.values():
        path = project / relative
        path.parent.mkdir(exist_ok=True)
        header = b'\x7fELF' + bytes([1, 1, 1]) + bytes(9)
        path.write_bytes(struct.pack('<16sHHIIIIIHHHHHH', header, 2, 40, 1, 0, 0, 0, 0, 52, 0, 0, 0, 0, 0))
    recorder = project / 'record.py'
    recorder.write_text("import json, os, sys\nfrom pathlib import Path\n"
                        "with Path('invocations').open('a') as output:\n"
                        " print(json.dumps([sys.argv[1:], json.loads(os.environ['BKPT_FLASH_IMAGES']), os.getenv('BKPT_ELF')]), file=output)\n")
    cases = {'Both cores': list(paths), 'Boot then app': ['main/boot', 'main/app'], 'Peer only': ['peer/app']}
    session = {'schemaVersion': 1, 'cores': [
        {'role': role, 'label': role, 'primaryImage': 'app', 'images': [
            {'id': key.split('/')[1], 'elf': path, 'bkptManualWithBuild': True}
            for key, path in paths.items() if key.split('/')[0] == role]}
        for role in ['main', 'peer']]}
    local = {'schemaVersion': 1, 'hardware': {'probeKind': 'stlink', 'serial': 'offline-test', 'engine': str(project / 'uninstalled-toolkit')},
             'flashProfiles': [{'name': name, 'executable': sys.executable,
                                'arguments': [str(recorder), '${probeSerial}'] + ['${image:' + key + '}' for key in keys]}
                               for name, keys in cases.items()]}
    local['flashProfiles'].append({'name': 'Programmer failure', 'executable': sys.executable,
                                   'arguments': ['-c', 'raise SystemExit(9)']})
    local['flashProfiles'].append({'name': 'Slow programmer', 'executable': sys.executable,
                                   'arguments': ['-c', "import pathlib,time; pathlib.Path('started').touch(); time.sleep(60); pathlib.Path('finished').touch()"]})
    settings_path = config / 'bkpt.json'
    settings_path.write_text(json.dumps({'debug': {'session': session, 'sessionLocal': local}}))
    environment = dict(os.environ, BKPT_ZED_AUTOMATION_DIR=str(root), BKPT_ZED_PROJECT=str(project),
                       BKPT_AUTOMATION_BACKGROUND='1', BKPT_ZED_SETTINGS_DIR=str(profile / 'config'))
    environment.pop('BKPT_AUTOMATION_VISIBLE', None)
    spec = importlib.util.spec_from_file_location('benchmark', Path(__file__).with_name('benchmark-bkpt.py'))
    benchmark = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(benchmark)
    client = benchmark.Automation(root)
    def click(selector):
        deadline = time.monotonic() + 12
        while True:
            try:
                return client.call('ui-click', selector=selector)
            except RuntimeError:
                if time.monotonic() >= deadline:
                    raise
                time.sleep(.1)

    def run_profile(name, keys, expected, invocation, *, repeat=False, remember=False):
        if repeat:
            click('transport-flash-run')
        else:
            click('transport-flash')
            click('flash-profile-' + name)
            if remember:
                click('flash-skip-confirmation')
            click('ok')
        deadline = time.monotonic() + 20
        while True:
            capture = project / 'invocations'
            lines = capture.read_text().splitlines() if capture.exists() else []
            if len(lines) == invocation:
                break
            if time.monotonic() >= deadline:
                status = client.call('build-status')
                raise AssertionError((name, status.get('error'), client.call('snapshot').get('error')))
            time.sleep(.1)
        argv, images, elf = json.loads(lines[-1])
        assert argv == ['offline-test', *expected], argv
        assert [image['coreRole'] + '/' + image['imageId'] for image in images] == keys, images
        assert elf == (expected[0] if len(keys) == 1 else None)
        print(f'{name}: verified {len(keys)} ordered images', flush=True)
        while client.call('build-status')['busy']:
            if time.monotonic() >= deadline:
                raise AssertionError('Programmer did not exit')

    with (root / 'app.log').open('w', encoding='utf-8') as log:
        process = subprocess.Popen([str(args.app.resolve(strict=True)), '--foreground', '--user-data-dir', str(profile)],
                                   env=environment, stdout=log, stderr=subprocess.STDOUT,
                                   creationflags=subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0)
        try:
            deadline = time.monotonic() + 45
            while True:
                snapshot = client.call('snapshot')
                if snapshot.get('setup') and not snapshot.get('busy'):
                    assert len(snapshot['setup']['session']['cores']) == 2
                    break
                if time.monotonic() >= deadline:
                    raise AssertionError('Debug setup did not open')
            # The first run has no default. Opening a choice must not start a worker.
            click('transport-flash-run')
            click('flash-profile-Both cores')
            click('flash-skip-confirmation')
            click('cancel')
            assert not (project / 'invocations').exists()
            click('transport-flash')
            click('flash-commands-shortcut')
            original = local['flashProfiles'][0]['arguments']
            click('flash-edit-Both cores')
            click('flash-delete-4')
            click('flash-cancel-edit')
            assert json.loads(settings_path.read_text())['debug']['sessionLocal']['flashProfiles'][0]['arguments'] == original
            for token, expected_args in [(3, original[:-1] + ['${probeSerial}']), (2, original)]:
                click('flash-edit-Both cores')
                click('flash-delete-4')
                click('flash-insert-token')
                click(f'flash-token-{token}')
                click('flash-save-edit')
                deadline = time.monotonic() + 15
                while True:
                    state = client.call('snapshot')
                    saved = json.loads(settings_path.read_text())['debug']['sessionLocal']['flashProfiles'][0]
                    if not state['saving'] and saved['arguments'] == expected_args:
                        break
                    if time.monotonic() >= deadline:
                        raise AssertionError(('Flash command did not save in order', saved))
                    time.sleep(.1)
            print('Inline flash editing and cancellation verified', flush=True)
            click('transport-flash')
            click('flash-settings-shortcut')
            client.call('ui-bounds', selector='found-firmware-main-boot')
            click('found-firmware-main-app')
            click('alternate-main-app-peer/app.elf')
            deadline = time.monotonic() + 15
            while True:
                state = client.call('snapshot')
                bindings = state['setup']['local']['cores']
                alternate = bindings.get('main', {}).get('imagePaths', {}).get('app', '')
                if not state['saving'] and Path(alternate) == Path('peer/app.elf'):
                    assert not bindings.get('main', {}).get('imagePaths', {}).get('boot')
                    assert not bindings.get('peer', {}).get('imagePaths', {}).get('app')
                    break
                if time.monotonic() >= deadline:
                    raise AssertionError(('Alternate was not saved on the selected core', bindings))
            run_profile('Boot then app', cases['Boot then app'],
                        [str(project / paths['main/boot']), str(project / paths['peer/app'])], 1)
            click('undo-firmware')
            deadline = time.monotonic() + 15
            while True:
                state = client.call('snapshot')
                if not state['saving'] and not state['setup']['local']['cores'].get('main', {}).get('imagePaths', {}).get('app'):
                    break
                if time.monotonic() >= deadline:
                    raise AssertionError('Firmware Undo did not restore the original mapping')
            print('Alternate ELF and Undo: selected image only', flush=True)
            workloads = [*cases.items(), ('Boot then app', cases['Boot then app'])]
            for index, (name, keys) in enumerate(workloads, 1):
                if index == len(workloads):
                    session['cores'] = session['cores'][:1]
                    settings = json.loads(settings_path.read_text())
                    settings['debug']['session'] = session
                    settings_path.write_text(json.dumps(settings))
                    client.call('reload-project')
                    deadline = time.monotonic() + 20
                    while True:
                        state = client.call('snapshot')
                        if state.get('setup') and len(state['setup']['session']['cores']) == 1 and not state['busy']:
                            break
                        if time.monotonic() >= deadline:
                            raise AssertionError('Single-core project did not load')
                run_profile(name, keys, [str(project / paths[key]) for key in keys], index + 1,
                            remember=index == len(workloads))
            repeat_name, repeat_keys = workloads[-1]
            run_profile(repeat_name, repeat_keys, [str(project / paths[key]) for key in repeat_keys],
                        len(workloads) + 2, repeat=True)
            click('transport-flash')
            click('flash-profile-Programmer failure')
            click('ok')
            deadline = time.monotonic() + 20
            while True:
                terminal = client.call('build-terminal')
                if 'Exited(9)' in str(terminal['text']):
                    break
                if time.monotonic() >= deadline:
                    raise AssertionError(('Programmer exit was not shown', terminal))
                time.sleep(.1)
            print('Programmer failure: exit 9 reported', flush=True)
            click('transport-flash')
            click('flash-profile-Slow programmer')
            click('ok')
            deadline = time.monotonic() + 20
            while not (project / 'started').exists():
                if time.monotonic() >= deadline:
                    raise AssertionError('Slow programmer did not start')
                time.sleep(.1)
            click('transport-flash')
            click('flash-cancel-command')
            while client.call('build-status')['busy']:
                if time.monotonic() >= deadline:
                    raise AssertionError('Programmer did not stop after Cancel')
            assert not (project / 'finished').exists()
            assert 'cancelled: true' in str(client.call('build-terminal')['text'])
            print('Cancel: running programmer stopped', flush=True)
            settings = json.loads(settings_path.read_text())
            settings['debug']['sessionLocal']['hardware']['probeKind'] = 'simulator'
            settings_path.write_text(json.dumps(settings))
            client.call('reload-project')
            deadline = time.monotonic() + 20
            while True:
                state = client.call('snapshot')
                if state.get('setup') and state['setup']['local']['hardware']['probeKind'] == 'simulator':
                    break
                if time.monotonic() >= deadline:
                    raise AssertionError('Simulator target did not load')
            click('transport-flash')
            try:
                client.call('ui-bounds', selector='flash-profile-Both cores')
            except RuntimeError as error:
                assert 'not rendered' in str(error), error
            else:
                raise AssertionError('Flash menu opened for simulator')
            click('transport-flash-run')
            assert len((project / 'invocations').read_text().splitlines()) == len(workloads) + 2
            print('Simulator: disabled', flush=True)
        finally:
            if process.poll() is None:
                try:
                    client.call('quit')
                    process.wait(timeout=12)
                finally:
                    if process.poll() is None:
                        process.terminate()
                        process.wait(timeout=12)


if __name__ == '__main__':
    main()
