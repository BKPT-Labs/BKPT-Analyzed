# SPDX-License-Identifier: GPL-3.0-or-later
"""Build the local macOS Studio automation app. Never install or publish it."""
import json
from pathlib import Path
import platform
import plistlib
import shutil
import subprocess
import sys
import tempfile
import tomllib

from studio_sources import verify_inventory


IDENTIFIER = 'com.bkptlabs.StudioZed.HIL'
NAME = 'BKPT Analyzed HIL'


def check_toolkit(directory, arch):
    info = json.loads((directory / 'BUILD-INFO.json').read_bytes())
    if (info.get('package_kind'), info.get('os'), info.get('arch')) != (
            'bkpt-toolkit-local-v1', 'mac', arch):
        raise ValueError(f'Expected a mac-{arch} Toolkit package at {directory}')
    verify_inventory(directory, info)


def stage(root, debug, toolkit, version, arch, binaries, run):
    debug.mkdir(parents=True, exist_ok=True)
    destination = debug / (NAME + '.app')
    if destination.is_symlink():
        raise ValueError(f'Refusing to replace symlink {destination}')
    if destination.exists():
        with (destination / 'Contents/Info.plist').open('rb') as f:
            if plistlib.load(f).get('CFBundleIdentifier') != IDENTIFIER:
                raise ValueError(f'Refusing to replace another app at {destination}')
    with tempfile.TemporaryDirectory(dir=debug, prefix='hil-') as scratch:
        bundle = Path(scratch) / destination.name
        contents = bundle / 'Contents'
        mac = contents / 'MacOS'
        mac.mkdir(parents=True)
        for binary, name in [('bkpt-analyzed-studio', 'zed'), ('cli', 'cli')]:
            source = binaries[Path(binary)]
            run(['lipo', '-verify_arch', 'x86_64' if arch == 'x64' else arch, source])
            shutil.copy2(source, mac / name)
        bins = contents / 'Resources/bins'
        shutil.copytree(toolkit, bins, symlinks=True)
        check_toolkit(bins, arch)
        info = dict(CFBundleIdentifier=IDENTIFIER, CFBundleName=NAME, CFBundleDisplayName=NAME,
                    CFBundleExecutable='zed', CFBundlePackageType='APPL', CFBundleVersion=version,
                    CFBundleShortVersionString=version, NSHighResolutionCapable=True)
        # Do not register editor file associations for an automation-only app.
        for name in ('Permissions.plist', 'SupportedPlatforms.plist'):
            fragment = root / 'crates/zed/resources/info' / name
            body = fragment.read_text(encoding='utf-8')
            info.update(plistlib.loads(f'<plist version="1.0"><dict>{body}</dict></plist>'.encode()))
        (contents / 'Info.plist').write_bytes(plistlib.dumps(info))
        for item in (mac / 'cli', bundle):
            run(['codesign', '--force', '--sign', '-', item])
        run(['codesign', '--verify', '--strict', '--deep', bundle])
        previous = Path(scratch) / 'previous.app'
        if destination.exists():
            destination.rename(previous)
        try:
            bundle.rename(destination)
        except OSError:
            if previous.exists():
                previous.rename(destination)
            raise
    return destination


def build(root, env, package, explicit, cargo_arguments, cargo_binaries, run):
    arch = {'x86_64': 'x64', 'aarch64': 'arm64'}.get(platform.machine(), platform.machine())
    toolkit = root.parent / 'BKPT-Toolkit'
    if not explicit and (toolkit / 'tools/build.py').is_file():
        package = root / '.build/toolkit' / f'mac-{arch}'
        subprocess.run([sys.executable, 'tools/build.py', '--development-workspace', '--no-install',
                        '--skip-gdb', '--with-firmware', '--replace', '--out', package,
                        '--jobs', env.get('CARGO_BUILD_JOBS', '2')],
                       cwd=toolkit, env=env, check=True)
    check_toolkit(package, arch)
    version = tomllib.loads((root / 'crates/zed/Cargo.toml').read_text(encoding='utf-8'))['package']['version']
    revision = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, env=env, text=True).strip()
    # GPUI only records the control bounds used by HIL when debug assertions are enabled.
    env = dict(env, CARGO_PROFILE_DEV_DEBUG_ASSERTIONS='true', RELEASE_CHANNEL='dev',
               ZED_RELEASE_CHANNEL='dev', RELEASE_VERSION=version, ZED_COMMIT_SHA=revision,
               BKPT_LOCAL_CANDIDATE='1',
               ZED_UPDATE_EXPLANATION='Automatic updates are disabled. Install BKPT Studio updates manually.')
    env.setdefault('CARGO_PROFILE_DEV_DEBUG', '0')
    env.setdefault('CARGO_PROFILE_DEV_BUILD_OVERRIDE_DEBUG', '0')
    env.setdefault('CARGO_INCREMENTAL', '0')
    command = cargo_arguments(['build', '--own-variant', '--locked', '--features', 'zed/bkpt-automation,cli/no-bundled-uninstall',
                               '--message-format=json-render-diagnostics'])
    binaries, _ = cargo_binaries(command, root, env, ('bkpt-analyzed-studio', 'cli'))
    app = stage(root, Path(env['CARGO_TARGET_DIR']) / 'debug', package, version, arch, binaries,
                lambda command: run(command, env))
    print(f'Local automation build ready. HIL argument: --zed-app "{app}"')
