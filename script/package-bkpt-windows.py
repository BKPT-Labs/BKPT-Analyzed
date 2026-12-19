#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later

"""Build a local Windows candidate; never install or publish it automatically.

Use the repository's build_app.py dist entry point to configure the environment.
Pass --windows-signer to supply the release signing hook.
This lower-level packager also supports unsigned editor-only source rebuilds.
"""

from __future__ import annotations

import argparse
from contextlib import contextmanager
import hashlib
import html
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import time
import tomllib
import urllib.request
import zipfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from studio_sources import (editor_sources, prepare_toolkit, release_sources, stage_studio_tools,
                            studio_about, studio_version, verify_compiled_views, verify_sources)
RESOURCES = ROOT / 'crates/zed/resources/windows'
TARGET = 'x86_64-pc-windows-msvc'
CANDIDATE_KIND = 'bkpt-studio-windows-local-candidate-v1'
STABLE_KIND = 'bkpt-studio-windows-stable-v1'
CONPTY_URL = 'https://github.com/microsoft/terminal/releases/download/v1.25.1912.0/Microsoft.Windows.Console.ConPTY.1.25.260710002-preview.nupkg'
CONPTY_SHA256 = '05fe9b571ea4fb198f5012405cb39a132cf23eee50feaa496524c149b2502692'


def run(command, *, capture=False, env=None):
    result = subprocess.run([str(value) for value in command], cwd=ROOT, env=env,
                            check=True, text=True, encoding='utf-8',
                            stdout=subprocess.PIPE if capture else None)
    return result.stdout.strip() if capture else None


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def inventory(directory):
    result = {}
    for path in sorted(directory.rglob('*')):
        if path.is_symlink() or not path.resolve().is_relative_to(directory.resolve()):
            raise ValueError(f'Unsafe package member: {path}')
        if path.is_file():
            result[path.relative_to(directory).as_posix()] = {
                'sha256': digest(path), 'bytes': path.stat().st_size}
    return result


def verify_graph_engine(directory):
    engine = directory / 'bkpt-system.exe'
    design = directory / 'isolated-harness.json'
    contract = subprocess.run([engine, 'schema'], capture_output=True, check=True, timeout=15)
    projection = json.loads(contract.stdout).get('x-bkpt-projection', {})
    if any(projection.get(feature) is not True for feature in ('unreviewed_source_flows', 'flow_review', 'individual_flow_review')):
        raise ValueError('Bundled graph engine must support drawing and reviewing source flows')
    for arguments, schema in (
        (['project', '--exploratory'], 'bkpt.system-assembly.v1'),
        (['review-map', '--offset', '0', '--limit', '1'], 'bkpt.system-review-map.v1'),
    ):
        result = subprocess.run(
            [engine, *arguments, '--design', design], capture_output=True, timeout=15,
        )
        if result.returncode:
            reason = result.stderr.decode('utf-8', 'replace').strip()
            raise ValueError(f'Bundled graph engine rejected {" ".join(arguments)}: {reason}')
        reply = json.loads(result.stdout)
        if reply.get('schema') != schema:
            raise ValueError(f'Bundled graph engine returned an incompatible {arguments[0]} response')
        if arguments[0] == 'project' and not reply.get('instances'):
            raise ValueError('Bundled graph engine returned an empty example projection')
        if arguments[0] == 'review-map' and (reply.get('next_offset') != 1 or len(reply.get('modules', {})) != 1):
            raise ValueError('Bundled graph engine could not page the example design')


def verify_toolkit(directory):
    info = json.loads((directory / 'BUILD-INFO.json').read_text(encoding='utf-8'))
    actual = inventory(directory)
    actual.pop('BUILD-INFO.json', None)
    if actual != info['files']:
        raise ValueError('Toolkit bytes do not match its BUILD-INFO.json inventory')
    for name in ('bkpt.exe', 'bkpt-serve.exe', 'bkpt-code.exe', 'bkpt-license.exe', 'bkpt-domain.exe',
                 'bkpt-system.exe', 'isolated-harness.json', 'licenses/BKPT-TOOLS-EULA.txt',
                 'licenses/rtt-target-LICENSE.txt'):
        if name not in actual:
            raise ValueError(f'Toolkit package is missing {name}')
    verify_graph_engine(directory)
    if actual['licenses/BKPT-TOOLS-EULA.txt']['sha256'] != 'e5b4b3d622e184e103cfa04c777b88c1eadb16f1e1012bf1aca420c3ff3ff79d':
        raise ValueError('Unexpected Toolkit license for the version 1.0 acceptance page')
    return info


def verify_signatures(directory, *, bkpt_only=False):
    script = r'''
$ErrorActionPreference = 'Stop'
$files = Get-ChildItem -LiteralPath $env:BKPT_VERIFY_PATH -Recurse -File | Where-Object { $_.Extension -in '.exe','.dll' }
if (!$files) { throw 'No Windows binaries found' }
foreach ($file in $files) {
  $signature = Get-AuthenticodeSignature -LiteralPath $file.FullName
  if ($signature.Status -ne 'Valid') { throw ('Invalid signature: ' + $file.FullName + ': ' + $signature.Status) }
  if (!$signature.TimeStamperCertificate) { throw ('Missing timestamp: ' + $file.FullName) }
  if ($env:BKPT_REQUIRE_PUBLISHER -eq '1' -and
      $signature.SignerCertificate.GetNameInfo('SimpleName', $false) -ne 'BKPT, Inc.') {
    throw ('Expected BKPT, Inc. as publisher of ' + $file.FullName)
  }
  Write-Output ($file.Name + ': Valid; ' + $signature.SignerCertificate.Subject)
}
'''
    env = dict(os.environ, BKPT_VERIFY_PATH=str(directory), BKPT_REQUIRE_PUBLISHER='1' if bkpt_only else '0')
    for name in list(env):
        if name.casefold() == 'psmodulepath':
            del env[name]
    run(['powershell.exe', '-NoProfile', '-NonInteractive', '-Command', script], env=env)


def viewalyzer_setup(installer, signed, *, terms_hash=None):
    """Validate the companion before starting a lengthy editor build."""
    installer = installer.resolve(strict=True)
    cli = installer.parent / 'stage/viewalyzer-cli.exe'
    if not cli.is_file() or not installer.is_file():
        raise ValueError('Use ViewAlyzer-Setup-<version>.exe beside its original stage directory')
    manifest = installer.parent / 'work/studio-install.json'
    if not manifest.is_file():
        raise ValueError('Repackage ViewAlyzer with Studio inspection support before bundling it')
    record = json.loads(manifest.read_text(encoding='utf-8'))
    if terms_hash is not None and record.get('eula_sha256') != terms_hash:
        raise ValueError('Rebuild ViewAlyzer and Toolkit with the same license agreement')
    if record['sha256'] != digest(installer) or record['cli_sha256'] != digest(cli):
        raise ValueError('ViewAlyzer installer and CLI must come from the same packaging run')
    if signed:
        for binary in (installer, cli):
            verify_signatures(binary, bkpt_only=True)
    identity = json.loads(subprocess.check_output([cli, '--headless', 'version', '--json'], timeout=10))
    version = identity.get('version', '')
    if (identity.get('app') != 'ViewAlyzer' or identity.get('core') != 'rust'
            or (signed and identity.get('dev_keys') is not False)
            or not re.fullmatch(r'\d+\.\d+\.\d+', version)
            or record['version'] != version or installer.name != f'ViewAlyzer-Setup-{version}.exe'):
        raise ValueError('ViewAlyzer setup and CLI identities must match')
    # Two different 1.4.0 builds report the same app version and different capabilities.
    wire = (ROOT / 'vendor/viewalyzer/va-view-data/src/wire.rs').read_text(encoding='utf-8')
    minimum, maximum = (int(re.search(rf'pub const {key}: u32 = (\d+);', wire)[1])
                        for key in ('MIN_VERSION', 'VERSION'))
    request = {'id': 1, 'command': {'op': 'hello', 'min_version': minimum, 'max_version': maximum}}
    probe = subprocess.run([cli, '--headless', 'inspect'], input=json.dumps(request) + '\n',
                           text=True, capture_output=True, timeout=10)
    if probe.returncode or not probe.stdout.strip():
        raise ValueError('ViewAlyzer does not support Studio recording inspection')
    reply = json.loads(probe.stdout)
    hello = reply.get('result', {}).get('Ok', {})
    if (reply.get('id') != 1 or hello.get('kind') != 'hello'
            or type(record['protocol']) is not int
            or record['protocol'] != hello.get('version')
            or hello.get('version') not in range(minimum, maximum + 1)):
        raise ValueError('Incompatible ViewAlyzer recording inspection protocol')
    return {key: record[key] for key in ('version', 'protocol', 'sha256', 'cli_sha256')}


def generate_notices(cargo):
    output = ROOT / 'assets/licenses.md'
    if output.is_symlink() or output.resolve() != output:
        raise ValueError('Expected a regular assets/licenses.md file inside the source tree')
    about = studio_about(cargo, os.environ)
    if run([*about, '--version'], capture=True) != 'cargo-about 0.8.2':
        raise ValueError('Use cargo-about 0.8.2, matching script/generate-licenses.ps1')
    run([*about, 'generate', '--locked', '--fail', '--target', TARGET,
         '-c', 'script/licenses/zed-licenses.toml', 'script/licenses/template.md.hbs',
         '-o', output])
    dependency_text = html.unescape(output.read_text(encoding='utf-8'))
    pieces = [(RESOURCES / 'bkpt-component-licenses.txt').read_text(encoding='utf-8')]
    for name in ('assets/themes/LICENSES', 'assets/icons/LICENSES',
                 'assets/fonts/ibm-plex-sans/license.txt', 'assets/fonts/lilex/OFL.txt'):
        pieces.append((ROOT / name).read_text(encoding='utf-8'))
    output.write_text('\n\n'.join([*pieces, dependency_text]), encoding='utf-8')
    return output


def copy_file(source, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, destination)


def download(url, destination, expected_digest):
    urllib.request.urlretrieve(url, destination)
    if digest(destination) != expected_digest:
        raise ValueError(f'Download checksum mismatch: {url}')


def validate_directories(output, target_dir):
    for directory in (output, target_dir):
        if directory == ROOT or ROOT.is_relative_to(directory):
            raise ValueError('Build/output directories must not contain the source checkout')
        if directory.is_relative_to(ROOT) and not any(
                directory.is_relative_to(ROOT / name) for name in ('target', 'dist', '.build')):
            raise ValueError('In-checkout build outputs must use ignored target/, dist/ or .build/')
    if output == target_dir or output.is_relative_to(target_dir) or target_dir.is_relative_to(output):
        raise ValueError('Build and package output directories must not overlap')


def release_environment(target_dir, revision, version, fxc, *, stable=False):
    if any('RUSTFLAGS' in key.upper() and value for key, value in os.environ.items()):
        raise ValueError('Unset environment RUSTFLAGS overrides before packaging; use the checked-in Cargo configuration')
    channel = 'stable' if stable else 'dev'
    env = dict(os.environ, CARGO_TARGET_DIR=str(target_dir), RELEASE_CHANNEL=channel,
               ZED_RELEASE_CHANNEL=channel, GPUI_FXC_PATH=str(Path(fxc).resolve()),
               ZED_COMMIT_SHA=revision, RELEASE_VERSION=version,
               ZED_UPDATE_EXPLANATION='Automatic updates are disabled. Install BKPT Studio updates manually.')
    env.pop('BKPT_LOCAL_CANDIDATE' if stable else 'BKPT_STABLE', None)
    env['BKPT_STABLE' if stable else 'BKPT_LOCAL_CANDIDATE'] = '1'
    return env


def verify_build_stamp(stamp, revision, profile, notices, binaries, *, stable=False):
    if stamp.get('stable', False) is not stable:
        raise ValueError('Existing editor has a different installation identity')
    if stamp.get('profile') != profile or stamp.get('debug_assertions') is not False:
        raise ValueError('Existing build is not a matching release profile without debug diagnostics')
    if stamp['revision'] != revision or stamp['licenses_sha256'] != digest(notices):
        raise ValueError('Existing build does not match this source revision and generated licenses')
    if stamp['binaries'] != {name: digest(path) for name, path in binaries.items()}:
        raise ValueError('Existing runtime binaries changed since this source build')


def verify_release_actions(executable):
    # This CLI exits before UI initialization, so validation cannot open a window.
    result = subprocess.run([str(executable), '--dump-all-actions'], cwd=ROOT,
                            capture_output=True, text=True, encoding='utf-8',
                            check=True, timeout=30, creationflags=subprocess.CREATE_NO_WINDOW)
    names = {action['name'] for action in json.loads(result.stdout)['actions']}
    if 'bkpt::OpenSetup' not in names:
        raise ValueError('The built editor is missing BKPT actions')
    if names & {'bkpt::TogglePerformance', 'bkpt::ResetPerformance', 'bkpt::CopyPerformance'}:
        raise ValueError('Release candidate contains debug-only performance commands')


def verify_previous_candidate(directory):
    if directory.is_symlink() or directory.resolve() != directory.absolute():
        raise ValueError(f'Unexpected candidate link: {directory}')
    if not directory.exists() or not any(directory.iterdir()):
        return
    info = json.loads((directory / 'BUILD-INFO.json').read_bytes())
    if info.get('kind') not in (CANDIDATE_KIND, STABLE_KIND):
        raise ValueError(f'{directory} contains unrelated output')
    actual = {}
    for path in directory.iterdir():
        if path.is_symlink() or path.resolve().parent != directory or not path.is_file():
            raise ValueError(f'Unexpected candidate output: {path}')
        if path.name != 'SHA256SUMS':
            actual[path.name] = digest(path)
    expected = {}
    for line in (directory / 'SHA256SUMS').read_text().splitlines():
        checksum, name = line.split('  ', 1)
        expected[name] = checksum
    if actual != expected:
        raise ValueError(f'Existing candidate files changed: {directory}')


@contextmanager
def payload_workspace(output):
    scratch = output / '.packaging'
    scratch.mkdir()
    try:
        yield scratch
    finally:
        shutil.rmtree(scratch)


@contextmanager
def candidate_lock():
    directory = ROOT / '.build'
    directory.mkdir(exist_ok=True)
    with (directory / 'windows-candidate.lock').open('a+b') as stream:
        if os.name == 'nt':
            import msvcrt
            stream.seek(0)
            msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def move_candidate(source, destination):
    for attempt in range(5):
        try:
            source.rename(destination)
            return
        except PermissionError:
            if attempt == 4:
                raise
            time.sleep(0.5)


@contextmanager
def candidate_output(directory):
    """Replace only the default, builder-owned candidate after packaging succeeds."""
    if directory != ROOT / 'dist' / 'win' / 'current':
        yield directory
        return
    with candidate_lock(), replace_candidate(directory) as incoming:
        yield incoming


@contextmanager
def replace_candidate(directory):
    verify_previous_candidate(directory)
    directory.parent.mkdir(parents=True, exist_ok=True)
    incoming = directory.with_name('current.incoming')
    owner = incoming / '.bkpt-candidate-workspace'
    stage = incoming / 'candidate'
    signature = 'bkpt-studio-windows-candidate-workspace-v1'
    previous = directory.with_name('current.previous')
    if previous.exists():
        verify_previous_candidate(previous)
        if directory.exists():
            shutil.rmtree(previous)
        else:
            move_candidate(previous, directory)
    if incoming.exists():
        if (incoming.resolve() != incoming or owner.is_symlink() or not owner.is_file()
                or owner.read_text() != signature or stage.resolve() != stage
                or set(incoming.iterdir()) - {owner, stage}):
            raise ValueError(f'Unrecognized candidate workspace: {incoming}')
        shutil.rmtree(incoming)
    incoming.mkdir()
    assembled = False
    try:
        owner.write_text(signature)
        stage.mkdir()
        yield stage
        verify_previous_candidate(stage)
        assembled = True
        verify_previous_candidate(directory)
        if directory.exists():
            move_candidate(directory, previous)
        try:
            move_candidate(stage, directory)
        except OSError:
            if previous.exists():
                move_candidate(previous, directory)
            raise
        if previous.exists():
            shutil.rmtree(previous)
    finally:
        if (not assembled or not stage.exists()) and incoming.exists():
            shutil.rmtree(incoming)


def package_sources(args):
    # CI compiles before Azure login. Bind that editor stamp to every release input.
    if (args.unsigned and not args.toolkit_dir and not args.windows_signer
            and os.environ.get('BKPT_STUDIO_PREPARE_SIGNING') != '1'):
        return editor_sources(ROOT, args.source_archive)
    if args.source_archive:
        raise ValueError('Source archives are for unsigned editor-only builds')
    return release_sources(ROOT)


def verify_package_sources(snapshot, archive):
    if set(snapshot['sources']) == {'studio_ref'}:
        if editor_sources(ROOT, archive) != snapshot:
            raise ValueError('Editor sources changed during packaging')
    else:
        verify_sources(ROOT, snapshot)


def toolkit_manifest(files):
    """Record only the installed Toolkit files for later component changes."""
    entries = []
    for name, metadata in sorted(files.items()):
        if not re.fullmatch(r'(?:licenses/)?[A-Za-z0-9_][A-Za-z0-9_.-]*', name):
            raise ValueError(f'Unsafe Toolkit installer path: {name}')
        relative = name.replace('/', '\\')
        entries.append(f'{metadata["sha256"]}  {relative}')
    return '\n'.join(entries) + '\n'


def verify_libusb(data):
    """Match the reviewed UCRT64 DLL independently of Authenticode timestamps."""
    image = bytearray(data)
    header = struct.unpack_from('<I', image, 60)[0]
    optional = header + 24
    certificate = optional + 112 + 4 * 8
    start, size = struct.unpack_from('<II', image, certificate)
    if not size or start + size != len(image):
        raise ValueError('Expected the signed Windows x64 libusb DLL')
    image[optional + 64:optional + 68] = bytes(4)
    image[certificate:certificate + 8] = bytes(8)
    if hashlib.sha256(image[:start]).hexdigest() != '533b25de0f6d6de420d28fb0484849d9f1c0f2bc0dea81fe2ee3e0a1e3bf1efa':
        raise ValueError('Changed libusb DLL requires a matching source and recipe review')


def mpl_dependencies(editor, domain):
    count = re.search(r'^\* Mozilla Public License 2\.0 \((\d+)\)', editor, re.M)
    packages = []
    for section in editor.split('#### Mozilla Public License 2.0\n')[1:]:
        used_by = section.partition('##### Used by:\n\n')[2].partition('\n\n')[0]
        packages.extend(re.findall(r'^\* \[([\w.-]+) ([\w.+-]+)\]', used_by, re.M))
    if not count or len(packages) != int(count[1]) or not packages:
        raise ValueError('Review the MPL entries in the editor credits')
    sections = re.findall(r'<h3 id="MPL-2.0">.*?</ul>', domain, re.S)
    helpers = re.findall(r'data-package="([\w.-]+)@([\w.+-]+)"', ''.join(sections))
    if not helpers or 'data-package="probe-rs@0.32.0"' not in domain:
        raise ValueError('Review the domain helper target and MPL notices')
    return sorted(set(packages + helpers))


def additional_sources(credits, tools, destination, scratch):
    """Prepare signed-distribution sources before committing the candidate."""
    verify_libusb((tools / 'libusb-1.0.dll').read_bytes())
    inputs = ROOT.parent / 'BKPT-Toolkit/tools/studio-sources'
    if (digest(inputs / 'libusb-1.0.28.tar.bz2') != '966bb0d231f94a474eaae2e67da5ec844d3527a1f386456394ff432580634b29'
            or digest(inputs / 'PKGBUILD') != 'd7a5920d4000c0499914100f469e65bbd19abc2265ecf8339cf9bfc4356a0418'):
        raise ValueError('Unexpected libusb source or build recipe')
    packages = mpl_dependencies(credits.read_text(encoding='utf-8'),
                                (tools / 'LICENSE-DOMAIN-DEPENDENCIES.html').read_text(encoding='utf-8'))
    locks = {}
    for repo in (ROOT, ROOT.parent / 'ViewAlyzer-RS', ROOT.parent / 'BKPT-Toolkit'):
        for entry in tomllib.loads((repo / 'Cargo.lock').read_text(encoding='utf-8'))['package']:
            if entry.get('source') == 'registry+https://github.com/rust-lang/crates.io-index':
                key = entry['name'], entry['version']
                if locks.setdefault(key, entry['checksum']) != entry['checksum']:
                    raise ValueError(f'Conflicting Cargo.lock checksums for {key}')
    cache = Path(os.environ.get('CARGO_HOME', Path.home() / '.cargo')) / 'registry/cache'
    sources = ['See libusb/README.txt for build and replacement instructions.',
               'Extract MPL-2.0/*.crate with tar -xzf followed by the filename.', '']
    files = {'libusb/' + name: inputs / name for name in
             ('libusb-1.0.28.tar.bz2', 'COPYING', 'PKGBUILD', 'MSYS2-LICENSE', 'MSYS2-BUILDINFO', 'README.txt')}
    files['MPL-2.0/LICENSE.txt'] = inputs / 'MPL-2.0.txt'
    files['rtt-target-LICENSE.txt'] = tools / 'licenses/rtt-target-LICENSE.txt'
    for name, version in packages:
        checksum = locks.get((name, version))
        if not checksum:
            raise ValueError(f'No locked crates.io source for {name} {version}')
        filename = f'{name}-{version}.crate'
        url = f'https://static.crates.io/crates/{name}/{filename}'
        source = next((p for p in cache.glob(f'*/{filename}') if digest(p) == checksum), None)
        if source is None:
            source = scratch / filename
            download(url, source, checksum)
        files[f'MPL-2.0/{filename}'] = source
        sources.append(url)
    with zipfile.ZipFile(destination, 'w', zipfile.ZIP_DEFLATED) as archive:
        for name, path in sorted(files.items()):
            archive.write(path, name)
        archive.writestr('SOURCES.txt', '\n'.join(sources) + '\n')


def write_editor_zip(payload, destination, info):
    """Reuse the same signed binaries without distributing optional programs."""
    files = {name: data for name, data in info['files'].items()
             if name != 'BUILD-INFO.json' and not name.startswith('resources/bins/')}
    editor = dict(info, files=files, toolkit=None)
    editor.pop('optional_viewalyzer_setup', None)
    with zipfile.ZipFile(destination, 'w', zipfile.ZIP_DEFLATED) as archive:
        for name in sorted(files):
            archive.write(payload / name, name)
        archive.writestr('BUILD-INFO.json', json.dumps(editor, indent=2) + '\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--target-dir', type=Path, required=True)
    parser.add_argument('--toolkit-dir', type=Path)
    parser.add_argument('--viewalyzer-installer', type=Path)
    parser.add_argument('--source-archive', type=Path)
    parser.add_argument('--auto-toolkit', action='store_true', help='refresh a package from the release sources when needed')
    parser.add_argument('--windows-signer', type=Path)
    parser.add_argument('--inno-compiler', type=Path, required=True)
    parser.add_argument('--unsigned', action='store_true')
    parser.add_argument('--stable', action='store_true')
    parser.add_argument('--skip-build', action='store_true')
    parser.add_argument('--profile', choices=['release', 'release-fast'], default='release')
    args = parser.parse_args()
    if sys.platform != 'win32':
        parser.error('This entry point packages Windows x64 only')
    if not args.unsigned and not args.windows_signer:
        parser.error('Provide --windows-signer, or use --unsigned for an unsigned rebuild')
    output = args.out.resolve()
    target_dir = args.target_dir.resolve()
    validate_directories(output, target_dir)
    if args.source_archive:
        args.source_archive = args.source_archive.resolve()
    snapshot = package_sources(args)
    if os.environ.get('BKPT_STUDIO_PREPARE_SIGNING') == '1':
        if (not args.unsigned or not args.stable or args.toolkit_dir or args.windows_signer
                or args.viewalyzer_installer or args.skip_build or args.source_archive):
            parser.error('Signing preparation requires the stable standalone editor build')
        with candidate_lock():
            assemble(args, None, target_dir, snapshot)
        print('Editor verified and stamped for signed packaging.')
        return
    with candidate_output(output) as working:
        assemble(args, working, target_dir, snapshot)
    print(f'Windows package created in {output}')


def assemble(args, output, target_dir, snapshot):
    companion = None
    if args.toolkit_dir:
        args.toolkit_dir = prepare_toolkit(ROOT, snapshot, preferred=args.toolkit_dir.resolve(),
                                           explicit=not args.auto_toolkit, signer=args.windows_signer,
                                           check_signatures=verify_signatures if args.windows_signer else None)
    toolkit_info = verify_toolkit(args.toolkit_dir) if args.toolkit_dir else None
    if args.viewalyzer_installer:
        if not toolkit_info:
            raise ValueError('Optional ViewAlyzer setup requires the Toolkit distribution')
        companion = viewalyzer_setup(args.viewalyzer_installer, not args.unsigned,
                                     terms_hash=digest(args.toolkit_dir / 'licenses/BKPT-TOOLS-EULA.txt'))
    if args.toolkit_dir:
        verify_sources(ROOT, snapshot)
    revision = snapshot['sources']['studio_ref']['sha']
    version = studio_version()
    channel = tomllib.loads((ROOT / 'rust-toolchain.toml').read_text(encoding='utf-8'))['toolchain']['channel']
    cargo = ['cargo', f'+{channel}']
    if output is not None:
        output.mkdir(parents=True, exist_ok=True)
        if any(output.iterdir()):
            raise ValueError('Use an empty output directory to avoid mixing candidates')
    metadata = run([*cargo, 'metadata', '--locked', '--no-deps', '--format-version', '1'], capture=True)
    subprocess.run([sys.executable, str(ROOT / 'script/check-bkpt-boundary.py')],
                   input=metadata, text=True, encoding='utf-8', check=True)
    stamp_path = target_dir / f'bkpt-package-{args.profile}.json'
    binaries = target_dir / args.profile
    depfile = binaries / 'bkpt-analyzed-studio.d'
    runtime_names = ('bkpt-analyzed-studio.exe', 'cli.exe', 'conpty.dll', 'OpenConsole.exe')
    source_name = f'BKPT-Analyzed-Studio-{version}-{revision[:12]}-source.tar.gz'
    supplement = source_name.replace('-source.tar.gz', '-additional-sources.zip')
    if args.skip_build:
        for name in runtime_names:
            if not (binaries / name).is_file():
                raise ValueError(f'Missing runtime file: {binaries / name}')
        stamp = json.loads(stamp_path.read_text(encoding='utf-8'))
        if stamp.get('studio_version') != version:
            raise ValueError('Existing editor version differs from Studio release')
        if stamp.get('release_sources') != snapshot['sources']:
            raise ValueError('Existing editor build does not match the selected package sources')
        if stamp.get('depfile_sha256') != digest(depfile):
            raise ValueError('Existing editor dependency list differs from the release build stamp')
        verify_build_stamp(stamp, revision, args.profile, ROOT / 'assets/licenses.md',
                           {name: binaries / name for name in runtime_names}, stable=args.stable)
    else:
        fxc = os.environ.get('GPUI_FXC_PATH') or shutil.which('fxc.exe')
        if not fxc or not Path(fxc).is_file():
            raise ValueError('Install the Windows SDK shader compiler or set GPUI_FXC_PATH to fxc.exe')
        notices = generate_notices(cargo)
    if toolkit_info and not args.unsigned:
        with payload_workspace(output) as scratch:
            additional_sources(ROOT / 'assets/licenses.md', args.toolkit_dir, output / supplement, scratch)
    if not args.skip_build:
        # Upstream's where.exe fallback joins multiple SDK matches into one invalid path.
        env = release_environment(target_dir, revision, version, fxc, stable=args.stable)
        env['BKPT_STUDIO_VERSION'] = version
        run([*cargo, 'build', '--locked', '--profile', args.profile,
             '--config', 'profile.release.debug-assertions=false',
             '--config', 'profile.release-fast.debug-assertions=false',
             '-p', 'zed', '--bin', 'bkpt-analyzed-studio',
             '-p', 'cli', '--bin', 'cli'], env=env)
        stamp = {'studio_version': version, 'revision': revision, 'release_sources': snapshot['sources'], 'profile': args.profile,
                 'stable': args.stable, 'debug_assertions': False,
                 'licenses_sha256': digest(notices), 'depfile_sha256': digest(depfile),
                 'fxc_sha256': digest(Path(fxc)),
                 'rustc': run(['rustc', f'+{channel}', '--version'], capture=True),
                 'cargo_about': run([*studio_about(cargo, os.environ), '--version'], capture=True),
                 'binaries': {name: digest(binaries / name) for name in runtime_names}}
    verify_compiled_views(ROOT, depfile)
    verify_package_sources(snapshot, args.source_archive)
    if not args.skip_build:
        stamp_path.write_text(json.dumps(stamp, indent=2) + '\n', encoding='utf-8')
    for name in runtime_names:
        if not (binaries / name).is_file():
            raise ValueError(f'Missing runtime file: {binaries / name}')
    verify_release_actions(binaries / 'bkpt-analyzed-studio.exe')
    if output is None:
        return
    if args.source_archive:
        copy_file(args.source_archive, output / source_name)
        if digest(output / source_name) != snapshot['sources']['studio_ref']['archive_sha256']:
            raise ValueError('Source archive changed during packaging')
    else:
        run(['git', 'archive', '--format=tar.gz', '--prefix=BKPT-Analyzed-Studio/',
             f'--output={output / source_name}', revision])
    source_hash = digest(output / source_name)
    with payload_workspace(output) as temporary:
        payload = temporary / 'payload'
        payload.mkdir()
        copy_file(binaries / 'bkpt-analyzed-studio.exe', payload / 'bkpt-analyzed-studio.exe')
        copy_file(binaries / 'cli.exe', payload / 'bin/bkpt-studio.exe')
        # Zed's internal SSH/askpass resolver requires this compatibility name.
        copy_file(binaries / 'cli.exe', payload / 'bin/zed.exe')
        copy_file(binaries / 'conpty.dll', payload / 'conpty.dll')
        copy_file(binaries / 'OpenConsole.exe', payload / 'x64/OpenConsole.exe')
        copy_file(binaries / 'OpenConsole.exe', payload / 'OpenConsole.exe')
        copy_file(ROOT / 'assets/licenses.md', payload / 'licenses/THIRD-PARTY.md')
        for name in ('LICENSE-GPL', 'LICENSE-APACHE'):
            copy_file(ROOT / name, payload / 'licenses' / name)
        for name in ('windows-console-LICENSE.txt', 'windows-console-NOTICE.txt'):
            copy_file(ROOT / 'script/licenses' / name, payload / 'licenses' / name)
        copy_file(RESOURCES / 'bkpt-component-licenses.txt', payload / 'licenses/COMPONENT-LICENSES.txt')
        (payload / 'SOURCE.txt').write_text(
            f'BKPT_STUDIO_VERSION={version}\nEditor source revision: {revision}\nMatching source archive: {source_name}\n'
            f'Source SHA-256: {source_hash}\n'
            'The archive is supplied alongside this distribution. See DEVELOPMENT.md and\n'
            'build_app.py for build instructions. The compiled ViewAlyzer view sources\n'
            'and their embedded SVGs are included under vendor/viewalyzer/.\n'
            'The source archive contains the editor, not separately licensed Toolkit implementations.\n',
            encoding='utf-8')
        if toolkit_info and not args.unsigned:
            with (payload / 'SOURCE.txt').open('a', encoding='utf-8') as notice:
                notice.write(f'Additional sources: {supplement}\n'
                             f'Additional SHA-256: {digest(output / supplement)}\n'
                             'Look beside the editor source download for MPL sources and the matching Windows\n'
                             'libusb source, build recipe and replacement instructions for optional Toolkit.\n')
        conpty_zip = temporary / 'conpty.zip'
        download(CONPTY_URL, conpty_zip, CONPTY_SHA256)
        with zipfile.ZipFile(conpty_zip) as archive:
            for name, member in (('conpty.dll', 'runtimes/win-x64/native/conpty.dll'),
                                 ('OpenConsole.exe', 'build/native/runtimes/x64/OpenConsole.exe')):
                if digest(binaries / name) != hashlib.sha256(archive.read(member)).hexdigest():
                    raise ValueError(f'Build runtime differs from the pinned Console package: {name}')
        if not args.unsigned:
            run([sys.executable, args.windows_signer.resolve(), 'sign', payload])
        if args.toolkit_dir:
            if verify_toolkit(args.toolkit_dir) != toolkit_info:
                raise ValueError('Toolkit package changed while building the editor')
            toolkit_info = stage_studio_tools(args.toolkit_dir, payload / 'resources/bins')
            if verify_toolkit(payload / 'resources/bins') != toolkit_info:
                raise ValueError('Installed Toolkit inventory mismatch')
        if not args.unsigned:
            verify_signatures(payload)
        info = {'kind': STABLE_KIND if args.stable else CANDIDATE_KIND, 'version': version,
                'editor': stamp, 'toolkit': toolkit_info, 'signed': not args.unsigned,
                'conpty': {'url': CONPTY_URL, 'archive_sha256': digest(conpty_zip)},
                'source_archive': source_name, 'source_sha256': source_hash,
                'files': inventory(payload)}
        if companion:
            info['optional_viewalyzer_setup'] = companion
        (payload / 'BUILD-INFO.json').write_text(json.dumps(info, indent=2) + '\n', encoding='utf-8')
        suffix = ('-stable' if args.stable else '') + ('-unsigned' if args.unsigned else '')
        definitions = {'Version': version, 'OutputDir': output, 'Payload': payload,
                       'SourceRoot': ROOT, 'PackageSuffix': suffix,
                       'Stable': '1' if args.stable else '0', 'SignedBuild': '0' if args.unsigned else '1',
                       'IncludeToolkit': '1' if args.toolkit_dir else '0'}
        if companion:
            setup = temporary / 'ViewAlyzer-Setup.exe'
            shutil.copyfile(args.viewalyzer_installer, setup)
            if digest(setup) != companion['sha256']:
                raise ValueError('ViewAlyzer installer changed during packaging')
            definitions.update(ViewAlyzerSetup=setup, ViewAlyzerVersion=companion['version'],
                               ViewAlyzerProtocol=companion['protocol'],
                               ViewAlyzerCliHash=companion['cli_sha256'])
        if toolkit_info:
            manifest = temporary / 'TOOLKIT-SHA256SUMS'
            manifest.write_text(toolkit_manifest(inventory(payload / 'resources/bins')), encoding='ascii')
            definitions['ToolkitManifest'] = manifest
        command = [args.inno_compiler.resolve(), *[f'/D{key}={value}' for key, value in definitions.items()]]
        if not args.unsigned:
            # Inno substitutes $f with its quoted setup/uninstaller filename.
            signer = f'$q{sys.executable}$q $q{args.windows_signer.resolve()}$q sign $f'
            command.append('/Sbkpt=' + signer)
        command.append(RESOURCES / 'bkpt.iss')
        verify_package_sources(snapshot, args.source_archive)
        run(command)
        installer = output / f'BKPT-Analyzed-Studio-{version}-windows-x64{suffix}.exe'
        if not args.unsigned:
            verify_signatures(installer)
        shutil.copy2(payload / 'BUILD-INFO.json', output / 'BUILD-INFO.json')
        with zipfile.ZipFile(output / f'BKPT-Analyzed-Studio-{version}-windows-x64{suffix}.zip', 'w', zipfile.ZIP_DEFLATED) as archive:
            for name in sorted(inventory(payload)):
                archive.write(payload / name, name)
        if toolkit_info:
            write_editor_zip(payload, output / f'BKPT-Analyzed-Studio-{version}-windows-x64{suffix}-editor.zip', info)
    files = sorted(path for path in output.iterdir() if path.is_file() and path.name != 'SHA256SUMS')
    (output / 'SHA256SUMS').write_text(''.join(f'{digest(path)}  {path.name}\n' for path in files), encoding='utf-8')
    verify_package_sources(snapshot, args.source_archive)


if __name__ == '__main__':
    main()
