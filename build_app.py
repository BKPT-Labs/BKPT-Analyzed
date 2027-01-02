#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Build BKPT-Analyzed-Studio. Run --help for this machine's output paths.

python build_app.py build
    Debug app for development; includes BKPT Perf controls. Executables only.
python build_app.py build --profile release-fast
    Optimized app that takes less time to build by skipping some final
    optimization. "fast" means build time, not a faster app. Perf controls off.
python build_app.py build --release
    Full release optimization; takes longer to build. Perf controls off.
    Still executables only: --release does not make an installer or sign them.
python build_app.py dist
    Linux AppImage or Windows installer + portable ZIP, full release optimization.
python build_app.py build --locked -p zed --bin bkpt-analyzed-studio -p cli --bin cli
    Build the editor and CLI without staging external services.

Installer commands require three clean main checkouts. They verify companion
packages and rebuild stale inputs. build and run stage the local tools as an
installer does, so a development build needs no Toolkit path. build/check/test/run
support Windows, Linux and macOS. Packaging supports Windows and Linux x64 and macOS arm64. Use
help COMMAND for more options.
"""

from __future__ import annotations

import argparse
import filecmp
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys

if sys.version_info < (3, 11):
    sys.exit(f'build_app.py needs Python 3.11 or newer; {sys.executable} is {platform.python_version()}.')

import tomllib

ROOT = Path(__file__).resolve().parent
HOST = {'Windows': 'win', 'Linux': 'linux', 'Darwin': 'mac'}[platform.system()]
TOOLCHAIN = tomllib.loads((ROOT / 'rust-toolchain.toml').read_text(encoding='utf-8'))['toolchain']['channel']


def help_examples():
    note = ''
    try:
        config = local_config()
        env = configured_environment(config)
        target = target_directory(config, env)
    except (OSError, ValueError, TypeError, AttributeError) as error:
        config = {}
        env = configured_environment(config)
        target = target_directory(config, env)
        note = f'Local settings could not be read: {error}\nPaths below use defaults/environment instead.\n'
    suffix = '.exe' if HOST == 'win' else ''
    executable = 'bkpt-analyzed-studio' + suffix
    build = f'''Debug app for development
  python build_app.py build
  Includes the BKPT Perf overlay, Timing button and performance commands,
  and the automation hooks (the bkpt-automation feature) used to test it.
  App: {target / 'debug' / executable}

Optimized app with a shorter build time
  python build_app.py build --profile release-fast
  --profile selects build settings; release-fast is their name.
  Skips the expensive final optimization across compiled modules.
  "fast" refers to building it, not a faster app. BKPT Perf controls are off.
  App: {target / 'release-fast' / executable}

App with full release optimization
  python build_app.py build --release
  Keeps the final optimization step, which takes longer to build.
  BKPT Perf controls are off.
  App: {target / 'release' / executable}

All three commands produce executables, without packaging or signing them.
The CLI launcher ({'cli' + suffix}) is built beside the app.
--target-dir DIR overrides the compiler cache/output directory.
Current paths use your environment and build.local.{HOST}.json, if present.'''
    packages = f'''Unsigned Windows installer and portable ZIP
  python build_app.py dist
  Compiles with full release optimization, then packages the app and Toolkit.
  Output folder: {ROOT / 'dist' / 'win' / 'current'}

The output folder contains the installer (.exe), portable app (.zip),
matching editor source (.tar.gz), BUILD-INFO.json and SHA256SUMS.
Use --editor-only for a standalone unsigned build. From the extracted
source download also pass --source-archive PATH to the original tar.gz.
Use --stable for the installed Studio identity instead of a local candidate.
Signed or bundled packages require the clean main release workspace.
Studio's Toolkit package: {toolkit_package(config, env)}
Use --windows-signer SCRIPT to supply a signing hook.
--out DIR overrides the installer output folder. Packaging supports Windows x64
and never installs, launches or publishes the app.'''
    if HOST == 'linux':
        packages = f'''Unsigned Linux x86_64 AppImage
  python3 build_app.py dist
  Output folder: {ROOT / 'dist/linux/current'}
  Includes an independent editor-only AppImage, matching source and SHA256SUMS.
  Full builds offer Toolkit and a separate ViewAlyzer installation.
  Use --editor-only to build without companion checkouts.
  Windows packages use a separate output folder: {ROOT / 'dist/win/current'}'''
    if HOST == 'mac':
        packages = f'''macOS Apple silicon disk image (ad hoc signed)
  python3 build_app.py dist --stable
  Output folder: {ROOT / 'dist/mac/current'}
  Windows packages use a separate output folder: {ROOT / 'dist/win/current'}'''
    return note + build, packages


def argument_parser():
    builds, packages = help_examples()
    parser = argparse.ArgumentParser(
        description='Build BKPT-Analyzed-Studio. Full commands and output paths are below.',
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog='Choose what you want (run these commands from this repo):\n\n' + builds + '\n\n' + packages +
               '\n\nBuild and open the debug app: python build_app.py run\n'
               'Run the BKPT tests: python build_app.py test --lib\n'
               'Run one of them: python build_app.py test --lib -- NAME_OF_TEST\n'
               'Check installed build tools: python build_app.py doctor\n\n'
               'build/check/test/run support Windows, Linux and macOS.\n'
               'Use python3 instead of python where required. No command means build.\n'
               'More options: python build_app.py help build (or hil, dist, run, check, test).\n'
               'Extra Cargo arguments pass through; they can override output paths.\n'
               'Each command builds one fixed selection of packages and features, because Cargo\n'
               'keeps a complete copy of every crate for each different one. A deliberate\n'
               f'exception needs {OWN_VARIANT}.')
    commands = parser.add_subparsers(dest='command', title='commands')
    descriptions = {
        'build': 'Compile the editor and CLI. Does not package, install, sign or launch.',
        'hil': 'Build a local macOS automation app with Toolkit for hardware tests.',
        'run': 'Compile and launch the editor. Arguments after -- go to the app.',
        'check': 'Check Rust code without linking an executable. Keeps its own copy of every crate, so it needs --own-variant; build reports the same errors.',
        'test': 'Compile and run the tests of the BKPT crates. Narrow a run with --lib, --test FILE and a test name.',
        'doctor': 'Print resolved paths and check Rust/CMake; on Windows also check packaging tools.',
        'dist': 'Build a Linux x86_64 AppImage, macOS arm64 DMG or Windows x64 installer, source archive and checksums.',
    }
    examples = {
        'build': builds,
        'hil': 'python3 build_app.py hil\n'
               'Builds the sibling BKPT-Toolkit by default. Uses the existing debug cache.\n'
               'The ad hoc signed app is for local tests only.',
        'run': 'python build_app.py run -- /absolute/path/to/project\n'
               'python build_app.py run --profile release-fast -- /absolute/path/to/project\n'
               'Cargo runs from this repo; relative app paths also resolve from this repo.',
        'check': 'python build_app.py check --own-variant -p zed --bin bkpt-analyzed-studio\n'
                 'For everyday errors use python build_app.py build: it shares the app build.',
        'test': 'python build_app.py test --lib\n'
                'python build_app.py test --lib -- desk::tests\n'
                'python build_app.py test --test cmake_driver\n'
                'Arguments after -- go to the test runner. The packages and features are fixed:\n'
                '  ' + ' '.join(TEST_PACKAGES) + '\n'
                '  --features ' + TEST_FEATURES + '\n'
                'Another selection, such as an upstream crate, needs --own-variant:\n'
                'python build_app.py test --own-variant -p gpui_windows --lib credential',
        'doctor': 'python build_app.py doctor\n'
                  'Does not compile, install tools or launch the app.\n'
                  'Optional local settings: build.local.{win,linux,mac}.json.\n'
                  'Relative config paths resolve from this repo; ~ means your home directory.',
        'dist': packages + '\n\nOther examples:\npython build_app.py dist\n'
                'python build_app.py dist --profile release-fast\n'
                'python build_app.py dist --editor-only\n\n'
                'Use a clean checkout or an unmodified source archive. Never installs or launches.\n'
                'Reuses a verified current Toolkit or builds it in its existing host cache.\n'
                'Toolkit default: .build/toolkit/<os>-<arch>, then\n'
                '  ../BKPT-Toolkit/dist/<os>-<arch>, relative to this script.\n'
                'Examples: win-x64, linux-x64, linux-arm64, mac-arm64.\n'
                'Overrides: --toolkit-package, local config toolkit_package, BKPT_TOOLKIT_PACKAGE.\n'
                'Use --windows-signer SCRIPT for Windows signing only.',
    }
    for name, description in descriptions.items():
        command = commands.add_parser(name, help=description, description=description,
                                      epilog='Examples / notes:\n' + examples[name],
                                      formatter_class=argparse.RawDescriptionHelpFormatter)
        if name in ('build', 'run', 'check', 'test'):
            profile = command.add_mutually_exclusive_group()
            profile.add_argument('--release', action='store_true', help='Final optimized release; slower link, no BKPT performance controls.')
            profile.add_argument('--profile', metavar='NAME', help='Choose build settings: dev = debug, release-fast = optimized app with less time spent building, release = full release optimization. "fast" describes build time, not app speed.')
            command.add_argument('--own-variant', action='store_true', help='Allow another package, feature or test profile selection. Cargo then keeps one more complete copy of every compiled crate, so use it for deliberate one-offs only.')
            command.add_argument('-p', '--package', metavar='NAME', help='Cargo package to build/check/test. Defaults: editor + CLI for build/check, editor for run, the BKPT crates for test. Any other selection needs --own-variant.')
            command.add_argument('--features', metavar='FEATURES', help='Enable optional Cargo features. A debug build or run always has bkpt-automation; add it to an optimized one by name. Any other feature needs --own-variant.')
            command.add_argument('--locked', action='store_true', help='Require Cargo.lock to stay unchanged.')
            command.add_argument('-j', '--jobs', metavar='N', help='Limit parallel compiler jobs to control memory use.')
            command.add_argument('--target-dir', metavar='DIR', help='Override the Cargo build cache. Default: CARGO_TARGET_DIR, local target_dir setting, then target/<os>-<machine>.')
            if name == 'test':
                command.add_argument('--lib', action='store_true', help='Run library unit tests only, instead of every test target.')
            command.epilog += '\nOther Cargo flags pass through. Build outputs go to the configured target directory\n(default target/<os>-<machine>), under debug/, release-fast/ or release/.\n--release selects optimization; use dist to create an installer.'
        elif name == 'hil':
            command.add_argument('--toolkit-package', type=Path, metavar='DIR',
                                 help='Use an existing macOS Toolkit package with BUILD-INFO.json.')
        elif name == 'dist':
            command.add_argument('--profile', choices=['release', 'release-fast'], default='release', help='Default release: full release optimization. release-fast: skip some final optimization to shorten build time. Neither includes BKPT Perf controls.')
            command.add_argument('--out', type=Path, metavar='DIR', help='New/empty output directory; default dist/<host>/current in this repo.')
            command.add_argument('--target-dir', type=Path, metavar='DIR', help='Cargo build cache; default CARGO_TARGET_DIR, local target_dir setting, then target/<os>-<machine>.')
            command.add_argument('--toolkit-package', '--toolkit-dir', type=Path, metavar='DIR', help='Override automatic lookup with a complete built Toolkit package, including BUILD-INFO.json.')
            command.add_argument('--viewalyzer-installer', type=Path, metavar='EXE', help=argparse.SUPPRESS if HOST == 'linux' else 'Offer the independent ViewAlyzer setup from its Windows distribution folder.')
            if HOST == 'linux':
                viewalyzer = command.add_mutually_exclusive_group()
                viewalyzer.add_argument('--viewalyzer-package', type=Path, metavar='DIR',
                                        help='ViewAlyzer Linux stage from the matching release. Defaults to BKPT_VIEWALYZER_PACKAGE or ../ViewAlyzer-RS/dist/linux/stage.')
                viewalyzer.add_argument('--without-viewalyzer', action='store_true',
                                        help='Include Toolkit without the optional ViewAlyzer installation.')
            command.add_argument('--editor-only', action='store_true', help='Package just the editor and CLI.')
            command.add_argument('--stable', action='store_true', help='Use the stable Studio installation and profile. The default is a separate local candidate.')
            command.add_argument('--source-archive', type=Path, metavar='PATH', help='Original Studio source tar.gz for an unsigned --editor-only rebuild without Git history.')
            command.add_argument('--windows-signer', type=Path, metavar='SCRIPT', help=argparse.SUPPRESS if HOST == 'linux' else 'Optional Windows signing script. The default build is unsigned.')
            command.add_argument('--skip-build', action='store_true', help=argparse.SUPPRESS if HOST == 'linux' else 'Repackage only if an existing build stamp matches this exact source/profile/binary; otherwise fail. Not a general incremental-build switch.')
            command.epilog += '\nRelative path options resolve from your current directory; ~ is supported.'
    commands.add_parser('help', help='Show this overview, or help COMMAND for detailed options.').add_argument('topic', nargs='?')
    return parser


def toolkit_package(config, env, explicit=None):
    if explicit is not None:
        return Path(os.path.expandvars(str(explicit))).expanduser().resolve()
    override = config.get('toolkit_package') or env.get('BKPT_TOOLKIT_PACKAGE')
    if override:
        return local_path(override)
    machine = platform.machine().lower()
    architecture = {'amd64': 'x64', 'x86_64': 'x64', 'aarch64': 'arm64'}.get(machine, machine)
    package = f'{HOST}-{architecture}'
    staged = ROOT / '.build/toolkit' / package
    sibling = ROOT.parent / 'BKPT-Toolkit/dist' / package
    return staged if staged.exists() else sibling


def local_config():
    path = ROOT / f'build.local.{HOST}.json'
    if not path.exists():
        return {}
    config = json.loads(path.read_text(encoding='utf-8'))
    unknown = set(config) - {'env', 'path', 'target_dir', 'inno_compiler', 'toolkit_package', 'firmware_bundle'}
    if unknown:
        raise ValueError(f'Unknown settings in {path}: {sorted(unknown)}')
    return config


def local_path(value):
    path = Path(os.path.expandvars(str(value))).expanduser()
    return (ROOT / path).resolve()


def windows_environment(env):
    # A developer shell or explicit portable-toolchain config can supply MSVC.
    if env.get('VCTOOLSINSTALLDIR') and env.get('INCLUDE') and env.get('LIB'):
        return env
    vcvars = env.get('BKPT_VCVARS')
    if not vcvars:
        vswhere = Path(env.get('PROGRAMFILES(X86)', 'C:/Program Files (x86)')) / 'Microsoft Visual Studio/Installer/vswhere.exe'
        if vswhere.is_file():
            installation = subprocess.check_output(
                [str(vswhere), '-latest', '-products', '*', '-version', '[17.0,18.0)',
                 '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
                 '-property', 'installationPath'], text=True, env=env).strip()
            if installation:
                vcvars = str(Path(installation) / 'VC/Auxiliary/Build/vcvars64.bat')
    if not vcvars or not Path(vcvars).is_file():
        raise ValueError('Install VS 2022 C++ Build Tools, set BKPT_VCVARS, or configure a portable MSVC environment in build.local.win.json')
    if any(character in vcvars for character in '"\r\n'):
        raise ValueError('Invalid vcvars path')
    # cmd.exe does not understand subprocess.list2cmdline's backslash-escaped quotes.
    output = subprocess.check_output(
        f'cmd.exe /d /s /c "call "{vcvars}" >nul && set"',
        env=env, text=True, errors='replace')
    for line in output.splitlines():
        key, separator, value = line.partition('=')
        if separator and key:
            env[key.upper()] = value
    return env


def configured_environment(config):
    env = dict(os.environ)
    if HOST == 'win':
        env = {key.upper(): value for key, value in env.items()}
    overrides = config.get('env', {})
    env.update({key.upper() if HOST == 'win' else key: str(value) for key, value in overrides.items()})
    return env


def target_directory(config, env):
    return local_path(env.get('CARGO_TARGET_DIR') or config.get(
        'target_dir', f'target/{HOST}-{platform.machine().lower()}'))


def build_environment(config):
    env = configured_environment(config)
    if HOST == 'win':
        env = windows_environment(env)
    paths = [str(ROOT / '.build/tools'), *[str(local_path(path)) for path in config.get('path', [])],
             str(Path.home() / '.cargo/bin')]
    env['PATH'] = os.pathsep.join([*paths, env.get('PATH', '')])
    env['CARGO_TARGET_DIR'] = str(target_directory(config, env))
    env.setdefault('CARGO_NET_GIT_FETCH_WITH_CLI', 'true')
    if HOST == 'win':
        for variable, executable in [('CC', 'clang-cl.exe'), ('CXX', 'cl.exe'), ('GPUI_FXC_PATH', 'fxc.exe')]:
            resolved = env.get(variable) or shutil.which(executable, path=env['PATH'])
            if not resolved or not Path(resolved).is_file():
                # Accept command names in an already configured developer shell.
                resolved = shutil.which(resolved or executable, path=env['PATH'])
            if not resolved:
                raise ValueError(f'Missing {executable}; configure {variable} or PATH')
            env[variable] = str(Path(resolved).resolve())
    return env


def metal_toolchain_problem(env):
    # Since Xcode 26 the Metal compiler is a separate download that Xcode updates
    # remove; gpui_apple's build script then fails deep inside cargo's output.
    try:
        result = subprocess.run(['xcrun', '-sdk', 'macosx', 'metal', '--version'],
                                env=env, capture_output=True, text=True)
    except OSError as error:
        return f'Cannot run xcrun ({error}). Install Xcode, then run: xcode-select -s /Applications/Xcode.app'
    if result.returncode == 0:
        return None
    detail = (result.stderr or result.stdout).strip()
    return ('The Metal shader compiler is missing (Xcode updates remove it). '
            f'Run: xcodebuild -downloadComponent MetalToolchain\n{detail}')


def run(command, env):
    print(subprocess.list2cmdline([str(part) for part in command]), flush=True)
    subprocess.run([str(part) for part in command], cwd=ROOT, env=env, check=True)


# Toolkit executables a source build of BKPT-Toolkit produces; the Toolkit packager
# adds the instruction trace decoder.
SOURCE_BUILT_TOOLKIT = ('bkpt', 'bkpt-probe-host', 'bkpt-trace', 'bkpt-code', 'bkpt-serve', 'bkpt-system')


def cargo_binaries(command, repo, env, required):
    """Select only the executables reported by this Cargo invocation."""
    binaries = {}
    result = subprocess.run(command, cwd=repo, env=env, check=True, stdout=subprocess.PIPE,
                            text=True, encoding='utf-8')
    fresh = []
    for line in result.stdout.splitlines():
        artifact = json.loads(line)
        if artifact['reason'] == 'compiler-artifact':
            fresh.append(artifact['fresh'])
            if artifact.get('executable') and artifact['target']['name'] in required:
                path = Path(artifact['executable'])
                binaries[Path(path.name)] = path
    suffix = '.exe' if HOST == 'win' else ''
    if any(Path(name + suffix) not in binaries for name in required):
        raise ValueError(f'{repo.name} did not produce all required binaries')
    return binaries, fresh


def development_binaries(toolkit, views, editor_env):
    """Ask each neighboring Cargo workspace for its current host binaries."""
    env = dict(os.environ)
    for key in tuple(env):
        upper = key.upper()
        if (upper in ('RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'RUSTUP_TOOLCHAIN',
                      'CARGO_BUILD_TARGET', 'CARGO_BUILD_RUSTFLAGS', 'CARGO_INCREMENTAL')
                or upper.startswith('CARGO_PROFILE_')
                or (upper.startswith('CARGO_TARGET_') and upper.endswith('_RUSTFLAGS'))):
            del env[key]
    # The editor sets its own profile, compiler and target directory. Only share
    # the host SDK with these separate workspaces.
    for key in ('PATH', 'INCLUDE', 'LIB', 'LIBPATH', 'WINDOWSSDKDIR', 'VCTOOLSINSTALLDIR'):
        if key in editor_env:
            env[key] = editor_env[key]
    cache = Path(editor_env['CARGO_TARGET_DIR']) / 'companions' if HOST == 'linux' else None
    if cache and 'CARGO_BUILD_JOBS' in editor_env:
        env['CARGO_BUILD_JOBS'] = editor_env['CARGO_BUILD_JOBS']
    builds = (
        (toolkit, cache / 'toolkit' if cache else toolkit / 'target' / HOST, ['--workspace', '--bins'], SOURCE_BUILT_TOOLKIT),
        (views, cache / 'views' if cache else views / 'target', ['-p', 'va-license', '-p', 'bkpt-domain',
                                   '--bin', 'bkpt-license', '--bin', 'bkpt-domain'], ('bkpt-license', 'bkpt-domain')),
    )
    binaries = {}
    for repo, target, selection, required in builds:
        command = ['cargo', 'build', '--locked', '--release', '--target-dir', str(target),
                   '--message-format=json-render-diagnostics', *selection]
        artifacts, fresh = cargo_binaries(command, repo, env, required)
        binaries.update(artifacts)
        print(f'{repo.name}: {sum(not ready for ready in fresh)} Cargo artifacts rebuilt in {target}', flush=True)
    return binaries


def app_profile_directory(arguments):
    """Cargo's output folder for the app a build or run command produces, or
    None for other commands and for builds of other packages."""
    command, *rest = arguments or ['build']
    selector = any(value in ('-p', '--package', '--workspace', '--all', '--manifest-path') or
                   value.startswith(('--package=', '--manifest-path=')) for value in rest)
    if command not in ('build', 'run') or selector:
        return None
    cargo = rest[:rest.index('--')] if '--' in rest else rest
    if '--release' in cargo or any(value.startswith('-') and not value.startswith('--') and value[1:2] not in 'pFjZ'
                                   and 'r' in value for value in cargo):
        return 'release'
    for index, value in enumerate(rest):
        if value == '--profile' and index + 1 < len(rest):
            profile = rest[index + 1]
            return 'debug' if profile == 'dev' else profile
        if value.startswith('--profile='):
            profile = value.split('=', 1)[1]
            return 'debug' if profile == 'dev' else profile
    return 'debug'


def toolkit_revision(root):
    if not (root / '.git').exists():
        return None
    result = subprocess.run(['git', 'rev-parse', 'HEAD'], cwd=root, capture_output=True, text=True)
    return result.stdout.strip() if result.returncode == 0 else None


def stage_toolkit(arguments, config, env):
    """Copy the Toolkit package into resources/bins beside the app, where an
    installed app finds it, so a development build runs without a Toolkit
    override. In a development workspace Cargo supplies the Toolkit and service
    executables from the adjacent source trees."""
    profile = app_profile_directory(arguments)
    if profile is None or not env.get('CARGO_TARGET_DIR'):
        return
    package = toolkit_package(config, env)
    toolkit_root = ROOT.parent / 'BKPT-Toolkit'
    workspace = (toolkit_root / 'Cargo.toml').is_file()
    pinned = toolkit_revision(toolkit_root)
    try:
        info = json.loads((package / 'BUILD-INFO.json').read_bytes())
        packaged = info['native']['revision']
    except (OSError, KeyError, TypeError, ValueError):
        packaged = None
    explicit = config.get('toolkit_package') or env.get('BKPT_TOOLKIT_PACKAGE')
    if explicit and not packaged:
        raise ValueError(f'Invalid Toolkit package at {package}. Select a complete package with BUILD-INFO.json.')
    refresh = False
    if workspace and packaged and not explicit and pinned:
        refresh = pinned != packaged or info.get('toolkit', {}).get('dirty') or subprocess.run(
            ['git', 'diff', '--quiet', 'HEAD', '--', 'native', 'etm-decoder-pin.json'],
            cwd=toolkit_root).returncode != 0
    if workspace and (not packaged or refresh):
        options = ['--development-workspace', '--replace']
        if HOST == 'linux':
            options.extend(['--build-dir', Path(env['CARGO_TARGET_DIR']) / 'toolkit-build', '--with-firmware'])
        subprocess.run([sys.executable, str(toolkit_root / 'tools/build.py'), *options,
                        '--no-install', '--skip-gdb', '--out', str(package)], cwd=toolkit_root, check=True)
        packaged = json.loads((package / 'BUILD-INFO.json').read_bytes())['native']['revision']
    if not (package / 'BUILD-INFO.json').is_file():
        print(f'No Toolkit package at {package}; the app needs a Toolkit override under '
              'External tools until one is built there (BKPT-Toolkit: python3 tools/build.py).', flush=True)
        return
    bins = Path(env['CARGO_TARGET_DIR']) / profile / 'resources' / 'bins'
    suffix = '.exe' if HOST == 'win' else ''
    if not (package / f'bkpt-probe-host{suffix}').is_file():
        raise ValueError(f'The Toolkit package at {package} has no bkpt-probe-host, so it is from before the '
                         'probe host. Rebuild it with BKPT-Toolkit/tools/build.py.')
    sources = {path.relative_to(package): path for path in package.rglob('*') if path.is_file()}
    source_build = ROOT.parent / 'BKPT-Toolkit' / 'target' / HOST / 'release'
    replaced = []
    built = {}
    if workspace and pinned and pinned == packaged:
        built = development_binaries(toolkit_root, ROOT.parent / 'ViewAlyzer-RS', env)
        sources.update(built)
        # A mixed development payload cannot claim the package's release inventory.
        sources.pop(Path('BUILD-INFO.json'), None)
    elif pinned is not None and pinned == packaged:
        for name in SOURCE_BUILT_TOOLKIT:
            built, staged = source_build / f'{name}{suffix}', Path(f'{name}{suffix}')
            if built.is_file() and staged in sources and built.stat().st_mtime > sources[staged].stat().st_mtime:
                sources[staged] = built
                replaced.append(name)
    elif pinned is not None:
        print(f'Toolkit checkout is at {pinned[:7]} and the package uses {str(packaged)[:7]}. '
              'staging the package as built. Rebuild it with BKPT-Toolkit tools/build.py.', flush=True)
    # Windows can lock a running executable. Collect all locked paths for retry.
    copied, skipped = 0, []
    for relative, source in sources.items():
        target = bins / relative
        try:
            current = target.stat() if target.is_file() else None
            wanted = source.stat()
            if (current is None or current.st_size != wanted.st_size or current.st_mtime_ns != wanted.st_mtime_ns
                    or (workspace and relative in built and not filecmp.cmp(source, target, shallow=False))):
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(source, target)
                copied += 1
        except OSError as error:
            skipped.append(f'{relative} ({error.strerror or error})')
    for stale in [path for path in bins.rglob('*') if path.is_file() and path.relative_to(bins) not in sources]:
        try:
            stale.unlink()
        except OSError as error:
            skipped.append(f'{stale.relative_to(bins)} ({error.strerror or error})')
    note = f'; {", ".join(replaced)} from {source_build}' if replaced else ''
    print(f'Toolkit staged in {bins} from {package}{note} ({copied} files updated)', flush=True)
    if skipped:
        if workspace:
            raise ValueError('Close Studio and retry staging: ' + ', '.join(skipped))
        print(f'Not updated, close the running app and build again: {", ".join(skipped)}', flush=True)


def firmware_bundle(config, env):
    """The optional firmware bundle (bkpt-fw, the native agent, knowledge-pack
    catalogs and the Claude plugin). Unlike the Toolkit there is no default
    location: a bundle is engine-matched data, so it is only ever staged when
    named."""
    override = config.get('firmware_bundle') or env.get('BKPT_FIRMWARE_BUNDLE')
    return local_path(override) if override else None


def firmware_inventory(bundle):
    """Check a bundle against its own bundle.json and return its file list.
    Raises ValueError on any missing, changed, unlisted or unsafe entry, so a
    partial or mixed bundle is never staged."""
    manifest_path = bundle / 'bundle.json'
    try:
        manifest = json.loads(manifest_path.read_text(encoding='utf-8'))
    except (OSError, ValueError) as error:
        raise ValueError(f'cannot read {manifest_path}: {error}') from error
    if manifest.get('schema') != 1 or not manifest.get('id') or not manifest.get('files'):
        raise ValueError('unsupported or empty bundle manifest')
    listed = {}
    for entry in manifest['files']:
        parts = str(entry['path']).replace(chr(92), '/').split('/')
        if any(part in ('', '.', '..') or ':' in part for part in parts):
            raise ValueError(f'unsafe bundle path {entry["path"]}')
        relative = Path(*parts)
        source = bundle / relative
        if relative in listed or not source.is_file() or source.is_symlink():
            raise ValueError(f'missing or duplicate bundle file {relative.as_posix()}')
        digest = hashlib.sha256()
        with source.open('rb') as handle:
            for block in iter(lambda: handle.read(1 << 20), b''):
                digest.update(block)
        if digest.hexdigest() != entry['sha256'] or source.stat().st_size != entry['bytes']:
            raise ValueError(f'bundle file changed: {relative.as_posix()}')
        listed[relative] = source
    generated = {Path('bundle.json'), Path('runtime/bkpt-fw.json'), Path('runtime/agent.json'), Path('runtime/environment.json')}
    for path in bundle.rglob('*'):
        if path.is_symlink():
            raise ValueError(f'link inside the bundle: {path.relative_to(bundle).as_posix()}')
        if path.is_file() and path.relative_to(bundle) not in listed and path.relative_to(bundle) not in generated:
            raise ValueError(f'unlisted file inside the bundle: {path.relative_to(bundle).as_posix()}')
    for required in (Path('routes.json'), Path('bin') / ('bkpt-fw.exe' if HOST == 'win' else 'bkpt-fw')):
        if required not in listed:
            raise ValueError(f'required file is not hash-bound: {required.as_posix()}')
    return manifest_path, listed


def stage_firmware(arguments, config, env):
    """Copy a verified firmware bundle to resources/firmware beside the app.
    The copy is all or nothing: the app generates its configuration from the
    bundle it finds, and a half-updated bundle would pair a tool with catalogs
    built for another engine."""
    profile = app_profile_directory(arguments)
    bundle = firmware_bundle(config, env)
    if profile is None or bundle is None or not env.get('CARGO_TARGET_DIR'):
        return
    target = Path(env['CARGO_TARGET_DIR']) / profile / 'resources' / 'firmware'
    try:
        manifest_path, listed = firmware_inventory(bundle)
    except ValueError as error:
        print(f'Firmware bundle at {bundle} was not staged: {error}', flush=True)
        return
    staged_manifest = target / 'bundle.json'
    if staged_manifest.is_file() and staged_manifest.read_bytes() == manifest_path.read_bytes():
        try:
            # Same manifest is not enough: a damaged or extra staged file must be replaced.
            firmware_inventory(target)
            print(f'Firmware bundle already staged in {target}', flush=True)
            return
        except ValueError as error:
            print(f'Staged firmware bundle is damaged ({error}); staging it again', flush=True)
    incoming, previous = target.with_name('firmware.incoming'), target.with_name('firmware.previous')
    try:
        for leftover in (incoming, previous):
            if leftover.exists():
                shutil.rmtree(leftover)
        for relative, source in listed.items():
            destination = incoming / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, destination)
        shutil.copy2(manifest_path, incoming / 'bundle.json')
        if target.exists():
            target.rename(previous)
        incoming.rename(target)
        if previous.exists():
            shutil.rmtree(previous)
    except OSError as error:
        # Windows locks a tool the running app has open; the previous bundle stays whole.
        if previous.exists() and not target.exists():
            previous.rename(target)
        print(f'Firmware bundle not updated, close the running app and build again: {error.strerror or error}', flush=True)
        return
    print(f'Firmware bundle staged in {target} from {bundle} ({len(listed)} files)', flush=True)


# Cargo keeps a complete copy of every compiled crate for each distinct
# selection of packages and features, and never deletes one. Testing one
# package alone already changes which features the shared crates are built
# with, so every crate above them is compiled again beside the old copy. Each
# command therefore builds one fixed selection unless --own-variant asks for
# another; a test run is narrowed by target and test name, which change nothing.
TEST_PACKAGES = ('agent_skills', 'bkpt_agent', 'bkpt_build', 'bkpt-client', 'bkpt-debug-model', 'bkpt-debug-runtime',
                 'bkpt-debug-ui', 'bkpt_firmware_client', 'bkpt_host', 'bkpt_process', 'bkpt-protocol', 'bkpt_system_graph',
                 'bkpt_toolkit_client', 'va-gpui-kit', 'va-view-session')
TEST_FEATURES = 'bkpt_host/automation'
APP_FEATURES = {'bkpt-automation', 'zed/bkpt-automation'}
STANDARD_PACKAGES = {'build': {'zed', 'cli'}, 'run': {'zed'}, 'test': set(TEST_PACKAGES)}
OWN_VARIANT = '--own-variant'
ALIASES = {'b': 'build', 'c': 'check', 'd': 'doc', 'r': 'run', 't': 'test'}
# Every other command, Cargo aliases included, may compile.
NOT_COMPILING = ('clean', 'metadata', 'tree', 'fetch', 'update', 'pkgid', 'locate-project', 'generate-lockfile',
                 'about', 'version', 'help')
# Arguments whose value is not itself an argument to classify.
VALUED = ('-j', '--jobs', '--target-dir', '--test', '--bin', '--example', '--bench', '--message-format', '--color')


def cargo_selection(arguments):
    """The packages and features the Cargo arguments name, the profile they
    name if any, and what else makes Cargo compile every crate again somewhere new."""
    packages, features, profile, other = [], [], None, []
    values = iter(arguments)
    for value in values:
        name, joined, attached = value.partition('=')
        following = (lambda: attached) if joined else (lambda: next(values, ''))
        short = value.startswith('-') and not value.startswith('--')
        if name in VALUED:
            following()
        elif name in ('-p', '--package'):
            packages.append(following())
        elif name in ('--features', '-F'):
            features += following().replace(',', ' ').split()
        elif name in ('--exclude', '--manifest-path'):
            following()
            packages.append(name)
        elif value in ('--workspace', '--all'):
            packages.append(value)
        elif name == '--profile':
            profile = following()
        elif value == '--release':
            profile = 'release'
        elif name in ('--target', '--config', '-Z'):
            following()
            other.append(name)
        elif value in ('--all-features', '--no-default-features', '--all-targets'):
            other.append(value)
        elif short and value[1:2] == 'p':
            packages.append(value[2:])
        elif short and value[1:2] == 'F':
            features += value[2:].replace(',', ' ').split()
        elif short and value[1:2] == 'Z':
            other.append('-Z')
        elif short and value[1:2] != 'j' and 'r' in value:
            profile = 'release'
    return packages, features, profile, other


def cargo_arguments(arguments):
    command, *rest = arguments or ['build']
    if command.startswith('-'):
        raise ValueError(f'Name the command first, then its options: python build_app.py test {OWN_VARIANT} -p PACKAGE')
    command = ALIASES.get(command, command)
    runner = rest.index('--') if '--' in rest else len(rest)
    rest, passed = rest[:runner], rest[runner:]
    own = OWN_VARIANT in rest
    rest = [value for value in rest if value != OWN_VARIANT]
    packages, features, profile, other = cargo_selection(rest)
    standard = not packages or set(packages) == STANDARD_PACKAGES.get(command)
    if command == 'test':
        usual = standard and not other and not profile and set(features) <= {TEST_FEATURES}
        instead = ('  Tests always build the BKPT crates. Narrow a run with --lib, --test FILE and a test name:\n'
                   '    python build_app.py test --lib -- NAME_OF_TEST')
    elif command in ('build', 'run'):
        usual = standard and not other and set(features) <= APP_FEATURES
        instead = (f'  {command} already selects the editor{" and CLI" if command == "build" else ""}. '
                   'Leave the selection out; a debug build always has bkpt-automation:\n'
                   f'    python build_app.py {command} --locked')
    else:
        usual = command in NOT_COMPILING
        instead = '  For errors without an app use build, which shares the app build:\n    python build_app.py build --locked'
    if not usual and not own:
        raise ValueError(
            f'"{" ".join([command, *rest])}" would keep another complete copy of every compiled crate in the '
            f'build cache.\n{instead}\n'
            f'  For a deliberate one-off such as an upstream merge check, add {OWN_VARIANT}.')
    if command == 'test' and standard:
        selected = [] if packages else [part for package in TEST_PACKAGES for part in ('-p', package)]
        rest = [*selected, *([] if features else ['--features', TEST_FEATURES]), *rest]
    elif command in ('build', 'run'):
        # Day to day builds are always tested through the automation hooks, so
        # debug has one build and not one with them and one without.
        debug = profile in (None, 'dev') and standard and not features
        rest = [*(['--features', 'bkpt-automation'] if debug else []), *rest]
        if not packages:
            cli = ['-p', 'cli', '--bin', 'cli'] if command == 'build' else []
            rest = ['-p', 'zed', '--bin', 'bkpt-analyzed-studio', *cli, *rest]
    elif command == 'check' and not packages:
        rest = ['-p', 'zed', '--bin', 'bkpt-analyzed-studio', '-p', 'cli', '--bin', 'cli', *rest]
    return ['cargo', f'+{TOOLCHAIN}', command, *rest, *passed]


def find_inno(config, env):
    explicit = config.get('inno_compiler') or env.get('BKPT_INNO_COMPILER')
    candidates = [local_path(explicit)] if explicit else []
    found = shutil.which('ISCC.exe', path=env['PATH'])
    if found:
        candidates.append(Path(found))
    for key, suffix in [('LOCALAPPDATA', 'Programs/Inno Setup 6/ISCC.exe'),
                        ('PROGRAMFILES(X86)', 'Inno Setup 6/ISCC.exe'),
                        ('PROGRAMFILES', 'Inno Setup 6/ISCC.exe')]:
        if env.get(key):
            candidates.append(Path(env[key]) / suffix)
    for candidate in candidates:
        if candidate.is_file():
            return candidate.resolve()
    raise ValueError('Install Inno Setup 6.5+ or set inno_compiler in build.local.win.json')


def dist(arguments, config, env):
    parser = argument_parser()
    args = parser.parse_args(['dist', *arguments])
    if HOST == 'mac':
        if platform.machine().lower() != 'arm64':
            parser.error('macOS packaging requires a native Apple silicon runner')
        if args.windows_signer or args.viewalyzer_installer or args.skip_build or (args.editor_only and args.toolkit_package):
            parser.error('Unsupported macOS package options')
        if args.source_archive and not args.editor_only:
            parser.error('--source-archive requires --editor-only')
        from script.package_bkpt_mac import package
        toolkit = None if args.editor_only else toolkit_package(config, env, args.toolkit_package)
        if toolkit and (config.get('toolkit_package') or env.get('BKPT_TOOLKIT_PACKAGE')):
            args.toolkit_package = toolkit
        package(ROOT, args, env, toolkit)
        return
    if HOST not in ('win', 'linux') or platform.machine().lower() not in ('amd64', 'x86_64'):
        parser.error('Packaging supports Windows and Linux x64 or macOS arm64')
    if args.editor_only and args.toolkit_package:
        parser.error('--editor-only cannot be combined with --toolkit-package')
    if args.editor_only and args.viewalyzer_installer:
        parser.error('--editor-only cannot include ViewAlyzer')
    if args.source_archive and (not args.editor_only or args.windows_signer):
        parser.error('--source-archive requires an unsigned --editor-only build')
    toolkit = None if args.editor_only else toolkit_package(config, env, args.toolkit_package)
    if HOST == 'linux':
        if args.windows_signer or args.viewalyzer_installer or args.skip_build:
            parser.error('Windows signing, EXE installers and --skip-build are unavailable on Linux')
        if args.editor_only and args.viewalyzer_package:
            parser.error('--editor-only cannot include ViewAlyzer')
        from script.package_bkpt_linux import package
        package(ROOT, args, env, toolkit, firmware_bundle(config, env), firmware_inventory)
        return
    if toolkit and not (toolkit / 'BUILD-INFO.json').is_file() and (
            args.toolkit_package or not (ROOT.parent / 'BKPT-Toolkit/tools/build.py').is_file()):
        parser.error(f'No complete Toolkit package at {toolkit}. Stage the built package there, '
                     'use --toolkit-package DIR, or use --editor-only to omit the backend.')
    output = args.out or ROOT / 'dist/win/current'
    command = [sys.executable, ROOT / 'script/package-bkpt-windows.py', '--profile', args.profile,
               '--out', output.expanduser().resolve(), '--target-dir',
               args.target_dir.expanduser().resolve() if args.target_dir else env['CARGO_TARGET_DIR'],
               '--inno-compiler', find_inno(config, env)]
    if args.stable:
        command.append('--stable')
    if args.source_archive:
        command += ['--source-archive', args.source_archive.expanduser().resolve()]
    if args.viewalyzer_installer:
        command += ['--viewalyzer-installer', args.viewalyzer_installer.expanduser().resolve()]
    if toolkit:
        command += ['--toolkit-dir', local_path(toolkit)]
        if not args.toolkit_package:
            command.append('--auto-toolkit')
    if args.windows_signer:
        command += ['--windows-signer', args.windows_signer.expanduser().resolve()]
    else:
        command += ['--unsigned']
    if args.skip_build:
        command += ['--skip-build']
    run(command, env)


def main(arguments=None):
    arguments = list(sys.argv[1:] if arguments is None else arguments)
    if arguments and arguments[0] == 'help':
        if len(arguments) > 2:
            argument_parser().error('Use help or help COMMAND')
        argument_parser().parse_args([*arguments[1:], '--help'])
    help_flags = arguments[:arguments.index('--')] if '--' in arguments else arguments
    if any(flag in ('-h', '--help') for flag in help_flags):
        topic = arguments[:1] if arguments[0] not in ('-h', '--help') else []
        if not topic or topic[0] in ('build', 'run', 'check', 'test', 'doctor', 'hil', 'dist'):
            argument_parser().parse_args([*topic, '--help'])
    config = local_config()
    env = build_environment(config)
    if arguments and arguments[0] == 'doctor':
        print(f'Host: {HOST}/{platform.machine()}\nBuild directory: {env["CARGO_TARGET_DIR"]}')
        package = toolkit_package(config, env)
        print(f'Toolkit package: {package} ({"found" if (package / "BUILD-INFO.json").is_file() else "not staged"})')
        bundle = firmware_bundle(config, env)
        print(f'Firmware bundle: {bundle or "not configured (set firmware_bundle or BKPT_FIRMWARE_BUNDLE)"}')
        for command in [['rustc', f'+{TOOLCHAIN}', '--version'], ['cmake', '--version']]:
            run(command, env)
        if HOST == 'mac':
            print(f'Metal shader compiler: {metal_toolchain_problem(env) or "found"}')
        if HOST == 'win':
            for name in ('CC', 'CXX', 'GPUI_FXC_PATH'):
                print(f'{name}: {env[name]}')
            run(['cargo', f'+{TOOLCHAIN}', 'about', '--version'], env)
            print(f'Inno Setup: {find_inno(config, env)}')
    elif arguments and arguments[0] == 'hil':
        from script.build_bkpt_hil import build
        options = argument_parser().parse_args(arguments)
        if HOST != 'mac':
            raise ValueError('The hil app is for macOS. Use build --features bkpt-automation on this host.')
        if problem := metal_toolchain_problem(env):
            raise ValueError(problem)
        explicit = options.toolkit_package or config.get('toolkit_package') or env.get('BKPT_TOOLKIT_PACKAGE')
        build(ROOT, env, toolkit_package(config, env, options.toolkit_package), bool(explicit),
              cargo_arguments, cargo_binaries, run)
    elif arguments and arguments[0] == 'dist':
        dist(arguments[1:], config, env)
    else:
        command = cargo_arguments(arguments)
        stage_toolkit(arguments, config, env)
        stage_firmware(arguments, config, env)
        try:
            run(command, env)
        except subprocess.CalledProcessError:
            problem = metal_toolchain_problem(env) if HOST == 'mac' else None
            if problem:
                raise ValueError(problem) from None
            raise


if __name__ == '__main__':
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f'Build failed: {error}', file=sys.stderr)
        sys.exit(1)
