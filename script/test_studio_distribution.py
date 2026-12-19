# SPDX-License-Identifier: GPL-3.0-or-later
import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest
import zipfile
from unittest.mock import patch

import build_app
import studio_sources


class DistributionTests(unittest.TestCase):
    def test_group_notices_without_changing_program_paths_or_standalone_bytes(self):
        with tempfile.TemporaryDirectory() as temp:
            source = Path(temp) / 'package'
            (source / 'licenses').mkdir(parents=True)
            files = {}
            for name in ('bkpt', 'bkpt-fw', 'bkpt-system', 'bkpt-trace', 'bkpt-serve', 'bkpt-code',
                         'bkpt-license', 'bkpt-domain', 'bkpt-probe', 'bkpt-gdbserver', 'bkpt-capture',
                         'bkpt-riscv-server', 'bkpt-riscv-probe', 'bkpt-ntrace', 'LICENSE-DEPENDENCIES.html',
                         'LICENSE-ETM-NOTICE.txt', 'licenses/BKPT-TOOLS-EULA.txt', 'THIRD-PARTY.txt', 'README.md'):
                data = {'README.md': b'[notices](LICENSE-DEPENDENCIES.html) See THIRD-PARTY.txt',
                        'THIRD-PARTY.txt': b'licenses/BKPT-TOOLS-EULA.txt https://www.gnu.org/licenses/'}.get(name, name.encode())
                (source / name).write_bytes(data)
                files[name] = dict(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
            info = dict(os='linux', files=files)
            (source / 'BUILD-INFO.json').write_text(json.dumps(info))
            bins = Path(temp) / 'resources/bins'
            staged = studio_sources.stage_studio_tools(source, bins)
            studio_sources.verify_inventory(bins, staged)
            studio_sources.verify_inventory(source, info)
            for name in files:
                if name.startswith('bkpt'):
                    self.assertEqual((bins / name).read_bytes(), name.encode())
            self.assertFalse(list(bins.glob('LICENSE-*')))
            self.assertFalse((bins / 'THIRD-PARTY.txt').exists())
            self.assertEqual((bins / 'licenses/LICENSE-ETM-NOTICE.txt').read_bytes(), b'LICENSE-ETM-NOTICE.txt')
            self.assertIn('](licenses/LICENSE-DEPENDENCIES.html)', (bins / 'README.md').read_text())
            self.assertIn('See licenses/THIRD-PARTY.txt', (bins / 'README.md').read_text())
            self.assertEqual((bins / 'licenses/THIRD-PARTY.txt').read_text(),
                             './BKPT-TOOLS-EULA.txt https://www.gnu.org/licenses/')
            (source / 'bkpt').write_bytes(b'tampered')
            with self.assertRaises(ValueError):
                studio_sources.stage_studio_tools(source, Path(temp) / 'other')

    def test_mac_rejects_another_library_before_creating_supplement(self):
        with patch.dict('sys.modules', {'fcntl': unittest.mock.Mock()}):
            from script import package_bkpt_mac as mac
        with tempfile.TemporaryDirectory() as temp:
            directory = Path(temp)
            archive = directory / 'sources.zip'
            source = directory / 'libusb-1.0.28.tar.bz2'
            source.write_bytes(b'test')
            toolkit = directory / 'tools'
            (toolkit / 'licenses').mkdir(parents=True)
            (toolkit / 'licenses/libusb-LGPL-2.1.txt').write_bytes(b'license')
            (toolkit / 'libusb-1.0.0.dylib').touch()
            self.enterContext(patch.object(mac, 'run'))
            uuid = self.enterContext(patch.object(mac.subprocess, 'check_output'))
            with self.assertRaisesRegex(ValueError, 'changed source'):
                mac.usb_sources(toolkit, archive, source, directory)
            self.enterContext(patch.object(mac, 'USB_SHA', hashlib.sha256(b'test').hexdigest()))
            uuid.side_effect = [b'UUID: A (arm64) bundled', b'UUID: B (arm64) installed']
            with self.assertRaisesRegex(ValueError, 'differs'):
                mac.usb_sources(toolkit, archive, source, directory)
            self.assertFalse(archive.exists())
            uuid.side_effect = [b'UUID: A (arm64) bundled', b'UUID: A (arm64) installed']
            mac.usb_sources(toolkit, archive, source, directory)
            with zipfile.ZipFile(archive) as files:
                self.assertEqual(files.read('libusb/' + source.name), b'test')
                self.assertEqual(files.read('libusb/COPYING'), b'license')
                self.assertIn(b'--enable-shared', files.read('libusb/README.txt'))

    def test_mac_entry_point_offers_optional_tools_and_standalone_editor(self):
        with patch.object(build_app, 'HOST', 'mac'), patch('platform.machine', return_value='arm64'), \
                patch.dict('sys.modules', {'script.package_bkpt_mac': unittest.mock.Mock()}) as modules:
            package = modules['script.package_bkpt_mac'].package
            build_app.dist(['--stable'], {}, {})
            self.assertTrue(package.call_args.args[1].stable)
            self.assertEqual(package.call_args.args[-1].name, 'mac-arm64')
            build_app.dist(['--stable', '--editor-only'], {}, {})
            self.assertIsNone(package.call_args.args[-1])

    def test_mac_custom_toolkits_are_explicit(self):
        with patch.object(build_app, 'HOST', 'mac'), patch('platform.machine', return_value='arm64'), \
                patch.dict('sys.modules', {'script.package_bkpt_mac': unittest.mock.Mock()}) as modules:
            package = modules['script.package_bkpt_mac'].package
            for flags, config, env in [
                    (['--toolkit-package', 'custom'], {}, {}),
                    ([], {'toolkit_package': 'custom'}, {}),
                    ([], {}, {'BKPT_TOOLKIT_PACKAGE': 'custom'})]:
                build_app.dist(['--stable', *flags], config, env)
                self.assertEqual(package.call_args.args[-1].name, 'custom')
                self.assertTrue(package.call_args.args[1].toolkit_package)

    def test_version_is_independent_of_upstream(self):
        with patch.dict(os.environ, {'BKPT_STUDIO_VERSION': '0.1.2'}):
            self.assertEqual(studio_sources.studio_version(), '0.1.2')
            os.environ['BKPT_STUDIO_VERSION'] = '0.1.2/another'
            with self.assertRaises(ValueError):
                studio_sources.studio_version()
