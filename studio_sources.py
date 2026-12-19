#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Resolve the existing Studio release workspace on any supported host."""
from pathlib import Path
import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile


REPOSITORIES = {'studio_ref': 'BKPT-Analyzed', 'toolkit_ref': 'BKPT-Toolkit',
                'app_ref': 'ViewAlyzer-RS'}
VIEW_ROOT = Path('vendor/viewalyzer')
VIEW_CRATES = ('va-view-assets', 'va-view-data', 'va-presentation', 'va-view-session')


def studio_version():
    version = os.environ.get('BKPT_STUDIO_VERSION', '0.1.0')
    if not re.fullmatch(r'(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}', version):
        raise ValueError('BKPT_STUDIO_VERSION must be a three-part release version')
    return version


def studio_about(cargo, env):
    # Cargo may prefer a companion's cargo-about under CARGO_HOME over PATH.
    if directory := env.get('BKPT_STUDIO_ABOUT_BIN'):
        return [Path(directory) / ('cargo-about.exe' if os.name == 'nt' else 'cargo-about'), 'about']
    return [*cargo, 'about']


def stage_studio_tools(package, bins):
    """Keep the standalone distribution intact. Reindex only the installed copy."""
    original = json.loads((package / 'BUILD-INFO.json').read_bytes())
    verify_inventory(package, original)
    shutil.copytree(package, bins, symlinks=True)
    verify_inventory(bins, original)
    files = dict(original['files'])
    for name in original['files']:
        if '/' in name or not (name == 'THIRD-PARTY.txt' or
                               (name.startswith('LICENSE-') and name.endswith(('.txt', '.html')))):
            continue
        relative = 'licenses/' + name
        if (bins / relative).exists():
            raise ValueError(f'Duplicate Studio notice: {relative}')
        (bins / 'licenses').mkdir(exist_ok=True)
        (bins / name).rename(bins / relative)
        files[relative] = files.pop(name)
    for name in ('README.md', 'licenses/THIRD-PARTY.txt'):
        if name in files:
            path = bins / name
            content = path.read_bytes()
            if name == 'README.md':
                content = re.sub(rb'(?<![\w./:-])(LICENSE-[\w.-]+\.(?:txt|html)|THIRD-PARTY\.txt)\b',
                                 rb'licenses/\1', content)
            else:
                content = re.sub(rb'(?<![\w./:-])licenses/', b'./', content)
            path.write_bytes(content)
            files[name] = {'sha256': hashlib.sha256(content).hexdigest(), 'bytes': len(content)}
    staged = dict(original, files=files)
    (bins / 'BUILD-INFO.json').write_text(json.dumps(staged, indent=2) + '\n', encoding='utf-8')
    verify_inventory(bins, staged)
    return staged


def verify_compiled_views(studio, depfile):
    """Check the compiler's file inputs, including files embedded by Rust macros."""
    views = studio / VIEW_ROOT
    permitted = {views / name for name in VIEW_CRATES}
    seen = set()
    companions = [studio.parent / REPOSITORIES[key] for key in ('app_ref', 'toolkit_ref')]
    # Retain the editor boundary for old sibling checkouts without making
    # the hardware repository a build input.
    companions.append(studio.parent / 'BKPT-One')
    rule = depfile.read_text(encoding='utf-8').replace('\\\n', ' ').split(': ', 1)[1]
    for word in re.findall(r'(?:\\ |[^\s])+', rule):
        name = word.replace('\\ ', ' ')
        if name.startswith('\\\\?\\UNC\\'):
            name = '\\\\' + name[8:]
        elif name.startswith('\\\\?\\'):
            name = name[4:]
        path = Path(name)
        resolved = path.resolve()
        if any(path.is_relative_to(repo) or resolved.is_relative_to(repo) for repo in companions):
            raise ValueError(f'Unreviewed companion file in the compiled editor: {resolved}')
        if not (path.is_relative_to(views) or resolved.is_relative_to(views)):
            continue
        for directory in permitted:
            if path.is_relative_to(directory) and resolved.is_relative_to(directory) and resolved.suffix in {'.rs', '.svg'}:
                seen.add(directory)
                break
        else:
            raise ValueError(f'Unreviewed vendored view input in the compiled editor: {resolved}')
    if seen != permitted:
        raise ValueError(f'Compiled editor lacks expected view sources: {permitted - seen}')


def git(repo, *args):
    return subprocess.check_output(['git', '-C', str(repo), *args], text=True).strip()


def verify_checkout(repo, revision):
    if git(repo, 'branch', '--show-current') != 'main':
        raise ValueError(f'{repo}: installers require main. Leave feature work in place and build later.')
    if git(repo, 'status', '--porcelain', '--untracked-files=normal'):
        raise ValueError(f'{repo}: installers require a clean working tree.')
    if git(repo, 'rev-parse', 'HEAD') != revision:
        raise ValueError(f'{repo}: local main differs from GitHub main ({revision[:12]}).')


def fetch_clean_main(repo, name):
    if not (repo / '.git').exists():
        raise ValueError(f'Missing existing release checkout: {repo}')
    origin = git(repo, 'remote', 'get-url', 'origin').removesuffix('/').removesuffix('.git')
    if not re.fullmatch(r'(?:https://github\.com/|git@github\.com:|ssh://git@github\.com/)BKPT-Labs/'
                        + re.escape(name), origin, re.IGNORECASE):
        raise ValueError(f'{repo}: origin must refer to BKPT-Labs/{name} on GitHub')
    git(repo, 'fetch', '--no-tags', 'origin', '+refs/heads/main:refs/remotes/origin/main')
    revision = git(repo, 'rev-parse', 'refs/remotes/origin/main')
    verify_checkout(repo, revision)
    return revision


def release_sources(studio):
    sources = {}
    for key, name in REPOSITORIES.items():
        repo = studio if key == 'studio_ref' else studio.parent / name
        revision = fetch_clean_main(repo, name)
        sources[key] = {'repository': 'BKPT-Labs/' + name, 'sha': revision}
    return {'sources': sources}


def archive_sources(studio, archive):
    """Compare an extracted source download to its Git archive without extracting it again."""
    if archive.is_relative_to(studio):
        raise ValueError('Keep the original source archive outside the extracted tree')
    with archive.open('rb') as stream:
        checksum = hashlib.file_digest(stream, 'sha256').hexdigest()
    expected = set()
    with tarfile.open(archive, 'r:gz') as source:
        revision = source.pax_headers.get('comment', '')
        if not re.fullmatch('[a-f0-9]{40}', revision):
            raise ValueError('Expected a Studio git archive with an embedded commit ID')
        for entry in source:
            if entry.isdir():
                continue
            prefix, _, name = entry.name.partition('/')
            path = studio / name
            if (prefix != 'BKPT-Analyzed-Studio' or not name or path in expected
                    or not path.resolve().is_relative_to(studio) or path.parent.resolve() != path.parent):
                raise ValueError(f'Unexpected source archive member: {entry.name}')
            expected.add(path)
            if entry.issym():
                target = (path.parent / entry.linkname).resolve()
                if target not in (studio / 'LICENSE-GPL', studio / 'LICENSE-APACHE'):
                    raise ValueError(f'Unexpected source archive link: {name}')
                if path.is_symlink() and path.readlink() == Path(entry.linkname):
                    continue
                # Some Windows extractors materialize a full copy of each license.
                if not path.is_file() or path.is_symlink() or path.read_bytes() != target.read_bytes():
                    raise ValueError(f'Extract the archive with symbolic links enabled: {name}')
            elif (not entry.isfile() or path.is_symlink() or not path.is_file()
                  or path.read_bytes() != source.extractfile(entry).read()):
                raise ValueError(f'Source differs from the archive: {name}')

    # Cargo, Python and the packager write these files during a rebuild.
    allowed = {studio / 'assets/licenses.md', studio / 'build.local.win.json'}
    if platform.system() == 'Linux':
        allowed.add(studio / 'build.local.linux.json')
    for directory, dirs, files in os.walk(studio):
        parent = Path(directory)
        for name in dirs.copy():
            path = parent / name
            if path.is_symlink():
                raise ValueError(f'Unexpected directory link: {path}')
            if name == '__pycache__' or (parent == studio and name in ('target', '.build', 'dist')):
                dirs.remove(name)
        for name in files:
            path = parent / name
            if path in expected:
                continue
            if path.is_symlink() or path not in allowed:
                raise ValueError(f'Unexpected file in extracted sources: {path}')
    if studio / 'Cargo.lock' not in expected or studio / 'build_app.py' not in expected:
        raise ValueError('Incomplete Studio source archive')
    return {'sources': {'studio_ref': {'sha': revision, 'archive_sha256': checksum}}}


def editor_sources(studio, archive=None):
    """Unsigned editor builds need only the recipient's source tree."""
    if archive:
        return archive_sources(studio, archive)
    if not (studio / '.git').exists():
        raise ValueError('Pass --source-archive PATH to the original Studio source tar.gz')
    if git(studio, 'status', '--porcelain', '--untracked-files=normal'):
        raise ValueError('Commit the exact editor sources before building a candidate')
    return {'sources': {'studio_ref': {'sha': git(studio, 'rev-parse', 'HEAD')}}}


def verify_sources(studio, snapshot):
    for key, name in REPOSITORIES.items():
        verify_checkout(studio if key == 'studio_ref' else studio.parent / name, snapshot['sources'][key]['sha'])


def package_matches(info, snapshot, host, arch):
    sources = snapshot['sources']
    return (info.get('package_kind') == 'bkpt-toolkit-local-v1' and (info.get('os'), info.get('arch')) == (host, arch)
            and not info.get('development_workspace') and info.get('toolkit', {}).get('dirty') is False
            and all(info.get(part, {}).get('revision') == sources[key]['sha']
                    for part, key in [('toolkit', 'toolkit_ref'), ('native', 'toolkit_ref'), ('services', 'app_ref')])
            and all(info.get('service_versions', {}).get(name, {}).get('revision') == sources['app_ref']['sha']
                    for name in ('bkpt-license', 'bkpt-domain'))
            and info.get('service_versions', {}).get('bkpt-license', {}).get('dev_keys') is False)


def prepare_toolkit(studio, snapshot, *, signer=None, preferred=None, explicit=False, check_signatures=None,
                    build_cache=None, build_env=None):
    host = {'Windows': 'win', 'Darwin': 'mac', 'Linux': 'linux'}[platform.system()]
    arch = {'amd64': 'x64', 'x86_64': 'x64', 'arm64': 'arm64', 'aarch64': 'arm64'}[platform.machine().lower()]
    staged = (build_cache or studio / '.build') / 'toolkit' / f'{host}-{arch}'
    firmware = 'bkpt-fw.exe' if host == 'win' else 'bkpt-fw'
    # A package built with different native library paths cannot be selected by Git SHA alone.
    candidates = [] if build_env is not None and not explicit else [preferred, staged]
    for directory in dict.fromkeys(candidates):
        if directory is None:
            continue
        info_file = directory / 'BUILD-INFO.json'
        if info_file.is_file():
            info = json.loads(info_file.read_bytes())
            if package_matches(info, snapshot, host, arch) and firmware in info.get('files', {}):
                verify_inventory(directory, info)
                try:
                    if check_signatures:
                        check_signatures(directory)
                except subprocess.CalledProcessError:
                    if explicit:
                        raise
                else:
                    verify_sources(studio, snapshot)
                    return directory
        if explicit:
            raise ValueError(f'Explicit Toolkit package {directory} does not match this release.')
    toolkit = studio.parent / 'BKPT-Toolkit'
    # The manifest is a small per-invocation input, never a compiler or source directory.
    with tempfile.NamedTemporaryFile(mode='w', suffix='.json', delete=False, encoding='utf-8') as stream:
        json.dump(snapshot, stream)
        manifest = Path(stream.name)
    try:
        # Cached source copies keep make's in-tree objects off shared dual-boot checkouts.
        inputs = ['--build-dir', str(build_cache / 'toolkit-build')] if build_cache else ['--checked-out-sources']
        command = [sys.executable, str(toolkit / 'tools/build.py'), *inputs, '--with-firmware',
                   '--release-sources', str(manifest), '--out', str(staged), '--replace', '--skip-gdb', '--no-install']
        if signer:
            command.extend(['--windows-signer', str(signer)])
        subprocess.run(command, cwd=toolkit, check=True, **({'env': build_env} if build_env is not None else {}))
    finally:
        manifest.unlink(missing_ok=True)
    info = json.loads((staged / 'BUILD-INFO.json').read_bytes())
    if not package_matches(info, snapshot, host, arch):
        raise ValueError('New Toolkit package did not match the selected release sources')
    verify_inventory(staged, info)
    if check_signatures:
        check_signatures(staged)
    verify_sources(studio, snapshot)
    return staged


def verify_inventory(directory, info):
    required = ('bkpt', 'bkpt-fw', 'bkpt-system', 'bkpt-trace', 'bkpt-serve', 'bkpt-code', 'bkpt-license', 'bkpt-domain',
                'bkpt-probe', 'bkpt-gdbserver', 'bkpt-capture', 'bkpt-riscv-server', 'bkpt-riscv-probe', 'bkpt-ntrace')
    suffix = '.exe' if info['os'] == 'win' else ''
    names = {name + suffix for name in required}
    if suffix:
        names.add('libusb-1.0.dll')
    files = {}
    for path in directory.rglob('*'):
        if path.is_symlink() or not path.resolve().is_relative_to(directory.resolve()):
            raise ValueError(f'Unsafe Toolkit package path: {path}')
        if path.is_file() and path != directory / 'BUILD-INFO.json':
            with path.open('rb') as stream:
                digest = hashlib.sha256()
                for chunk in iter(lambda: stream.read(1024 * 1024), b''):
                    digest.update(chunk)
                files[path.relative_to(directory).as_posix()] = {
                    'bytes': path.stat().st_size, 'sha256': digest.hexdigest()}
    if files != info['files'] or not names.issubset(files):
        raise ValueError(f'Toolkit package inventory differs from {directory}/BUILD-INFO.json')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--prepare-toolkit', action='store_true', help='reuse or build the matching host package')
    args = parser.parse_args()
    studio = Path(__file__).resolve().parent
    snapshot = release_sources(studio)
    if args.prepare_toolkit:
        snapshot['package'] = str(prepare_toolkit(studio, snapshot))
    print(json.dumps(snapshot, indent=2))
