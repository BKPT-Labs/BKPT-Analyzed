# SPDX-License-Identifier: GPL-3.0-or-later
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import build_app

if sys.platform.startswith('linux'):
    from script import package_bkpt_linux as linux


@unittest.skipUnless(sys.platform.startswith('linux'), 'Linux AppImage launcher')
class LinuxPackagingTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='studio package ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(os.environ, PATH=f'{self.root}:/usr/bin:/bin', DISPLAY=':invalid',
                        XDG_CONFIG_HOME=str(self.root / 'config'), TEST_ROOT=str(self.root))
        for key in ('WAYLAND_DISPLAY', 'APPDIR', 'APPIMAGE', 'ARGV0', 'SUDO_UID'):
            self.env.pop(key, None)

    def executable(self, name, script):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text('#!/bin/sh\nset -eu\n' + script + '\n')
        path.chmod(0o755)

    def test_desktop_entry_tracks_the_appimage_and_window_id(self):
        data = self.root / 'user data'
        image = self.root / 'Studio 100% "$HOME" 脚本.AppImage'
        self.executable(image.name, 'exit 0')
        system = self.root / 'system'
        env = dict(self.env, XDG_DATA_HOME=str(data), XDG_DATA_DIRS=str(system), APPIMAGE=str(image))
        source = linux.SCRIPT.parent
        for stable, app_id in ((False, 'com.bkptlabs.StudioZed.Candidate'),
                               (True, 'com.bkptlabs.AnalyzedStudio')):
            with self.subTest(stable=stable):
                app = self.root / app_id
                self.executable(f'{app_id}/usr/bin/bkpt-studio', 'echo "editor $1"')
                launch = app / 'AppRun'
                shutil.copyfile(linux.SCRIPT / 'bkpt-AppRun', launch)
                launch.chmod(0o755)
                linux.desktop_files(source, app, stable)

                def run(*args):
                    return subprocess.check_output([launch, *args], env=env, text=True).strip()

                desktop = data / 'applications' / f'{app_id}.desktop'
                icon = data / 'icons/hicolor/512x512/apps' / f'{app_id}.png'
                self.assertEqual(run('--version'), 'editor --version')
                self.assertEqual(run('--completions', 'bash'), 'editor --completions')
                env['DISPLAY'] = ''
                self.assertEqual(run('headless'), 'editor headless')
                env['DISPLAY'] = self.env['DISPLAY']
                self.assertFalse(desktop.exists())
                other = system / 'applications' / desktop.name
                other.parent.mkdir(parents=True, exist_ok=True)
                other.write_text('system install')
                self.assertEqual(run('system'), 'editor system')
                self.assertFalse(desktop.exists())
                self.assertFalse(icon.exists())
                other.unlink()
                env['APPDIR'] = str(app)
                self.assertEqual(run('a path'), 'editor a path')
                entry = desktop.read_text()
                self.assertIn(f'StartupWMClass={app_id}\n', entry)
                self.assertIn(f'Icon={app_id}\n', entry)
                self.assertIn(r'100%% \\"\\$HOME\\" 脚本.AppImage" %F', entry)
                self.assertEqual(icon.read_bytes(), (source / 'crates/zed/resources/bkpt-app-icon.png').read_bytes())
                if shutil.which('desktop-file-validate'):
                    subprocess.run(['desktop-file-validate', desktop], check=True)
                if shutil.which('gio'):
                    subprocess.run(['gio', 'launch', desktop], check=True, env=env)
                unchanged = [path.stat().st_mtime_ns for path in (desktop, icon)]
                run('again')
                self.assertEqual([path.stat().st_mtime_ns for path in (desktop, icon)], unchanged)
                self.executable('updated.AppImage', 'exit 1')
                env['APPIMAGE'] = str(self.root / 'updated.AppImage')
                run('updated')
                self.assertIn(f'Exec="{env["APPIMAGE"]}" %F', desktop.read_text())
                env['APPIMAGE'] = str(image)
                desktop.write_text('independent launcher')
                self.assertEqual(run('independent'), 'editor independent')
                self.assertEqual(desktop.read_text(), 'independent launcher')
                del env['APPDIR']

    def test_linux_dist_dispatch_and_editor_isolation(self):
        with patch.dict(os.environ), patch.object(build_app, 'ROOT', self.root), \
             patch.object(build_app.platform, 'machine', return_value='x86_64'), patch.object(linux, 'package') as package:
            os.environ.pop('CARGO_TARGET_DIR', None)
            (self.root / 'build.local.win.json').write_text('do not load')
            (self.root / 'build.local.linux.json').write_text('{"target_dir":"linux cache"}')
            build_app.main(['dist', '--editor-only'])
            root, args, env, tools, *_ = package.call_args.args
            self.assertTrue(args.editor_only)
            self.assertEqual(env['CARGO_TARGET_DIR'], str(root / 'linux cache'))
            self.assertIsNone(tools)
            with self.assertRaises(SystemExit):
                build_app.main(['dist', '--windows-signer', 'sign.py'])

    def test_private_tools_require_explicit_consent(self):
        launch = self.root / 'AppRun'
        shutil.copyfile(linux.SCRIPT / 'bkpt-AppRun', launch)
        launch.chmod(0o755)
        self.executable('usr/bin/bkpt-studio', 'echo "editor $1"')
        self.executable('toolkit/bin/bkpt-studio', 'echo "full $1"')
        self.executable('zenity', '''echo "$1" >> "$TEST_ROOT/prompts"
[ "$1" = --text-info ] && [ "$CHOICE" = yes ]''')
        terms = self.root / 'toolkit/libexec/resources/licenses/BKPT-TOOLS-EULA.txt'
        terms.parent.mkdir(parents=True)
        def open_app(choice, *args):
            return subprocess.check_output([launch, *args, 'a path'], text=True,
                                           env=dict(self.env, CHOICE=choice)).strip()
        self.assertEqual(open_app('yes'), 'editor a path')
        terms.write_text('First agreement')
        self.assertEqual(open_app('no'), 'editor a path')
        self.assertEqual(open_app('yes'), 'editor a path')
        self.assertEqual((self.root / 'prompts').read_text().splitlines(), ['--text-info'])
        self.assertEqual(open_app('yes', '--bkpt-setup'), 'full a path')
        self.assertEqual(open_app('no'), 'full a path')
        terms.write_text('Revised agreement')
        self.assertEqual(open_app('no'), 'editor a path')

    def test_viewalyzer_is_an_independent_install(self):
        for name, dest in [('bkpt-AppRun', 'AppRun'), ('bkpt-setup-viewalyzer', 'setup-viewalyzer')]:
            shutil.copyfile(linux.SCRIPT / name, self.root / dest)
            (self.root / dest).chmod(0o755)
        data = self.root / 'user data'
        self.env['XDG_DATA_HOME'] = str(data)
        self.executable('usr/bin/bkpt-studio', 'echo editor')
        self.executable('toolkit/bin/bkpt-studio', 'echo toolkit')
        self.executable('viewalyzer/viewalyzer', 'echo "gui $1"')
        self.executable('viewalyzer/viewalyzer-cli', 'echo cli')
        release = self.root / 'viewalyzer/release-id'
        release.write_text('aaaa')
        (self.root / 'viewalyzer/release-version').write_text('1.4.0')
        self.executable('zenity', '''case "$*" in
            *"Optional ViewAlyzer"*) echo VA >> "$TEST_ROOT/prompts"; test "$VA" = yes ;;
            *"Optional BKPT Toolkit"*) echo TK >> "$TEST_ROOT/prompts"; test "$TK" = yes ;;
            *) exit 1 ;;
        esac''')
        for directory in ('toolkit/libexec/resources/licenses', 'viewalyzer/Legal/licenses'):
            (self.root / directory).mkdir(parents=True)
            (self.root / directory / 'BKPT-TOOLS-EULA.txt').write_text('Fixture agreement')
        def launch(va, tk, *args):
            return subprocess.check_output([self.root / 'AppRun', *args], text=True,
                                           env=dict(self.env, VA=va, TK=tk)).strip()
        current = data / 'bkpt/viewalyzer/inspection-4'
        self.assertEqual(launch('no', 'yes'), 'toolkit')
        self.assertFalse(current.exists())
        self.assertEqual(launch('yes', 'no'), 'toolkit')
        self.assertEqual((self.root / 'prompts').read_text().splitlines(), ['VA', 'TK'])
        self.assertEqual(launch('yes', 'no', '--bkpt-setup'), 'editor')
        self.assertTrue(current.is_symlink())
        self.assertEqual((current / 'accepted-terms.txt').read_text(), 'Fixture agreement')
        self.assertEqual(subprocess.check_output([current / 'viewalyzer-cli'], text=True), 'cli\n')
        self.assertEqual(launch('no', 'no', '--bkpt-viewalyzer', 'a path'), 'gui a path')
        self.assertEqual(launch('no', 'no'), 'editor')
        self.assertEqual((self.root / 'prompts').read_text().splitlines(), ['VA', 'TK'] * 2)
        previous = current.resolve()
        launch('yes', 'no', '--bkpt-setup-viewalyzer')
        self.assertEqual(current.resolve(), previous)
        release.write_text('bbbb')
        self.assertEqual(launch('no', 'no'), 'editor')
        self.assertEqual(launch('yes', 'no'), 'editor')
        self.assertEqual(current.resolve(), previous)
        launch('yes', 'no', '--bkpt-setup-viewalyzer')
        self.assertNotEqual(current.resolve(), previous)
        previous = current.resolve()
        release.write_text('cccc')
        (self.root / 'viewalyzer/viewalyzer-cli').unlink()
        with self.assertRaises(subprocess.CalledProcessError):
            launch('yes', 'no', '--bkpt-setup-viewalyzer')
        self.assertEqual(current.resolve(), previous)

        current.unlink()
        current.symlink_to('/independent/install')
        self.assertEqual(launch('yes', 'no'), 'editor')
        self.assertEqual(os.readlink(current), '/independent/install')

    def test_editor_excludes_viewalyzer_even_with_a_configured_stage(self):
        with patch.object(linux, 'package') as package, patch.object(build_app, 'ROOT', self.root):
            env = {'BKPT_VIEWALYZER_PACKAGE': str(self.root)}
            with self.assertRaises(SystemExit):
                build_app.dist(['--editor-only', '--viewalyzer-package', str(self.root)], {}, env)
            package.assert_not_called()
            build_app.dist(['--viewalyzer-package', str(self.root)], {}, env)
            self.assertEqual(package.call_args.args[1].viewalyzer_package, self.root)

    def test_usb_setup_requires_confirmation_and_never_replaces_a_rule(self):
        self.executable('zenity', '''case "$1" in
        --entry) echo "$PAIR" ;;
        --question) [ "$CONFIRM" = yes ] ;;
        esac''')
        self.executable('pkexec', 'printf "%s\\n" "$5" > "$TEST_ROOT/name"\nprintf "%s\\n" "$6" > "$TEST_ROOT/rule"')
        def setup(pair, confirm, check=True):
            return subprocess.run(['sh', linux.SCRIPT / 'bkpt-setup-usb'], check=check,
                                  env=dict(self.env, PAIR=pair, CONFIRM=confirm))
        self.assertNotEqual(setup('invalid', 'yes', False).returncode, 0)
        setup('ABCD:1234', 'no')
        self.assertFalse((self.root / 'rule').exists())
        setup('ABCD:1234', 'yes')
        self.assertEqual((self.root / 'name').read_text().strip(), '70-bkpt-abcd-1234.rules')
        content = (self.root / 'rule').read_text()
        self.assertEqual(content.count('TAG+="uaccess"'), 2)
        self.assertNotIn('MODE=', content)
        rule = self.root / '70-bkpt-abcd-1234.rules'
        rule.write_text(content)
        if shutil.which('udevadm') and 'verify' in subprocess.check_output(['udevadm', '--help'], text=True):
            subprocess.run(['udevadm', 'verify', rule], check=True)

    def test_candidate_replacement_refuses_unknown_or_modified_files(self):
        path = self.root / 'current'
        path.mkdir()
        (path / 'BUILD-INFO.json').write_text(json.dumps({'package_kind': 'bkpt-linux-appimage-v1'}))
        (path / 'SHA256SUMS').write_text(linux.checksums(path))
        linux.check_output(path)
        (path / 'keep.txt').write_text('user file')
        with self.assertRaises(ValueError):
            linux.check_output(path)
