#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Build routing and provenance regressions, plus a Windows Inno Setup fixture."""

import importlib.util
from contextlib import redirect_stdout, redirect_stderr
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
import zipfile
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import build_app

spec = importlib.util.spec_from_file_location('packager', ROOT / 'script/package-bkpt-windows.py')
packager = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packager)


@unittest.skipUnless(sys.platform == 'win32', 'Windows installer test')
class WindowsSetupTests(unittest.TestCase):
    def test_optional_toolkit_requires_its_own_acceptance(self):
        try:
            compiler = build_app.find_inno({}, os.environ)
        except ValueError as error:
            self.skipTest(str(error))
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            payload = root / 'payload'
            terms = payload / 'resources/bins/licenses/BKPT-TOOLS-EULA.txt'
            terms.parent.mkdir(parents=True)
            terms.write_text('Fixture terms', encoding='utf-8-sig')
            (payload / 'editor.txt').write_text('Editor')
            (payload / 'COMPONENT-LICENSES.txt').write_text('Notices')
            manifest = root / 'TOOLKIT-SHA256SUMS'
            manifest.write_text(packager.toolkit_manifest(packager.inventory(payload / 'resources/bins')))
            source = (packager.RESOURCES / 'bkpt.iss').read_text(encoding='utf-8')
            # Use the shipping component, file and event logic without shortcuts,
            # registry, uninstall registration or the real application identity.
            fixture = root / 'fixture.iss'
            fixture.write_text('[Setup]\nAppName=Studio Packaging Fixture\nAppVersion=1\n'
                               'DefaultDirName={tmp}\\fixture\nPrivilegesRequired=lowest\n'
                               'OutputBaseFilename=fixture\nUninstallable=no\nUsePreviousAppDir=no\n'
                               'DisableProgramGroupPage=yes\n[Types]\n'
                               + source.split('[Types]', 1)[1].split('[Icons]', 1)[0]
                               + '[Code]\n' + source.split('[Code]', 1)[1], encoding='utf-8')
            subprocess.run([compiler, '/Q', f'/O{root}', f'/DPayload={payload}', '/DIncludeToolkit=1',
                            f'/DToolkitManifest={manifest}', fixture], check=True)
            for label, mode, version, success in [('editor', 'editor', '', True), ('no', 'full', '', False),
                                                  ('old', 'full', '0.9', False), ('yes', 'full', '1.0', True)]:
                dest = root / label
                command = [root / 'fixture.exe', '/VERYSILENT', '/SP-', '/NORESTART', '/SUPPRESSMSGBOXES',
                           f'/DIR={dest}', f'/TYPE={mode}']
                if version:
                    command.append(f'/AcceptToolkitEula={version}')
                result = subprocess.run(command, timeout=30)
                self.assertEqual(result.returncode == 0, success, label)
                self.assertEqual((dest / 'editor.txt').is_file(), success, label)
                self.assertEqual((dest / terms.relative_to(payload)).is_file(), label == 'yes', label)
            # Switching back to editor-only removes the managed Toolkit files.
            denied = subprocess.run([root / 'fixture.exe', '/VERYSILENT', '/SP-', '/NORESTART',
                                     '/SUPPRESSMSGBOXES', f'/DIR={root / "yes"}', '/TYPE=full'], timeout=30)
            self.assertNotEqual(denied.returncode, 0)
            self.assertTrue((root / 'yes' / terms.relative_to(payload)).exists())
            subprocess.run([root / 'fixture.exe', '/VERYSILENT', '/SP-', '/NORESTART', '/SUPPRESSMSGBOXES',
                            f'/DIR={root / "yes"}', '/TYPE=editor'], check=True, timeout=30)
            self.assertFalse((root / 'yes' / terms.relative_to(payload)).exists())
            self.assertTrue((root / 'yes/editor.txt').exists())


class CompanionSourceTests(unittest.TestCase):
    def test_credit_inventory_must_match_before_staging(self):
        editor = ('* Mozilla Public License 2.0 (2)\n#### Mozilla Public License 2.0\n\n'
                  '##### Used by:\n\n* [cssparser 0.37.0]( url )\n* [cssparser 0.38.0]( url )\n\n')
        domain = ('<li data-package="probe-rs@0.32.0"></li><h3 id="MPL-2.0">License</h3>\n'
                  '<ul><li data-package="serialport@4.9.0"></li></ul>')
        self.assertEqual(packager.mpl_dependencies(editor, domain),
                         [('cssparser', '0.37.0'), ('cssparser', '0.38.0'), ('serialport', '4.9.0')])
        with self.assertRaises(ValueError):
            packager.mpl_dependencies(editor.replace('(2)', '(3)'), domain)
        with self.assertRaises(ValueError):
            packager.mpl_dependencies(editor, domain.replace('0.32.0', '0.33.0'))
        # The probe host links an MPL crate of its own version. Its source ships too.
        host = '<h3 id="MPL-2.0">License</h3>\n<ul><li data-package="serialport@4.10.1"></li></ul>'
        self.assertIn(('serialport', '4.10.1'), packager.mpl_dependencies(editor, domain, host))


class ViewAlyzerInstallerTests(unittest.TestCase):
    def test_editor_zip_has_no_private_files_or_companion_inventory(self):
        root = self.setup.parent
        payload = root / 'payload'
        tools = payload / 'resources/bins'
        tools.mkdir(parents=True)
        (tools / 'bkpt.exe').write_bytes(b'toolkit')
        (payload / 'editor.exe').write_bytes(b'editor')
        info = {'files': packager.inventory(payload), 'toolkit': {'version': '1'},
                'optional_viewalyzer_setup': self.record}
        (payload / 'BUILD-INFO.json').write_text(json.dumps(info))
        packager.write_editor_zip(payload, root / 'editor.zip', info)
        with zipfile.ZipFile(root / 'editor.zip') as archive:
            self.assertEqual(set(archive.namelist()), {'editor.exe', 'BUILD-INFO.json'})
            editor = json.loads(archive.read('BUILD-INFO.json'))
            self.assertEqual(editor['files'], {'editor.exe': info['files']['editor.exe']})
            self.assertIsNone(editor['toolkit'])
            self.assertNotIn('optional_viewalyzer_setup', editor)
        self.assertIn('resources/bins/bkpt.exe', info['files'])

    def test_missing_or_mismatched_companion_terms_stop_before_execution(self):
        for record in [self.record, dict(self.record, eula_sha256='a' * 64)]:
            self.manifest.write_text(json.dumps(record))
            with self.assertRaisesRegex(ValueError, 'same license agreement'):
                packager.viewalyzer_setup(self.setup, True, terms_hash='b' * 64)

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.setup = root / 'ViewAlyzer-Setup-1.4.0.exe'
        self.setup.write_bytes(b'installer')
        self.cli = root / 'stage/viewalyzer-cli.exe'
        self.cli.parent.mkdir()
        self.cli.write_bytes(b'cli')
        self.manifest = root / 'work/studio-install.json'
        self.manifest.parent.mkdir()
        self.record = dict(version='1.4.0', protocol=4, sha256=packager.digest(self.setup),
                           cli_sha256=packager.digest(self.cli))
        self.manifest.write_text(json.dumps(self.record))

    def test_same_version_mixed_installer_or_cli_is_rejected_before_execution(self):
        for binary in [self.setup, self.cli]:
            original = binary.read_bytes()
            binary.write_bytes(b'other 1.4.0')
            with self.assertRaisesRegex(ValueError, 'same packaging run'):
                packager.viewalyzer_setup(self.setup, True)
            binary.write_bytes(original)
        self.manifest.unlink()
        with self.assertRaisesRegex(ValueError, 'Repackage'):
            packager.viewalyzer_setup(self.setup, False)

    def test_inspection_is_required_even_when_version_and_publisher_match(self):
        identity = b'{"app":"ViewAlyzer","core":"rust","version":"1.4.0","dev_keys":false}'
        with patch.object(packager, 'verify_signatures') as signatures, \
             patch.object(subprocess, 'check_output', return_value=identity), \
             patch.object(subprocess, 'run') as inspect:
            inspect.return_value = subprocess.CompletedProcess([], 1, 'no transport selected')
            with self.assertRaisesRegex(ValueError, 'recording inspection'):
                packager.viewalyzer_setup(self.setup, True)
            signatures.assert_any_call(self.setup.resolve(), bkpt_only=True)
            signatures.assert_any_call(self.cli.resolve(), bkpt_only=True)
            for version in (3, 4):
                answer = {'id': 1, 'result': {'Ok': {'kind': 'hello', 'version': version}}}
                inspect.return_value = subprocess.CompletedProcess([], 0, json.dumps(answer))
                if version == 3:
                    with self.assertRaisesRegex(ValueError, 'protocol'):
                        packager.viewalyzer_setup(self.setup, False)
                else:
                    self.assertEqual(packager.viewalyzer_setup(self.setup, False), self.record)
            self.assertEqual(inspect.call_args.args[0][1:], ['--headless', 'inspect'])
            self.assertEqual(json.loads(inspect.call_args.kwargs['input'])['command']['op'], 'hello')

    def test_offer_is_optional_and_excluded_from_editor_only(self):
        package = self.cli.parent
        (package / 'BUILD-INFO.json').write_text('{}')
        with patch.object(build_app, 'HOST', 'win'), \
             patch.object(build_app.platform, 'machine', return_value='AMD64'), \
             patch.object(build_app, 'find_inno', return_value='iscc'), patch.object(build_app, 'run') as run:
            args = ['--viewalyzer-installer', str(self.setup)]
            env = {'CARGO_TARGET_DIR': str(package.parent / 'target')}
            build_app.dist([*args, '--toolkit-package', str(package)], {}, env)
            command = run.call_args.args[0]
            self.assertEqual(command[command.index(args[0]) + 1], self.setup.resolve())
            with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                build_app.dist([*args, '--editor-only'], {}, env)


class RecipientNoticeTests(unittest.TestCase):
    def test_windows_credits_retain_non_cargo_notices(self):
        assets = ('themes/LICENSES', 'icons/LICENSES',
                  'fonts/ibm-plex-sans/license.txt', 'fonts/lilex/OFL.txt')

        def cargo_about(command, **kwargs):
            if command[-1] == '--version':
                return 'cargo-about 0.8.2'
            Path(command[-1]).write_text('Dependency credits', encoding='utf-8')

        with tempfile.TemporaryDirectory() as tmp, patch.object(packager, 'ROOT', Path(tmp)):
            resources = Path(tmp) / 'crates/zed/resources/windows'
            resources.mkdir(parents=True)
            notice = 'bkpt-component-licenses.txt'
            (resources / notice).write_bytes((packager.RESOURCES / notice).read_bytes())
            for name in assets:
                target = Path(tmp) / 'assets' / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes((ROOT / 'assets' / name).read_bytes())
            with patch.object(packager, 'RESOURCES', resources), patch.object(packager, 'run', side_effect=cargo_about):
                credits = packager.generate_notices(['cargo']).read_text(encoding='utf-8')
            self.assertIn((resources / notice).read_text(encoding='utf-8'), credits)

        self.assertIn('Dependency credits', credits)
        for name in assets:
            self.assertIn((ROOT / 'assets' / name).read_text(encoding='utf-8'), credits)
        for text in ('Longbridge', 'Lucide Icons and Contributors', 'Cole Bemis', 'The MIT License (MIT)'):
            self.assertIn(text, credits)
        wire = (ROOT / 'vendor/viewalyzer/va-view-data/src/wire.rs').read_text(encoding='utf-8')
        start = wire.index('// MIT License')
        grant = wire[start:wire.index('//!', start)]
        self.assertIn('Permission is hereby granted', grant)
        self.assertIn('\n'.join(line.removeprefix('//').lstrip() for line in grant.splitlines()), credits)


class BuildTests(unittest.TestCase):
    def test_stable_identity_requires_explicit_selection(self):
        with patch.dict(os.environ, {'BKPT_LOCAL_CANDIDATE': '1', 'BKPT_STABLE': '1'}, clear=True):
            for stable in (False, True):
                env = packager.release_environment(Path('target'), 'revision', '1.0.0',
                                                   Path('fxc.exe'), stable=stable)
                self.assertEqual('BKPT_LOCAL_CANDIDATE' in env, not stable)
                self.assertEqual('BKPT_STABLE' in env, stable)
                self.assertEqual(env['RELEASE_CHANNEL'], 'stable' if stable else 'dev')
                self.assertEqual(env['ZED_RELEASE_CHANNEL'], env['RELEASE_CHANNEL'])
                self.assertIn('disabled', env['ZED_UPDATE_EXPLANATION'])
                with self.assertRaisesRegex(ValueError, 'installation identity'):
                    packager.verify_build_stamp({'stable': not stable}, 'revision', 'release',
                                                Path('notices'), {}, stable=stable)

    def test_stable_install_is_independent_of_signature_and_optimization(self):
        with patch.object(build_app, 'HOST', 'win'), patch.object(build_app.platform, 'machine', return_value='AMD64'), \
                patch.object(build_app, 'find_inno', return_value='iscc'), patch.object(build_app, 'run') as run:
            for flags in ([], ['--stable'], ['--profile', 'release-fast', '--stable']):
                build_app.dist(['--editor-only', *flags], {}, {'CARGO_TARGET_DIR': 'target'})
                command = run.call_args.args[0]
                self.assertIn('--unsigned', command)
                self.assertEqual('--stable' in command, '--stable' in flags)

    def test_toolkit_removal_is_limited_to_package_files(self):
        files = {'bkpt.exe': {'sha256': 'a'*64}, 'licenses/ETM-NOTICE.txt': {'sha256': 'b'*64},
                 'BUILD-INFO.json': {'sha256': 'c'*64}}
        entries = packager.toolkit_manifest(files).splitlines()
        self.assertEqual(len(entries), 3)
        for name, digest in [('BUILD-INFO.json', 'c'), ('bkpt.exe', 'a'), (r'licenses\ETM-NOTICE.txt', 'b')]:
            self.assertIn(digest*64 + '  ' + name, entries)
        for name in ('../settings.json', '*', 'bad"file', r'..\file', '/absolute', '{userappdata}', 'x\ny',
                     'licenses/../x', 'unowned/file'):
            with self.subTest(name=name), self.assertRaises(ValueError):
                packager.toolkit_manifest({name: {'sha256': 'a'*64}})

    def test_signing_preparation_requires_full_release_sources(self):
        args = SimpleNamespace(unsigned=True, windows_signer=None, toolkit_dir=None, source_archive=None)
        with patch.dict(os.environ, BKPT_STUDIO_PREPARE_SIGNING='1'), patch.object(packager, 'release_sources') as release:
            self.assertIs(packager.package_sources(args), release.return_value)
            release.assert_called_once_with(packager.ROOT)
            args.source_archive = Path('source.tar.gz')
            with self.assertRaises(ValueError):
                packager.package_sources(args)

    def test_signing_preparation_does_not_create_an_unsigned_installer(self):
        argv = ['package-bkpt-windows.py', '--out', 'dist/win/current', '--target-dir', 'target',
                '--inno-compiler', 'ISCC.exe', '--stable', '--unsigned']
        with patch.dict(os.environ, BKPT_STUDIO_PREPARE_SIGNING='1'), patch.object(sys, 'argv', argv), \
                patch.object(sys, 'platform', 'win32'), patch.object(packager, 'release_sources') as release, \
                patch.object(packager, 'candidate_lock'), patch.object(packager, 'candidate_output') as output, \
                patch.object(packager, 'validate_directories'), patch.object(packager, 'assemble') as assemble:
            packager.main()
            output.assert_not_called()
            self.assertIsNone(assemble.call_args.args[1])
            self.assertIs(assemble.call_args.args[3], release.return_value)

    def test_only_unsigned_editor_packages_can_use_recipient_sources(self):
        archive = Path('download.tar.gz')
        with patch.object(packager, 'release_sources') as release, patch.object(packager, 'editor_sources') as editor:
            for signed in (True, False):
                for toolkit in (True, False):
                    args = SimpleNamespace(unsigned=not signed, windows_signer='sign.py' if signed else None,
                                           toolkit_dir=Path('tools') if toolkit else None, source_archive=None)
                    if signed or toolkit:
                        self.assertIs(packager.package_sources(args), release.return_value)
                        args.source_archive = archive
                        with self.assertRaisesRegex(ValueError, 'unsigned editor-only'):
                            packager.package_sources(args)
                    else:
                        args.source_archive = archive
                        self.assertIs(packager.package_sources(args), editor.return_value)
            editor.assert_called_once_with(packager.ROOT, archive)
            self.assertEqual(release.call_count, 3)

    def test_default_candidate_preserves_previous_on_failure_and_refuses_foreign_files(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(packager, 'ROOT', Path(tmp)):
            output = Path(tmp) / 'dist/win/current'
            for value in ('first', 'second'):
                with packager.candidate_output(output) as incoming:
                    (incoming / 'archive').write_text(value)
                    manifest = incoming / 'BUILD-INFO.json'
                    manifest.write_text(json.dumps({'kind': 'bkpt-studio-windows-local-candidate-v1'}))
                    files = [manifest, incoming / 'archive']
                    (incoming / 'SHA256SUMS').write_text(''.join(f'{packager.digest(p)}  {p.name}\n' for p in files))
                self.assertEqual((output / 'archive').read_text(), value)
                with self.assertRaises(RuntimeError), packager.candidate_output(output):
                    raise RuntimeError('simulated packaging failure')
                self.assertEqual(list(output.parent.iterdir()), [output])
            (output / 'keep').write_text('manual file')
            with self.assertRaisesRegex(ValueError, 'changed'), packager.candidate_output(output):
                self.fail('Unexpected replacement of a modified candidate')
            self.assertTrue((output / 'keep').exists())

    def test_killed_packager_recovers_its_partial_workspace(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(packager, 'ROOT', Path(tmp)):
            output = Path(tmp) / 'dist/win/current'
            script = """
import importlib.util, os, sys
from pathlib import Path
spec = importlib.util.spec_from_file_location('packager', sys.argv[1])
packager = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packager)
packager.ROOT = Path(sys.argv[2])
with packager.candidate_output(packager.ROOT / 'dist/win/current') as stage:
    (stage / 'unfinished').write_text('partial archive')
    os._exit(9)
"""
            result = subprocess.run([sys.executable, '-B', '-c', script, packager.__file__, tmp])
            self.assertEqual(result.returncode, 9)
            with self.assertRaises(RuntimeError), packager.candidate_output(output) as stage:
                self.assertEqual(list(stage.iterdir()), [])
                raise RuntimeError('stop after recovery')
            self.assertEqual(list(output.parent.iterdir()), [])

    @unittest.skipUnless(sys.platform == 'win32', 'Windows cmd.exe bootstrap')
    def test_vcvars_bootstrap_handles_spaces_without_a_developer_shell(self):
        with tempfile.TemporaryDirectory(prefix='bkpt vcvars ') as temporary:
            script = Path(temporary) / 'vcvars64.bat'
            script.write_text('@echo off\nset BKPT_VCVARS_TEST=works\n')
            env = {key.upper(): value for key, value in os.environ.items()}
            for key in ('VCTOOLSINSTALLDIR', 'INCLUDE', 'LIB'):
                env.pop(key, None)
            env['BKPT_VCVARS'] = str(script)
            self.assertEqual(build_app.windows_environment(env)['BKPT_VCVARS_TEST'], 'works')

    def test_default_build_targets_editor_and_cli_without_launch(self):
        command = build_app.cargo_arguments([])
        self.assertEqual(command[2], 'build')
        self.assertIn('bkpt-analyzed-studio', command)
        self.assertIn('cli', command)
        self.assertNotIn('--release', command)

    def test_shared_view_boundary_rejects_engine_and_redirected_dependencies(self):
        import shutil
        spec = importlib.util.spec_from_file_location('boundary', ROOT / 'script/check-bkpt-boundary.py')
        boundary = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(boundary)
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            for name in ('va-view-assets', 'va-view-data', 'va-presentation', 'va-view-session'):
                directory = root / name
                directory.mkdir(parents=True)
                shutil.copyfile(ROOT / 'vendor/viewalyzer' / name / 'Cargo.toml', directory / 'Cargo.toml')
            boundary.check_view_sources(root)
            (root / 'va-view-assets/assets.rs').write_bytes(b'// unexpected license\n')
            with self.assertRaisesRegex(ValueError, 'license header'):
                boundary.check_view_sources(root)
            (root / 'va-view-assets/assets.rs').write_bytes(b'// SPDX-License-Identifier: GPL-3.0-or-later\n')
            manifest = root / 'va-presentation/Cargo.toml'
            original = manifest.read_text(encoding='utf-8')
            for edited in (original.replace('[dependencies]', '[dependencies]\nva-engine = "1"'),
                           original.replace('../va-view-data', '../different-crate')):
                manifest.write_text(edited, encoding='utf-8')
                with self.assertRaises(ValueError):
                    boundary.check_view_sources(root)
        name = 'va-presentation'
        views = ROOT / 'vendor/viewalyzer'
        for replacement in ({'source': 'registry+https://example.invalid'}, {'path': str(ROOT / 'crates' / name)},
                            {'path': str(ROOT.parent / 'ViewAlyzer-RS/crates' / name)}):
            deps = [dict(name=name, **replacement), dict(name='va-view-session', path=str(views / 'va-view-session'))]
            metadata = {'workspace_root': str(ROOT), 'packages': [{'name': 'bkpt_host', 'dependencies': deps}]}
            with patch.object(sys, 'stdin', io.StringIO(json.dumps(metadata))), redirect_stderr(io.StringIO()):
                self.assertEqual(boundary.main(), 1)

    def test_every_command_builds_one_fixed_selection_unless_another_is_asked_for(self):
        refused = [['test', '-p', 'bkpt-debug-ui', '--lib'], ['test', '--package=bkpt_host'], ['test', '-pbkpt_host'],
                   ['test', '--workspace'], ['test', '--exclude', 'zed'], ['test', '-F', 'bkpt_host/automation,other'],
                   ['test', '--release'], ['test', '-r'], ['test', '--profile', 'release-fast'],
                   ['check'], ['check', '--workspace'], ['clippy'], ['bench'], ['doc'],
                   ['build', '--package=cli', '--release'], ['build', '--features', 'call-media'],
                   ['build', '--features=bkpt-automation,call-media'], ['build', '--all-features'],
                   ['build', '--target', 'x86_64-pc-windows-gnu'], ['build', '--config', 'profile.dev.opt-level=1'],
                   ['build', '-Zunstable-options'], ['build', '--all-targets'], ['run', '-p', 'cli'],
                   ['build', '-Fcall-media'], ['test', '-vr', '--lib'], ['perf-test'], ['c']]
        for args in refused:
            with self.assertRaisesRegex(ValueError, '(?s)another complete copy.*--own-variant', msg=args):
                build_app.cargo_arguments(args)
            own = build_app.cargo_arguments([args[0], '--own-variant', *args[1:]])
            self.assertEqual(own[-len(args) + 1:] if len(args) > 1 else [], args[1:], 'the selection asked for is passed as given')
            self.assertNotIn('--own-variant', own)
        for args in [['test', '-p', 'bkpt-debug-ui', '--lib'], ['check', '--workspace'],
                     ['build', '--package=cli', '--release']]:
            self.assertEqual(build_app.cargo_arguments([args[0], '--own-variant', *args[1:]])[2:], args)
        for first in ('--own-variant', '--offline'):
            with self.assertRaisesRegex(ValueError, 'Name the command first'):
                build_app.cargo_arguments([first, 'check'])
        self.assertEqual(build_app.cargo_arguments(['t', '--lib'])[2], 'test', 'a Cargo alias is the command it stands for')
        with self.assertRaises(ValueError):
            build_app.cargo_arguments(['c', '-p', 'bkpt_host'])
        self.assertIn('test name', self.refusal(['test', '-p', 'bkpt_host']))
        self.assertIn('build already selects the editor and CLI', self.refusal(['build', '-p', 'cli']))
        self.assertIn('python build_app.py build --locked', self.refusal(['check']))

        standard = build_app.cargo_arguments(['test', '--lib', '--test', 'cmake_driver', '--', '--own-variant', '-p'])
        cargo = standard[:standard.index('--')]
        packages = [cargo[index + 1] for index, value in enumerate(cargo) if value == '-p']
        self.assertEqual(packages, list(build_app.TEST_PACKAGES))
        self.assertEqual(standard[standard.index('--features') + 1], build_app.TEST_FEATURES)
        self.assertEqual(standard[-6:], ['--lib', '--test', 'cmake_driver', '--', '--own-variant', '-p'],
                         'targets pass through, and nothing after -- is Cargo\'s to read')
        self.assertEqual(build_app.cargo_arguments(['test'])[2:], standard[2:-6])
        named = ['test', '--features', build_app.TEST_FEATURES, '--lib']
        self.assertEqual(build_app.cargo_arguments(named).count('--features'), 1, 'naming the fixed features is the fixed selection')
        spelled = ['test', '--lib', *[part for package in build_app.TEST_PACKAGES for part in ('-p', package)]]
        self.assertEqual(build_app.cargo_arguments(spelled)[3:5], ['--features', build_app.TEST_FEATURES],
                         'the fixed packages spelled out still get the fixed features')
        kept = build_app.cargo_arguments(['build', '--own-variant', '--config', 'net.offline=true'])
        self.assertEqual(kept[3:6], ['-p', 'zed', '--bin'], 'an override that selects nothing keeps the editor and CLI')
        self.assertEqual(build_app.cargo_arguments(['test', '--test', '-r'])[-2:], ['--test', '-r'],
                         'the value of an argument is not read as an argument')

        for args in [['build'], ['build', '--locked', '--features', 'bkpt-automation'],
                     ['build', '--features=zed/bkpt-automation'], ['build', '--release'], ['build', '-r'],
                     ['build', '-j', '8', '--target-dir', '-pfoo'],
                     ['run', '--profile', 'release-fast', '--', '-p', 'project']]:
            command = build_app.cargo_arguments(args)
            self.assertEqual(command[3:6], ['-p', 'zed', '--bin'])
            self.assertEqual(command[-len(args) + 1:] if len(args) > 1 else [], args[1:])
        spelled = ['build', '--locked', '-p', 'zed', '--bin', 'bkpt-analyzed-studio', '-p', 'cli', '--bin', 'cli']
        self.assertEqual(build_app.cargo_arguments(spelled)[2:], ['build', '--features', 'bkpt-automation', *spelled[1:]],
                         'the default selection may be spelled out')
        self.assertIn('release-fast', build_app.cargo_arguments(['build', '--profile', 'release-fast']))
        self.assertEqual(build_app.cargo_arguments(['clean'])[2:], ['clean'])

    def test_a_debug_build_always_has_the_automation_hooks(self):
        def features(arguments):
            command = build_app.cargo_arguments(arguments)
            return [command[index + 1] for index, value in enumerate(command) if value == '--features']
        spelled = ['-p', 'zed', '--bin', 'bkpt-analyzed-studio', '-p', 'cli', '--bin', 'cli']
        for debug in ([], ['build'], ['build', '--locked'], ['build', '--profile', 'dev'], ['build', *spelled],
                      ['run', '--', '/project'], ['build', '--features', 'bkpt-automation']):
            self.assertEqual(features(debug), ['bkpt-automation'], debug)
        for optimized in (['build', '--release'], ['build', '-r'], ['build', '--profile', 'release-fast'],
                          ['run', '--profile=release-fast']):
            self.assertEqual(features(optimized), [], optimized)
        self.assertEqual(features(['build', '--release', '--features', 'bkpt-automation']), ['bkpt-automation'])
        self.assertEqual(features(['build', '--own-variant', '--features', 'call-media']), ['call-media'],
                         'a selection asked for by name is left as given')
        self.assertEqual(features(['check', '--own-variant']), [])
        self.assertEqual(build_app.cargo_arguments(['run', '--', '--features'])[-2:], ['--', '--features'])
        self.assertEqual(build_app.app_profile_directory(['build', '-r']), 'release')
        self.assertEqual(build_app.app_profile_directory(['build', '-vr']), 'release')
        self.assertEqual(build_app.app_profile_directory(['build', '-j8']), 'debug')

    def refusal(self, arguments):
        with self.assertRaises(ValueError) as refused:
            build_app.cargo_arguments(arguments)
        return str(refused.exception)

    def test_a_refused_command_stages_and_runs_nothing(self):
        with patch.object(build_app, 'local_config', return_value={}), \
                patch.object(build_app, 'build_environment', return_value={}), \
                patch.object(build_app, 'stage_toolkit') as toolkit, patch.object(build_app, 'stage_firmware') as firmware, \
                patch.object(build_app, 'run') as run:
            with self.assertRaises(ValueError):
                build_app.main(['check'])
            for called in (toolkit, firmware, run):
                called.assert_not_called()
            build_app.main(['test', '--lib'])
            toolkit.assert_called_once()
            firmware.assert_called_once()
            self.assertEqual(run.call_args.args[0][2], 'test')

    def test_failed_mac_build_names_missing_metal_toolchain(self):
        failure = build_app.subprocess.CalledProcessError(101, ['cargo'])
        for host, problem, expected in [('mac', 'Run: xcodebuild -downloadComponent MetalToolchain', ValueError),
                                        ('mac', None, build_app.subprocess.CalledProcessError),
                                        ('linux', 'unused', build_app.subprocess.CalledProcessError),
                                        ('win', 'unused', build_app.subprocess.CalledProcessError)]:
            with self.subTest(host=host, problem=problem), patch.object(build_app, 'HOST', host), \
                 patch.object(build_app, 'local_config', return_value={}), \
                 patch.object(build_app, 'build_environment', return_value={}), \
                 patch.object(build_app, 'run', side_effect=failure), \
                 patch.object(build_app, 'metal_toolchain_problem', return_value=problem) as check, \
                 self.assertRaises(expected) as result:
                build_app.main(['build'])
            self.assertEqual(check.called, host == 'mac')
            if problem and host == 'mac':
                self.assertIn('MetalToolchain', str(result.exception))

    def test_metal_check_reports_xcrun_failure_with_next_step(self):
        missing = build_app.subprocess.CompletedProcess([], 1, '', "error: cannot execute tool 'metal'")
        with patch.object(build_app.subprocess, 'run', return_value=missing):
            problem = build_app.metal_toolchain_problem({})
        self.assertIn('xcodebuild -downloadComponent MetalToolchain', problem)
        self.assertIn("cannot execute tool 'metal'", problem)
        with patch.object(build_app.subprocess, 'run', return_value=build_app.subprocess.CompletedProcess([], 0)):
            self.assertIsNone(build_app.metal_toolchain_problem({}))
        with patch.object(build_app.subprocess, 'run', side_effect=FileNotFoundError('xcrun')):
            self.assertIn('xcode-select', build_app.metal_toolchain_problem({}))

    def test_help_needs_no_compiler_on_any_host(self):
        for host in ('win', 'linux', 'mac'):
            for arguments in (['--help'], ['help'], ['help', 'build'], ['build', '--help'],
                              ['dist', '--help'], ['help', 'dist'], ['doctor', '--help'],
                              ['run', '-h'], ['test', '--help'], ['check', '--help']):
                with self.subTest(host=host, arguments=arguments), patch.object(build_app, 'HOST', host), \
                     patch.object(build_app, 'local_config', return_value={}), \
                     patch.object(build_app, 'build_environment', side_effect=AssertionError('Help required compiler')), \
                     redirect_stdout(io.StringIO()) as output, self.assertRaises(SystemExit) as result:
                    build_app.main(arguments)
                self.assertEqual(result.exception.code, 0)
                self.assertIn('usage:', output.getvalue())

    def test_help_shows_configured_outputs_and_complete_commands_on_each_host(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for host, suffix in [('win', '.exe'), ('linux', ''), ('mac', '')]:
                config = {'target_dir': 'local-cache', 'env': {'CARGO_TARGET_DIR': 'configured-cache'}}
                with self.subTest(host=host), patch.object(build_app, 'ROOT', root), \
                     patch.object(build_app, 'HOST', host), patch.object(build_app, 'local_config', return_value=config), \
                     patch.dict(os.environ, {'CARGO_TARGET_DIR': 'shell-cache'}, clear=True), \
                     patch.object(build_app, 'build_environment', side_effect=AssertionError('Help required compiler')), \
                     redirect_stdout(io.StringIO()) as output, self.assertRaises(SystemExit) as result:
                    build_app.main(['--help'])
                self.assertEqual(result.exception.code, 0)
                help_text = output.getvalue()
                for profile in ('debug', 'release-fast', 'release'):
                    self.assertIn(str(root / 'configured-cache' / profile / ('bkpt-analyzed-studio' + suffix)), help_text)
                self.assertIn(str(root / 'dist/win/current'), help_text)
                self.assertIn('python build_app.py build --profile release-fast', help_text)
                self.assertIn('"fast" refers to building it, not a faster app', help_text)
                self.assertNotIn('shell-cache', help_text)

    def test_help_remains_available_with_invalid_local_configuration(self):
        with patch.object(build_app, 'local_config', side_effect=ValueError('Invalid JSON')), \
             patch.object(build_app, 'build_environment', side_effect=AssertionError('Help required compiler')), \
             redirect_stdout(io.StringIO()) as output, self.assertRaises(SystemExit) as result:
            build_app.main(['--help'])
        self.assertEqual(result.exception.code, 0)
        self.assertIn('Local settings could not be read', output.getvalue())
        self.assertIn('python build_app.py build', output.getvalue())

    def test_application_help_after_separator_is_forwarded(self):
        with patch.object(build_app, 'local_config', return_value={}), \
             patch.object(build_app, 'build_environment', return_value={}), patch.object(build_app, 'run') as run:
            build_app.main(['run', '--', '--help'])
            self.assertEqual(run.call_args.args[0][-2:], ['--', '--help'])

    def test_toolkit_defaults_follow_repository_and_host_without_local_settings(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'Studio'
            for host, machine, suffix in [('win', 'AMD64', 'win-x64'), ('linux', 'x86_64', 'linux-x64'),
                                          ('linux', 'aarch64', 'linux-arm64'), ('mac', 'arm64', 'mac-arm64')]:
                with self.subTest(host=host, machine=machine), patch.object(build_app, 'ROOT', root), \
                     patch.object(build_app, 'HOST', host), patch.object(build_app.platform, 'machine', return_value=machine):
                    self.assertEqual(build_app.toolkit_package({}, {}), root.parent / 'BKPT-Toolkit/dist' / suffix)
                    staged = root / '.build/toolkit' / suffix
                    staged.mkdir(parents=True)
                    self.assertEqual(build_app.toolkit_package({}, {}), staged)

    def test_build_and_run_stage_the_toolkit_package_beside_the_app(self):
        with tempfile.TemporaryDirectory() as temporary:
            temporary = Path(temporary).resolve()
            suffix = '.exe' if build_app.HOST == 'win' else ''
            package, toolkit = temporary / 'package', temporary / 'BKPT-Toolkit'
            (package / 'licenses').mkdir(parents=True)
            (package / 'BUILD-INFO.json').write_text(json.dumps({'native': {'revision': 'pin-a'}}))
            (package / f'bkpt{suffix}').write_text('packaged')
            (package / f'bkpt-probe-host{suffix}').write_text('packaged host')
            (package / f'bkpt-capture{suffix}').write_text('native')
            (package / 'licenses' / 'notice.txt').write_text('notice')
            older = time.time() - 100
            os.utime(package / f'bkpt{suffix}', (older, older))
            release = toolkit / 'target' / build_app.HOST / 'release'
            release.mkdir(parents=True)
            revision = patch.object(build_app, 'toolkit_revision', return_value='pin-a')
            (release / f'bkpt{suffix}').write_text('source build')
            config, env = {'toolkit_package': str(package)}, {'CARGO_TARGET_DIR': str(temporary / 'target')}
            bins = temporary / 'target' / 'release-fast' / 'resources' / 'bins'
            stage = lambda *arguments: build_app.stage_toolkit(list(arguments), config, env)
            with revision as current, patch.object(build_app, 'ROOT', temporary / 'Studio'), redirect_stdout(io.StringIO()):
                stage('build', '--profile', 'release-fast')
                # A newer source build with the same Toolkit revision replaces the
                # package's Toolkit; native helpers and notices come from the package.
                self.assertEqual((bins / f'bkpt{suffix}').read_text(), 'source build')
                self.assertEqual((bins / f'bkpt-capture{suffix}').read_text(), 'native')
                self.assertTrue((bins / 'licenses' / 'notice.txt').is_file())
                (bins / 'stale.txt').write_text('left over')
                current.return_value = 'pin-b'
                stage('run', '--profile=release-fast')
                self.assertEqual((bins / f'bkpt{suffix}').read_text(), 'packaged')
                self.assertFalse((bins / 'stale.txt').exists())
                for arguments in (['test', '-p', 'bkpt-debug-ui'], ['check'], ['build', '-p', 'zed']):
                    stage(*arguments)
                self.assertFalse((temporary / 'target' / 'debug').exists())
                build_app.stage_toolkit(['build'], config, {})

    def test_explicit_toolkit_directory_is_never_rebuilt(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            toolkit = root / 'BKPT-Toolkit'
            toolkit.mkdir()
            (toolkit / 'Cargo.toml').touch()
            (toolkit / 'sentinel').write_text('owned by user')
            with patch.object(build_app, 'ROOT', root / 'Studio'), patch.object(build_app.subprocess, 'run') as run:
                with self.assertRaisesRegex(ValueError, 'Invalid Toolkit package'):
                    build_app.stage_toolkit(['build'], {'toolkit_package': str(toolkit)},
                                            {'CARGO_TARGET_DIR': str(root / 'target')})
                run.assert_not_called()
                self.assertEqual((toolkit / 'sentinel').read_text(), 'owned by user')

    def test_auto_toolkit_refreshes_after_native_edits_and_after_reverting_them(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            package, toolkit = root / 'package', root / 'BKPT-Toolkit'
            toolkit.mkdir()
            (toolkit / 'Cargo.toml').touch()
            package.mkdir()
            (package / ('bkpt-probe-host.exe' if build_app.HOST == 'win' else 'bkpt-probe-host')).touch()
            info = {'native': {'revision': 'abc'}, 'toolkit': {'dirty': False}}
            manifest = package / 'BUILD-INFO.json'
            manifest.write_text(json.dumps(info))
            builds = []
            dirty = False

            def invoke(command, **kwargs):
                if command[0] == 'git':
                    self.assertIn('native', command)
                    return SimpleNamespace(returncode=int(dirty))
                self.assertIn('--development-workspace', command)
                self.assertEqual(Path(command[command.index('--out') + 1]), package)
                builds.append(dirty)
                info['toolkit']['dirty'] = dirty
                manifest.write_text(json.dumps(info))

            with patch.object(build_app, 'ROOT', root / 'Studio'), patch.object(build_app, 'toolkit_package', return_value=package), \
                 patch.object(build_app, 'toolkit_revision', return_value='abc'), patch.object(build_app, 'development_binaries', return_value={}), \
                 patch.object(build_app.subprocess, 'run', side_effect=invoke), redirect_stdout(io.StringIO()):
                for dirty in (False, True, False, False):
                    build_app.stage_toolkit(['build'], {}, {'CARGO_TARGET_DIR': str(root / 'target')})
            self.assertEqual(builds, [True, False])

    def test_firmware_bundle_is_staged_whole_and_only_when_named(self):
        import hashlib
        with tempfile.TemporaryDirectory() as temporary:
            temporary = Path(temporary).resolve()
            tool = 'bin/bkpt-fw.exe' if build_app.HOST == 'win' else 'bin/bkpt-fw'
            contents = {tool: b'tool', 'routes.json': b'{}', 'catalogs/pack.sqlite': b'catalog'}
            bundle = temporary / 'bundle'
            for relative, data in contents.items():
                (bundle / relative).parent.mkdir(parents=True, exist_ok=True)
                (bundle / relative).write_bytes(data)
            (bundle / 'bundle.json').write_text(json.dumps({'schema': 1, 'id': 'test', 'files': [
                {'path': relative, 'sha256': hashlib.sha256(data).hexdigest(), 'bytes': len(data)}
                for relative, data in contents.items()]}))
            env = {'CARGO_TARGET_DIR': str(temporary / 'target')}
            staged = temporary / 'target' / 'debug' / 'resources' / 'firmware'
            output = io.StringIO()
            with patch.object(build_app, 'ROOT', temporary / 'Studio'), redirect_stdout(output):
                # No bundle named: nothing is created, exactly as before bundles existed.
                build_app.stage_firmware(['build'], {}, env)
                self.assertFalse(staged.exists())
                config = {'firmware_bundle': str(bundle)}
                build_app.stage_firmware(['test', '-p', 'bkpt_host'], config, env)
                self.assertFalse(staged.exists())
                build_app.stage_firmware(['build'], config, env)
                self.assertEqual((staged / 'catalogs' / 'pack.sqlite').read_bytes(), b'catalog')
                build_app.stage_firmware(['build'], config, env)
                self.assertIn('already staged', output.getvalue())
                # A damaged staged copy is replaced even though its manifest matches.
                (staged / 'catalogs' / 'pack.sqlite').write_bytes(b'damaged')
                (staged / 'extra.txt').write_text('left over')
                build_app.stage_firmware(['build'], config, env)
                self.assertEqual((staged / 'catalogs' / 'pack.sqlite').read_bytes(), b'catalog')
                self.assertFalse((staged / 'extra.txt').exists())
                # A bundle that fails its own inventory never replaces a good staged one.
                (bundle / 'catalogs' / 'pack.sqlite').write_bytes(b'changed at the source')
                build_app.stage_firmware(['build'], config, env)
                self.assertIn('was not staged', output.getvalue())
                self.assertEqual((staged / 'catalogs' / 'pack.sqlite').read_bytes(), b'catalog')

    def test_toolkit_overrides_keep_precedence_and_relative_path_semantics(self):
        # Resolved: macOS temp dirs live behind the /var -> /private/var symlink.
        with tempfile.TemporaryDirectory() as temporary, patch.object(build_app, 'ROOT', Path(temporary).resolve()):
            temporary = Path(temporary).resolve()
            config, env = {'toolkit_package': 'local-package'}, {'BKPT_TOOLKIT_PACKAGE': 'env-package'}
            self.assertEqual(build_app.toolkit_package(config, env), Path(temporary) / 'local-package')
            self.assertEqual(build_app.toolkit_package({}, env), Path(temporary) / 'env-package')
            self.assertEqual(build_app.toolkit_package(config, env, 'cli-package'), Path('cli-package').resolve())
            self.assertEqual(build_app.toolkit_package({}, {}, '~/my-toolkit'), Path.home() / 'my-toolkit')

    def test_dist_missing_default_reports_resolved_location_before_compiling(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(build_app, 'ROOT', Path(temporary)), \
             patch.object(build_app, 'HOST', 'win'), patch.object(build_app.platform, 'machine', return_value='AMD64'), \
             patch.object(build_app, 'run') as run, redirect_stderr(io.StringIO()) as output:
            with self.assertRaises(SystemExit) as result:
                build_app.dist([], {}, {})
            self.assertEqual(result.exception.code, 2)
            self.assertIn('BKPT-Toolkit', output.getvalue())
            self.assertIn('win-x64', output.getvalue())
            run.assert_not_called()

    def test_dist_forwards_profile_and_signer_without_installing(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            (directory / 'toolkit').mkdir()
            (directory / 'toolkit/BUILD-INFO.json').write_text('{}')
            with patch.object(build_app, 'HOST', 'win'), patch.object(build_app.platform, 'machine', return_value='AMD64'), \
                 patch.object(build_app, 'find_inno', return_value=directory / 'iscc.exe'), patch.object(build_app, 'run') as run:
                build_app.dist(['--profile', 'release-fast', '--toolkit-package', str(directory / 'toolkit'),
                                '--windows-signer', str(directory / 'sign.py')], {}, {'CARGO_TARGET_DIR': str(directory / 'target')})
                command = [str(part) for part in run.call_args.args[0]]
                self.assertIn('release-fast', command)
                self.assertIn('--windows-signer', command)
                self.assertNotIn('--unsigned', command)
                self.assertNotIn('--skip-build', command)
                self.assertEqual(Path(command[1]).name, 'package-bkpt-windows.py')

    def test_dist_automatically_uses_staged_toolkit_or_explicitly_omits_it(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            package = root / '.build/toolkit/win-x64'
            package.mkdir(parents=True)
            (package / 'BUILD-INFO.json').write_text('{}')
            with patch.object(build_app, 'ROOT', root), patch.object(build_app, 'HOST', 'win'), \
                 patch.object(build_app.platform, 'machine', return_value='AMD64'), \
                 patch.object(build_app, 'find_inno', return_value=root / 'iscc.exe'), patch.object(build_app, 'run') as run:
                for arguments in ([], ['--editor-only']):
                    build_app.dist(arguments, {}, {'CARGO_TARGET_DIR': str(root / 'target')})
                    command = run.call_args.args[0]
                    self.assertEqual('--toolkit-dir' in command, not arguments)
                    if not arguments:
                        self.assertEqual(command[command.index('--toolkit-dir') + 1], package)
                    self.assertIn('--unsigned', command)

    def test_build_outputs_cannot_overlap_source_or_each_other(self):
        root = packager.ROOT
        packager.validate_directories(root / 'dist/win/run', root / 'target/win')
        for output, target in [(root, root / 'target'), (root / 'crates/output', root / 'target'),
                               (root / 'dist', root / 'dist/target'), (root.parent, root / 'target')]:
            with self.assertRaises(ValueError):
                packager.validate_directories(output, target)

    def test_reuse_rejects_changed_source_profile_notices_or_binary(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            notices, binary = directory / 'notices', directory / 'app.exe'
            notices.write_bytes(b'licenses')
            binary.write_bytes(b'app')
            stamp = {'revision': 'commit', 'profile': 'release', 'debug_assertions': False,
                     'licenses_sha256': packager.digest(notices), 'binaries': {'app.exe': packager.digest(binary)}}
            def verify(value):
                packager.verify_build_stamp(value, 'commit', 'release', notices, {'app.exe': binary})
            verify(stamp)
            for key, value in [('revision', 'old'), ('profile', 'release-fast'), ('debug_assertions', True),
                               ('licenses_sha256', 'stale'), ('binaries', {})]:
                with self.subTest(key=key), self.assertRaises(ValueError):
                    verify(dict(stamp, **{key: value}))
            binary.write_bytes(b'changed')
            with self.assertRaises(ValueError):
                verify(stamp)

    def test_packaging_rejects_environment_compiler_flag_overrides(self):
        with patch.dict(os.environ, {'RUSTFLAGS': '-C debug-assertions=yes'}, clear=True):
            with self.assertRaises(ValueError):
                packager.release_environment(Path('target'), 'revision', '1.0.0', Path('fxc.exe'))


if __name__ == '__main__':
    unittest.main()
