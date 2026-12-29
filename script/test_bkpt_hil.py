# SPDX-License-Identifier: GPL-3.0-or-later
"""Build wiring and macOS HIL bundle checks without installing an app."""
import json
from pathlib import Path
import plistlib
import tempfile
import unittest
from unittest.mock import patch

import build_app
from script import build_bkpt_hil as hil


class HilBuildTests(unittest.TestCase):
    def test_hil_build_is_mac_only(self):
        for host in ('linux', 'win'):
            with patch.object(build_app, 'HOST', host), patch.object(build_app, 'local_config', return_value={}), \
                    patch.object(build_app, 'build_environment', return_value={}), self.assertRaisesRegex(ValueError, 'macOS'):
                build_app.main(['hil'])

    def test_explicit_toolkit_and_debug_automation(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory).resolve()
            env = {'CARGO_TARGET_DIR': str(target), 'CARGO_PROFILE_DEV_DEBUG_ASSERTIONS': 'false'}
            with patch.object(build_app, 'HOST', 'mac'), patch.object(build_app, 'local_config', return_value={}), \
                    patch.object(build_app, 'build_environment', return_value=env), \
                    patch.object(build_app, 'metal_toolchain_problem', return_value=None), \
                    patch.object(hil.subprocess, 'check_output', return_value='abc'), \
                    patch.object(hil.subprocess, 'run') as toolkit, patch.object(hil, 'check_toolkit'), \
                    patch.object(hil, 'stage') as stage, patch.object(build_app, 'cargo_binaries',
                            return_value=({}, [])) as compile_app:
                build_app.main(['hil', '--toolkit-package', str(target / 'bins')])
            toolkit.assert_not_called()
            command, _, actual, _ = compile_app.call_args.args
            self.assertIn('zed/bkpt-automation,cli/no-bundled-uninstall', command)
            self.assertIn('--locked', command)
            self.assertEqual(actual['CARGO_PROFILE_DEV_DEBUG_ASSERTIONS'], 'true')
            self.assertEqual(stage.call_args.args[1:3], (target / 'debug', target / 'bins'))
            self.assertEqual(env['CARGO_PROFILE_DEV_DEBUG_ASSERTIONS'], 'false')

    def test_cargo_reports_current_target_and_requires_both_binaries(self):
        root = Path('repo')
        target = root / 'target/aarch64-apple-darwin/debug'
        required = ('bkpt-analyzed-studio', 'cli')
        messages = [json.dumps(dict(reason='compiler-artifact', target={'name': name},
                                    fresh=False, executable=str(target / name))) for name in required]
        with patch.object(build_app, 'HOST', 'mac'), patch.object(build_app.subprocess, 'run') as run:
            run.return_value.stdout = '\n'.join(messages)
            actual, _ = build_app.cargo_binaries(['cargo'], root, {}, required)
            self.assertEqual(actual, {Path(name): target / name for name in required})
            run.return_value.stdout = messages[0]
            with self.assertRaisesRegex(ValueError, 'required binaries'):
                build_app.cargo_binaries(['cargo'], root, {}, required)

    def test_reject_incomplete_or_wrong_host_packages(self):
        with tempfile.TemporaryDirectory() as directory:
            package = Path(directory)
            for host, arch, reason in [('linux', 'arm64', 'Expected'), ('mac', 'x64', 'Expected'),
                                       ('mac', 'arm64', 'inventory')]:
                info = dict(package_kind='bkpt-toolkit-local-v1', os=host, arch=arch, files={})
                (package / 'BUILD-INFO.json').write_text(json.dumps(info))
                with self.assertRaisesRegex(ValueError, reason):
                    hil.check_toolkit(package, 'arm64')

    def test_local_bundle_layout_and_failed_update(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(hil, 'check_toolkit'):
            target = Path(directory)
            bins = target / 'bins'
            bins.mkdir()
            (bins / 'bkpt-probe-host').touch()
            (target / 'cli').touch()
            editor = target / 'bkpt-analyzed-studio'
            editor.write_bytes(b'original')
            commands = []
            binaries = {Path('cli'): target / 'cli', Path(editor.name): editor}
            args = (build_app.ROOT, target, bins, '1.0.0', 'arm64', binaries)
            app = hil.stage(*args, commands.append)
            contents = app / 'Contents'
            self.assertEqual(commands[-1][:2], ['codesign', '--verify'])
            self.assertTrue((contents / 'MacOS/cli').is_file())
            self.assertTrue((contents / 'Resources/bins/bkpt-probe-host').is_file())
            plist = contents / 'Info.plist'
            info = plistlib.loads(plist.read_bytes())
            self.assertEqual(info['CFBundleExecutable'], 'zed')
            self.assertNotIn('CFBundleDocumentTypes', info)
            editor.write_bytes(b'new')
            def fail(command):
                if command[0] == 'codesign':
                    raise RuntimeError('signing failed')
            with self.assertRaisesRegex(RuntimeError, 'signing failed'):
                hil.stage(*args, fail)
            self.assertEqual((contents / 'MacOS/zed').read_bytes(), b'original')
            plist.write_bytes(plistlib.dumps({'CFBundleIdentifier': 'other'}))
            with self.assertRaisesRegex(ValueError, 'another app'):
                hil.stage(*args, commands.append)
