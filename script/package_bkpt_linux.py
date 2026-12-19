# SPDX-License-Identifier: GPL-3.0-or-later
"""Linux x86_64 packaging for build_app.py dist."""
import fcntl
import hashlib
import html
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import urllib.request
import zipfile

from studio_sources import (studio_about, studio_version, stage_studio_tools, editor_sources, prepare_toolkit, release_sources,
                            verify_compiled_views, verify_inventory, verify_sources)

RUNTIME_SHA = '2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d'
TERMS_SHA = 'e5b4b3d622e184e103cfa04c777b88c1eadb16f1e1012bf1aca420c3ff3ff79d'
SCRIPT = Path(__file__).resolve().parent
TARGET = 'x86_64-unknown-linux-gnu'


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def credits(root, dependencies):
    pieces = [(root / path).read_text(encoding='utf-8') for path in (
        'crates/zed/resources/windows/bkpt-component-licenses.txt',
        'assets/themes/LICENSES', 'assets/icons/LICENSES',
        'assets/fonts/ibm-plex-sans/license.txt', 'assets/fonts/lilex/OFL.txt')]
    pieces.append(html.unescape(dependencies.read_text(encoding='utf-8')))
    return '\n\n'.join(pieces)


def build(root, target, profile, env, revision, stable, triple=TARGET):
    version = studio_version()
    channel = 'stable' if stable else 'dev'
    env = dict(env, CARGO_TARGET_DIR=str(target), RELEASE_CHANNEL=channel, ZED_RELEASE_CHANNEL=channel,
               RELEASE_VERSION=version, ZED_COMMIT_SHA=revision,
               ZED_UPDATE_EXPLANATION='Automatic updates are disabled. Install BKPT Studio updates manually.')
    env.pop('BKPT_LOCAL_CANDIDATE' if stable else 'BKPT_STABLE', None)
    env['BKPT_STABLE' if stable else 'BKPT_LOCAL_CANDIDATE'] = '1'
    if any('RUSTFLAGS' in key.upper() and value for key, value in env.items()):
        raise ValueError('Unset environment RUSTFLAGS overrides before packaging')
    rust = tomllib.loads((root / 'rust-toolchain.toml').read_text())['toolchain']['channel']
    env['BKPT_STUDIO_VERSION'] = version
    cargo = ['cargo', '+' + rust]
    metadata = subprocess.check_output([*cargo, 'metadata', '--locked', '--no-deps', '--format-version', '1'],
                                       cwd=root, env=env)
    subprocess.run([sys.executable, '-B', 'script/check-bkpt-boundary.py'], input=metadata,
                   cwd=root, env=env, check=True)
    about = studio_about(cargo, env)
    if subprocess.check_output([*about, '--version'], cwd=root, env=env).strip() != b'cargo-about 0.8.2':
        raise ValueError('Studio packaging requires cargo-about 0.8.2')
    deps = target / 'linux-dependencies.md'
    subprocess.run([*about, 'generate', '--locked', '--fail', '--target', triple,
                    '-c', 'script/licenses/zed-licenses.toml', 'script/licenses/template.md.hbs', '-o', deps],
                   cwd=root, env=env, check=True)
    notices = root / 'assets/licenses.md'
    if notices.resolve() != notices:
        raise ValueError('Expected assets/licenses.md inside Studio')
    previous = notices.read_bytes() if notices.is_file() else None
    try:
        notices.write_text(credits(root, deps), encoding='utf-8')
        subprocess.run([*cargo, 'build', '--locked', '--profile', profile,
                        '--config', 'profile.release.debug-assertions=false',
                        '--config', 'profile.release-fast.debug-assertions=false',
                        '--features', 'cli/no-bundled-uninstall',
                        '-p', 'zed', '--bin', 'bkpt-analyzed-studio', '-p', 'cli', '--bin', 'cli'],
                       cwd=root, env=env, check=True)
        verify_compiled_views(root, target / profile / 'bkpt-analyzed-studio.d')
        shutil.copyfile(notices, target / 'linux-credits.md')
    finally:
        if previous is None:
            notices.unlink(missing_ok=True)
        else:
            notices.write_bytes(previous)
    return version


def runtime(target):
    path = target / 'runtime-20251108-x86_64'
    if not path.exists():
        url = 'https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64'
        with urllib.request.urlopen(url, timeout=60) as response:
            data = response.read()
        if hashlib.sha256(data).hexdigest() != RUNTIME_SHA:
            raise ValueError('AppImage runtime changed upstream. Review the new runtime before updating the pin.')
        path.write_bytes(data)
    if digest(path) != RUNTIME_SHA:
        raise ValueError(f'Unrecognized AppImage runtime at {path}')
    return path


def image(app, destination, loader):
    filesystem = destination.with_suffix('.squashfs')
    subprocess.run(['mksquashfs', app, filesystem, '-noappend', '-all-root', '-no-progress',
                    '-quiet', '-comp', 'zstd', '-processors', '4'], check=True)
    with destination.open('xb') as output:
        for path in (loader, filesystem):
            with path.open('rb') as source:
                shutil.copyfileobj(source, output)
    filesystem.unlink()
    destination.chmod(0o755)
    result = subprocess.check_output([destination, '--version'], text=True, timeout=30)
    if 'libexec/zed-editor' not in result:
        raise ValueError(f'CLI did not resolve the packaged editor: {result}')
    if (app / 'toolkit').exists():
        terms = subprocess.check_output([destination, '--bkpt-terms'], timeout=15)
        if hashlib.sha256(terms).hexdigest() != TERMS_SHA:
            raise ValueError('Packaged agreement differs from the approved copy')


def check_libraries(binary):
    deps = subprocess.run(['ldd', binary], text=True, capture_output=True)
    if 'not found' in deps.stdout or (deps.returncode and 'not a dynamic executable' not in deps.stderr):
        raise ValueError(f'Unresolved library in {binary.name}: {deps.stdout}{deps.stderr}')


def desktop_files(root, app, stable):
    # Match ReleaseChannel::app_id for Wayland and the X11 WM_CLASS.
    app_id = 'com.bkptlabs.AnalyzedStudio' if stable else 'com.bkptlabs.StudioZed.Candidate'
    name = 'BKPT Analyzed Studio' if stable else 'BKPT Analyzed Studio (Local Candidate)'
    shutil.copyfile(root / 'crates/zed/resources/bkpt-app-icon.png', app / f'{app_id}.png')
    (app / '.DirIcon').symlink_to(f'{app_id}.png')
    (app / f'{app_id}.desktop').write_text(
        f'[Desktop Entry]\nType=Application\nName={name}\n'
        f'Exec=AppRun %F\nIcon={app_id}\nStartupWMClass={app_id}\n'
        'Categories=Development;IDE;\nTerminal=false\n')


def editor_app(root, app, target, profile, source_name, info, stable):
    app.mkdir()
    (app / 'usr/bin').mkdir(parents=True)
    (app / 'usr/libexec').mkdir()
    (app / 'licenses').mkdir()
    for name in ('LICENSE-GPL', 'LICENSE-APACHE'):
        shutil.copyfile(root / name, app / 'licenses' / name)
    shutil.copyfile(target / 'linux-credits.md', app / 'licenses/THIRD-PARTY.md')
    (app / 'SOURCE.txt').write_text(source_name + '\n' + info['source_sha256'] + '\nBKPT_STUDIO_VERSION=' + info['version'] + '\n')
    (app / 'BUILD-INFO.json').write_text(json.dumps(info, indent=2) + '\n')
    for name, dest in [('cli', 'usr/bin/bkpt-studio'), ('bkpt-analyzed-studio', 'usr/libexec/zed-editor')]:
        subprocess.run(['strip', '--strip-unneeded', '-o', app / dest, target / profile / name], check=True)
        (app / dest).chmod(0o755)
        check_libraries(app / dest)
    if b'--uninstall' in subprocess.check_output([app / 'usr/bin/bkpt-studio', '--help'], timeout=10):
        raise ValueError('Disable the upstream uninstaller in the packaged CLI')
    result = subprocess.check_output([app / 'usr/libexec/zed-editor', '--dump-all-actions'], timeout=45)
    actions = {row['name'] for row in json.loads(result)['actions']}
    if 'bkpt::OpenSetup' not in actions or actions & {
            'bkpt::TogglePerformance', 'bkpt::ResetPerformance', 'bkpt::CopyPerformance'}:
        raise ValueError('Unexpected Studio release action set')
    desktop_files(root, app, stable)
    shutil.copyfile(SCRIPT / 'bkpt-AppRun', app / 'AppRun')
    (app / 'AppRun').chmod(0o755)


def add_tools(app, toolkit, licenses, firmware, inventory):
    info = json.loads((toolkit / 'BUILD-INFO.json').read_bytes())
    if (info['os'], info['arch']) != ('linux', 'x64'):
        raise ValueError('Expected Linux x64 Toolkit')
    verify_inventory(toolkit, info)
    # The editor resolves services relative to its actual executable. A second
    # path isolates the opt-in payload. SquashFS stores identical blocks once.
    full = app / 'toolkit'
    shutil.copytree(app / 'usr', full)
    resources = full / 'libexec/resources'
    bins = resources / 'bins'
    stage_studio_tools(toolkit, bins)
    for name in ('BKPT-TOOLS-EULA.txt', 'rtt-target-LICENSE.txt', 'libusb-LGPL-2.1.txt'):
        dest = resources / 'licenses' / name
        if not dest.exists():
            dest.parent.mkdir(exist_ok=True)
            bundled = bins / 'licenses' / name
            shutil.copyfile(bundled if bundled.exists() else licenses / name, dest)
    if digest(resources / 'licenses/BKPT-TOOLS-EULA.txt') != TERMS_SHA:
        raise ValueError('Unrecognized Toolkit terms')
    if firmware:
        manifest, files = inventory(firmware)
        for relative, source in {**files, Path('bundle.json'): manifest}.items():
            dest = resources / 'firmware' / relative
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, dest)
        inventory(resources / 'firmware')
    for binary in (path for path in bins.iterdir() if path.is_file() and os.access(path, os.X_OK)):
        with binary.open('rb') as stream:
            if stream.read(4) != b'\x7fELF':
                continue
        check_libraries(binary)
    if not subprocess.check_output([bins / 'bkpt', 'guide'], timeout=20).startswith(b'# bkpt guide'):
        raise ValueError('Toolkit guide unavailable')
    shutil.copyfile(SCRIPT / 'bkpt-setup-usb', app / 'setup-usb')
    (app / 'setup-usb').chmod(0o755)


def add_viewalyzer(root, app, stage, revision):
    wire = (root / 'vendor/viewalyzer/va-view-data/src/wire.rs').read_text()
    if not re.search(r'^pub const VERSION: u32 = 4;$', wire, re.M):
        raise ValueError('Update the ViewAlyzer inspection registration for this Studio protocol')
    repo = root.parent / 'ViewAlyzer-RS'
    # Take only the independent application's release files. Never copy a
    # developer's entire distribution folder or a symlink into their checkout.
    payload = app / 'viewalyzer'
    payload.mkdir()
    for name in ('viewalyzer', 'viewalyzer-cli', 'Documentation.html', 'RELEASE_NOTES.md',
                 'Legal', 'domains'):
        source = stage / name
        if source.is_symlink() or any(path.is_symlink() for path in source.rglob('*')):
            raise ValueError(f'Unexpected symlink in ViewAlyzer package: {source}')
        if name in ('Legal', 'domains'):
            shutil.copytree(source, payload / name)
        else:
            shutil.copy2(source, payload / name)
    legal = payload / 'Legal'
    if (digest(legal / 'licenses/BKPT-TOOLS-EULA.txt') != TERMS_SHA
            or not (legal / 'THIRD_PARTY_NOTICES.md').is_file()
            or not (legal / 'THIRD_PARTY_LICENSES.html').is_file()):
        raise ValueError('Missing ViewAlyzer notices or unrecognized agreement')
    subprocess.run([sys.executable, '-B', repo / 'tools/prepare_legal.py', '--verify', legal], check=True)
    def hashes(directory):
        return {path.relative_to(directory).as_posix(): digest(path)
                for path in directory.rglob('*') if path.is_file()}
    if (hashes(repo / 'domains') != hashes(payload / 'domains')
            or digest(repo / 'packaging/Documentation.html') != digest(payload / 'Documentation.html')
            or any(digest(repo / path.relative_to(legal)) != digest(path)
                   for path in legal.rglob('*') if path.is_file() and path.name != 'THIRD_PARTY_LICENSES.html')):
        raise ValueError('ViewAlyzer package differs from the release checkout')
    release = None
    for name in ('viewalyzer', 'viewalyzer-cli'):
        binary = payload / name
        check_libraries(binary)
        version = json.loads(subprocess.check_output([binary, '--headless', 'version', '--json'], timeout=15))
        if (version.get('app') != 'ViewAlyzer' or version.get('core') != 'rust'
                or version.get('edition') != 'full' or version.get('dev_keys') is not False
                or version.get('git_sha') != revision[:12] or not version.get('version')):
            raise ValueError(f'Unexpected ViewAlyzer release identity for {name}')
        if release and version['version'] != release:
            raise ValueError('Mismatched ViewAlyzer versions')
        release = version['version']
    hello = {'id': 1, 'command': {'op': 'hello', 'min_version': 4, 'max_version': 4}}
    reply = subprocess.check_output([payload / 'viewalyzer-cli', '--headless', 'inspect'],
                                    text=True, input=json.dumps(hello) + '\n', timeout=10)
    if json.loads(reply) != {'id': 1, 'result': {'Ok': {'kind': 'hello', 'version': 4}}}:
        raise ValueError('ViewAlyzer inspection protocol 4 required')
    shutil.copyfile(SCRIPT / 'bkpt-setup-viewalyzer', app / 'setup-viewalyzer')
    (app / 'setup-viewalyzer').chmod(0o755)
    (payload / 'release-version').write_text(release + '\n')
    record = {'version': release, 'inspection_protocol': 4, 'sha256': hashes(payload)}
    (payload / 'release-id').write_text(hashlib.sha256(json.dumps(record, sort_keys=True).encode()).hexdigest() + '\n')
    return record


def additional_sources(root, toolkit, target, destination, viewalyzer=None):
    credits = (target / 'linux-credits.md').read_text(encoding='utf-8')
    packages = set()
    for section in credits.split('#### Mozilla Public License 2.0\n')[1:]:
        users = section.partition('##### Used by:\n\n')[2].partition('\n\n')[0]
        packages.update(re.findall(r'^\* \[([\w.-]+) ([\w.+-]+)\]', users, re.M))
    notices = list(toolkit.glob('LICENSE-*DEPENDENCIES.html')) if toolkit else []
    if viewalyzer:
        notices.append(viewalyzer / 'Legal/THIRD_PARTY_LICENSES.html')
    for notice in notices:
        for section in re.findall(r'<h3 id="MPL-2.0">.*?</ul>', notice.read_text(encoding='utf-8'), re.S):
            packages.update(re.findall(r'data-package="([\w.-]+)@([\w.+-]+)"', section))
    if not packages:
        raise ValueError('Review the MPL sources in the dependency notices')
    locks = {}
    repos = [root]
    if toolkit:
        repos.extend([root.parent / 'BKPT-Toolkit', root.parent / 'ViewAlyzer-RS',
                      root.parent / 'BKPT-Toolkit/crates/bkpt-firmware'])
    for repo in repos:
        for entry in tomllib.loads((repo / 'Cargo.lock').read_text())['package']:
            if entry.get('source') == 'registry+https://github.com/rust-lang/crates.io-index':
                locks[entry['name'], entry['version']] = entry['checksum']
    cache = Path(os.environ.get('CARGO_HOME', Path.home() / '.cargo')) / 'registry/cache'
    with zipfile.ZipFile(destination, 'x', zipfile.ZIP_DEFLATED) as archive:
        for name, version in sorted(packages):
            filename = f'{name}-{version}.crate'
            source = next((path for path in cache.glob('*/' + filename)
                           if digest(path) == locks.get((name, version))), None)
            if not source:
                raise ValueError(f'Missing verified dependency source: {filename}')
            archive.write(source, 'MPL-2.0/' + filename)
        if toolkit:
            archive.write(root.parent / 'BKPT-Toolkit/tools/studio-sources/MPL-2.0.txt', 'MPL-2.0/LICENSE.txt')
        scripts = ('package_bkpt_linux.py', 'package_bkpt_mac.py') if sys.platform == 'darwin' else (
            'bkpt-AppRun', 'bkpt-setup-usb', 'bkpt-setup-viewalyzer', 'package_bkpt_linux.py')
        for name in scripts:
            archive.write(SCRIPT / name, 'script/' + name)
        for name in ('build_app.py', 'studio_sources.py'):
            archive.write(SCRIPT.parent / name, name)


def check_output(path, kind='bkpt-linux-appimage-v1'):
    if path.is_symlink() or (path.exists() and not path.is_dir()):
        raise ValueError(f'Expected a package directory: {path}')
    if not path.exists() or not any(path.iterdir()):
        return
    stamp = path / 'BUILD-INFO.json'
    sums = path / 'SHA256SUMS'
    if (any(p.is_symlink() or not p.is_file() for p in path.iterdir())
            or not stamp.is_file() or not sums.is_file()
            or json.loads(stamp.read_bytes()).get('package_kind') != kind
            or sums.read_text() != checksums(path)):
        raise ValueError(f'Existing files at {path} are not an unmodified {kind} candidate. Use --out DIR.')


def checksums(path):
    return ''.join(f'{digest(file)}  {file.name}\n' for file in sorted(path.iterdir())
                   if file.name != 'SHA256SUMS')


def assemble(root, stage, target, profile, version, snapshot, toolkit, firmware, inventory, archive=None,
             viewalyzer=None, *, stable):
    revision = snapshot['sources']['studio_ref']['sha']
    base = f'BKPT-Analyzed-Studio-{version}-{revision[:12]}'
    source = stage / f'{base}-source.tar.gz'
    if archive:
        shutil.copyfile(archive, source)
    else:
        subprocess.run(['git', 'archive', '--format=tar.gz', '--prefix=BKPT-Analyzed-Studio/',
                        '-o', source, revision], cwd=root, check=True)
    info = dict(snapshot, package_kind='bkpt-linux-appimage-v1', profile=profile,
                version=version, target=TARGET, runtime_sha256=RUNTIME_SHA, source_sha256=digest(source))
    loader = runtime(target)
    with tempfile.TemporaryDirectory(dir=target, prefix='AppDir-') as work:
        app = Path(work) / 'BKPT.AppDir'
        editor_app(root, app, target, profile, source.name, info, stable)
        image(app, stage / f'{base}-editor-x86_64.AppImage', loader)
        if toolkit:
            add_tools(app, toolkit, root.parent / 'BKPT-Toolkit/licenses', firmware, inventory)
            if viewalyzer:
                info['viewalyzer'] = add_viewalyzer(root, app, viewalyzer, snapshot['sources']['app_ref']['sha'])
            info['toolkit_manifest_sha256'] = digest(app / 'toolkit/libexec/resources/bins/BUILD-INFO.json')
            info['firmware_bundle'] = digest(firmware / 'bundle.json') if firmware else None
            (app / 'BUILD-INFO.json').write_text(json.dumps(info, indent=2) + '\n')
            image(app, stage / f'{base}-x86_64.AppImage', loader)
        additional_sources(root, toolkit, target, stage / f'{base}-additional-sources.zip',
                           app / 'viewalyzer' if viewalyzer else None)
    (stage / 'BUILD-INFO.json').write_text(json.dumps(info, indent=2) + '\n')
    (stage / 'SHA256SUMS').write_text(checksums(stage))


def package(root, args, env, toolkit, firmware, inventory):
    viewalyzer = None
    if not args.editor_only and not args.without_viewalyzer:
        viewalyzer = (args.viewalyzer_package or Path(env.get('BKPT_VIEWALYZER_PACKAGE')
                       or root.parent / 'ViewAlyzer-RS/dist/linux/stage')).expanduser().resolve()
        if not (viewalyzer / 'viewalyzer-cli').is_file():
            raise ValueError(f'Build ViewAlyzer first, supply --viewalyzer-package DIR, or use '
                             f'--without-viewalyzer. Missing release at {viewalyzer}')
    target = (args.target_dir or Path(env['CARGO_TARGET_DIR'])).expanduser().resolve()
    output = Path(os.path.abspath((args.out or root / 'dist/linux/current').expanduser()))
    archive = args.source_archive.expanduser().resolve() if args.source_archive else None
    if (root.is_relative_to(output.resolve()) or target.is_relative_to(output.resolve())
            or output.resolve().is_relative_to(target) or output.resolve() != output
            or (output.is_relative_to(root) and not output.is_relative_to(root / 'dist/linux'))):
        raise ValueError('Keep Linux packages separate from build caches, Windows packages and source')
    output.parent.mkdir(parents=True, exist_ok=True)
    target.mkdir(parents=True, exist_ok=True)
    (root / '.build').mkdir(exist_ok=True)
    with ((output.parent / '.bkpt-linux.lock').open('a') as lock,
          (target / '.bkpt-package.lock').open('a') as cache_lock,
          (root / '.build/linux-candidate.lock').open('a') as source_lock):
        for handle in (lock, cache_lock, source_lock):
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        check_output(output)
        if args.editor_only:
            snapshot = editor_sources(root, archive)
        else:
            snapshot = release_sources(root)
            toolkit = prepare_toolkit(root, snapshot, preferred=toolkit, explicit=bool(args.toolkit_package),
                                      build_cache=target)
        version = build(root, target, args.profile, env, snapshot['sources']['studio_ref']['sha'], args.stable)
        with tempfile.TemporaryDirectory(dir=output.parent, prefix='.bkpt-linux-') as work:
            stage = Path(work) / 'candidate'
            stage.mkdir()
            assemble(root, stage, target, args.profile, version, snapshot, toolkit, firmware, inventory,
                     archive, viewalyzer, stable=args.stable)
            if args.editor_only:
                if editor_sources(root, archive) != snapshot:
                    raise ValueError('Studio sources changed during packaging')
            else:
                verify_sources(root, snapshot)
            check_output(output)
            previous = Path(work) / 'previous'
            if output.exists():
                output.rename(previous)
            try:
                stage.rename(output)
            except OSError:
                if previous.exists():
                    previous.rename(output)
                raise
        print(f'Linux distribution ready in {output}')
