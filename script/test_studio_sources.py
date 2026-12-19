#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Release selection with real local Git remotes, without using a network."""
from pathlib import Path
import hashlib
import json
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import studio_sources as policy


class EditorSources(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.repo = self.root / 'standalone'
        subprocess.run(['git', 'init', '-q', '-b', 'feature', self.repo], check=True)
        for name in ('Cargo.lock', 'build_app.py'):
            (self.repo / name).write_bytes(name.encode())
        policy.git(self.repo, 'add', '.')
        ReleaseWorkspace.commit(self.repo, 'source')
        self.revision = policy.git(self.repo, 'rev-parse', 'HEAD')

    def test_local_editor_uses_detached_commit_without_a_remote(self):
        policy.git(self.repo, 'checkout', '-q', '--detach')
        self.assertEqual(policy.editor_sources(self.repo)['sources'], {'studio_ref': {'sha': self.revision}})
        (self.repo / 'change').touch()
        with self.assertRaisesRegex(ValueError, 'Commit'):
            policy.editor_sources(self.repo)

    def test_windows_license_copy_must_contain_the_full_target(self):
        studio = self.root / 'BKPT-Analyzed-Studio'
        studio.mkdir()
        archive = self.root / 'source.tar.gz'
        license_copy = studio / 'crates/example/LICENSE-GPL'
        license_copy.parent.mkdir(parents=True)
        with tarfile.open(archive, 'w:gz', pax_headers={'comment': self.revision}) as source:
            for name in ('Cargo.lock', 'build_app.py', 'LICENSE-GPL'):
                (studio / name).write_bytes(name.encode())
                source.add(studio / name, arcname=f'{studio.name}/{name}')
            link = tarfile.TarInfo(f'{studio.name}/crates/example/LICENSE-GPL')
            link.type = tarfile.SYMTYPE
            link.linkname = '../../LICENSE-GPL'
            source.addfile(link)
        license_copy.write_bytes((studio / 'LICENSE-GPL').read_bytes())
        self.assertEqual(policy.editor_sources(studio, archive)['sources']['studio_ref']['sha'], self.revision)
        license_copy.write_text('../../LICENSE-GPL')
        with self.assertRaisesRegex(ValueError, 'symbolic links'):
            policy.editor_sources(studio, archive)

    def test_unpacked_source_needs_no_git_and_detects_drift(self):
        archive = self.root / 'source.tar.gz'
        policy.git(self.repo, 'archive', '--format=tar.gz', '--prefix=BKPT-Analyzed-Studio/',
                   f'--output={archive}', 'HEAD')
        with tarfile.open(archive) as source:
            source.extractall(self.root, filter='data')
        studio = self.root / 'BKPT-Analyzed-Studio'
        with patch.object(policy, 'git', side_effect=AssertionError('unexpected Git access')):
            with self.assertRaisesRegex(ValueError, '--source-archive'):
                policy.editor_sources(studio)
            expected = {'sha': self.revision, 'archive_sha256': hashlib.sha256(archive.read_bytes()).hexdigest()}
            self.assertEqual(policy.editor_sources(studio, archive)['sources']['studio_ref'], expected)
            (studio / 'assets').mkdir()
            (studio / 'assets/licenses.md').touch()
            self.assertEqual(policy.editor_sources(studio, archive)['sources']['studio_ref'], expected)
            extra = studio / 'assets/extra.svg'
            extra.touch()
            with self.assertRaisesRegex(ValueError, 'Unexpected file'):
                policy.editor_sources(studio, archive)
            extra.unlink()
            (studio / 'Cargo.lock').write_bytes(b'modified')
            with self.assertRaisesRegex(ValueError, 'differs'):
                policy.editor_sources(studio, archive)


class ReleaseWorkspace(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        self.remote = root / 'upstream'
        subprocess.run(['git', 'init', '-q', '-b', 'main', self.remote], check=True)
        self.commit(self.remote, 'original')
        for name in policy.REPOSITORIES.values():
            subprocess.run(['git', 'clone', '-q', self.remote, root / name], check=True)
        self.studio = root / 'BKPT-Analyzed'
        self.toolkit = root / 'BKPT-Toolkit'
        original_git = policy.git
        def fixture_git(repo, *args):
            if args == ('remote', 'get-url', 'origin'):
                return 'https://github.com/BKPT-Labs/' + repo.name + '.git'
            return original_git(repo, *args)
        mocked = patch.object(policy, 'git', side_effect=fixture_git)
        mocked.start()
        self.addCleanup(mocked.stop)

    @staticmethod
    def commit(repo, message):
        subprocess.run(['git', '-C', repo, '-c', 'user.name=test', '-c', 'user.email=test@localhost',
                        '-c', 'commit.gpgsign=false', 'commit', '-q', '--allow-empty', '-m', message], check=True)

    def test_clean_main_and_remote_advance(self):
        snapshot = policy.release_sources(self.studio)
        self.assertEqual(set(snapshot['sources']), set(policy.REPOSITORIES))
        self.assertEqual(snapshot['sources']['studio_ref']['repository'], 'BKPT-Labs/BKPT-Analyzed')
        self.commit(self.remote, 'upstream advanced')
        policy.verify_sources(self.studio, snapshot)
        with self.assertRaisesRegex(ValueError, 'differs'):
            policy.release_sources(self.studio)

    def test_compiled_views_refuse_files_from_private_companions(self):
        build = self.studio / 'source path with spaces'
        build.mkdir()
        deps = [str(build / 'BKPT-Studio-Zed/vendor/viewalyzer' / name / 'src/lib.rs').replace(' ', '\\ ')
                for name in policy.VIEW_CRATES]
        report = build / 'editor.d'
        report.write_text('editor: ' + ' '.join(deps))
        policy.verify_compiled_views(build / 'BKPT-Studio-Zed', report)
        for private in ('ViewAlyzer-RS/crates/va-view-session/src/lib.rs',
                        'ViewAlyzer-RS/crates/va-engine/src/lib.rs', 'BKPT-Toolkit/crates/private/lib.rs',
                        'BKPT-Studio-Zed/../ViewAlyzer-RS/crates/va-engine/src/lib.rs'):
            report.write_text('editor: ' + ' '.join([*deps, str(build / private).replace(' ', '\\ ')]))
            with self.assertRaisesRegex(ValueError, 'Unreviewed companion'):
                policy.verify_compiled_views(build / 'BKPT-Studio-Zed', report)
        report.write_text('editor: ' + ' '.join(deps[:-1]))
        with self.assertRaisesRegex(ValueError, 'lacks expected'):
            policy.verify_compiled_views(build / 'BKPT-Studio-Zed', report)

    def test_branch_detached_dirty_and_unpublished_commit_are_refused(self):
        for args in (('switch', '-c', 'feature'), ('checkout', '--detach')):
            policy.git(self.toolkit, *args)
            with self.assertRaisesRegex(ValueError, 'BKPT-Toolkit.*require main'):
                policy.release_sources(self.studio)
            policy.git(self.toolkit, 'switch', 'main')
        change = self.toolkit / 'local-change'
        change.touch()
        with self.assertRaisesRegex(ValueError, 'clean working tree'):
            policy.release_sources(self.studio)
        change.unlink()
        self.commit(self.toolkit, 'unpublished')
        with self.assertRaisesRegex(ValueError, 'differs'):
            policy.release_sources(self.studio)

    def test_rejects_a_fork_before_fetch(self):
        with patch.object(policy, 'git', return_value='git@github.com:someone/fork.git') as git:
            with self.assertRaisesRegex(ValueError, 'origin must refer'):
                policy.release_sources(self.studio)
            git.assert_called_once_with(self.studio, 'remote', 'get-url', 'origin')

    def toolkit_package(self, package, snapshot, host, arch):
        revision = snapshot['sources']['toolkit_ref']['sha']
        package.mkdir(parents=True)
        names = ['bkpt', 'bkpt-fw', 'bkpt-system', 'bkpt-trace', 'bkpt-serve', 'bkpt-code', 'bkpt-license', 'bkpt-domain',
                 'bkpt-probe', 'bkpt-gdbserver', 'bkpt-capture', 'bkpt-riscv-server', 'bkpt-riscv-probe', 'bkpt-ntrace']
        if host == 'win':
            names = [name + '.exe' for name in names] + ['libusb-1.0.dll']
        files = {}
        for name in names:
            data = name.encode()
            (package / name).write_bytes(data)
            files[name] = {'bytes': len(data), 'sha256': hashlib.sha256(data).hexdigest()}
        info = dict(package_kind='bkpt-toolkit-local-v1', os=host, arch=arch, files=files,
                    toolkit=dict(dirty=False, revision=revision), native=dict(revision=revision),
                    services=dict(revision=revision), service_versions={'bkpt-license': dict(revision=revision, dev_keys=False),
                                                                       'bkpt-domain': dict(revision=revision)})
        (package / 'BUILD-INFO.json').write_text(json.dumps(info))
        return info

    def test_reuse_requires_matching_sources_host_and_bytes(self):
        snapshot = policy.release_sources(self.studio)
        with (self.studio / '.git/info/exclude').open('a') as exclude:
            exclude.write('\n/.build/\n')
        package = self.studio / '.build/toolkit/linux-x64'
        info = self.toolkit_package(package, snapshot, 'linux', 'x64')
        with patch.object(policy.platform, 'system', return_value='Linux'), patch.object(policy.platform, 'machine', return_value='x86_64'):
            manifest = package / 'BUILD-INFO.json'
            self.assertEqual(policy.prepare_toolkit(self.studio, snapshot), package)
            for field, value in [('arch', 'arm64'), ('development_workspace', True), ('native', dict(revision='0' * 40))]:
                manifest.write_text(json.dumps(dict(info, **{field: value})))
                with self.assertRaisesRegex(ValueError, 'does not match'):
                    policy.prepare_toolkit(self.studio, snapshot, preferred=package, explicit=True)
            manifest.write_text(json.dumps(info))
            (package / 'bkpt-probe').write_bytes(b'tampered')
            with self.assertRaisesRegex(ValueError, 'inventory differs'):
                policy.prepare_toolkit(self.studio, snapshot)

    def test_releases_require_the_host_firmware_engine(self):
        snapshot = policy.release_sources(self.studio)
        cache = self.studio.parent / 'cache'
        hosts = [('Windows', 'AMD64', 'win', 'x64', 'bkpt-fw.exe'),
                 ('Darwin', 'arm64', 'mac', 'arm64', 'bkpt-fw'),
                 ('Linux', 'x86_64', 'linux', 'x64', 'bkpt-fw')]
        for system, cpu, host, arch, engine in hosts:
            package = cache / 'toolkit' / f'{host}-{arch}'
            info = self.toolkit_package(package, snapshot, host, arch)
            with self.subTest(host=host), patch.object(policy.platform, 'system', return_value=system), \
                    patch.object(policy.platform, 'machine', return_value=cpu):
                checked = []
                selected = policy.prepare_toolkit(self.studio, snapshot, build_cache=cache, check_signatures=checked.append)
                self.assertEqual(selected, package)
                self.assertEqual(checked, [package])
                (package / engine).unlink()
                del info['files'][engine]
                (package / 'BUILD-INFO.json').write_text(json.dumps(info))
                with self.assertRaisesRegex(ValueError, 'inventory differs'):
                    policy.verify_inventory(package, info)
                with self.assertRaisesRegex(ValueError, 'does not match'):
                    policy.prepare_toolkit(self.studio, snapshot, preferred=package, explicit=True)
                # A stale automatic cache is rebuilt. A builder returning it unchanged must fail.
                with patch.object(subprocess, 'run') as build:
                    with self.assertRaisesRegex(ValueError, 'inventory differs'):
                        policy.prepare_toolkit(self.studio, snapshot, build_cache=cache)
                    build.assert_called_once()
                    command = build.call_args.args[0]
                    self.assertIn('--with-firmware', command)
                    self.assertEqual(Path(command[command.index('--build-dir') + 1]), cache / 'toolkit-build')

    def test_selected_native_libraries_require_fresh_toolkit_staging(self):
        snapshot = policy.release_sources(self.studio)
        cache = self.studio.parent / 'cache'
        package = cache / 'toolkit/mac-arm64'
        self.toolkit_package(package, snapshot, 'mac', 'arm64')
        env = dict(PKG_CONFIG_PATH='/opt/homebrew/opt/libusb/lib/pkgconfig')
        with patch.object(policy.platform, 'system', return_value='Darwin'), \
                patch.object(policy.platform, 'machine', return_value='arm64'), \
                patch.object(subprocess, 'run', side_effect=subprocess.CalledProcessError(1, 'build')) as build:
            with self.assertRaises(subprocess.CalledProcessError):
                policy.prepare_toolkit(self.studio, snapshot, build_cache=cache, build_env=env)
            self.assertEqual(build.call_args.kwargs['env'], env)
            self.assertIn(str(package), build.call_args.args[0])

    def test_host_package_uses_one_output_path_and_preserves_snapshot(self):
        snapshot = policy.release_sources(self.studio)
        for system, cpu, folder in [('Windows', 'AMD64', 'win-x64'), ('Darwin', 'arm64', 'mac-arm64'),
                                    ('Linux', 'x86_64', 'linux-x64')]:
            signer = self.studio.parent / 'sign_windows.py' if system == 'Windows' else None
            command_error = subprocess.CalledProcessError(1, 'toolkit build')
            manifests = []
            def inspect(command, *, cwd, check):
                self.assertEqual(cwd, self.toolkit)
                self.assertTrue(check)
                self.assertIn('--checked-out-sources', command)
                self.assertIn('--with-firmware', command)
                self.assertIn('--no-install', command)
                if signer:
                    self.assertEqual(command[command.index('--windows-signer') + 1], str(signer))
                else:
                    self.assertNotIn('--windows-signer', command)
                self.assertEqual(Path(command[command.index('--out') + 1]), self.studio / '.build/toolkit' / folder)
                manifest = Path(command[command.index('--release-sources') + 1])
                self.assertEqual(json.loads(manifest.read_bytes()), snapshot)
                manifests.append(manifest)
                raise command_error
            with self.subTest(system=system), patch.object(policy.platform, 'system', return_value=system), \
                    patch.object(policy.platform, 'machine', return_value=cpu), patch.object(subprocess, 'run', side_effect=inspect):
                with self.assertRaises(subprocess.CalledProcessError):
                    policy.prepare_toolkit(self.studio, snapshot, signer=signer)
                self.assertFalse(manifests[0].exists())


if __name__ == '__main__':
    unittest.main()
