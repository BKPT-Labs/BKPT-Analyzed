# SPDX-License-Identifier: GPL-3.0-or-later
"""Apple silicon distribution for build_app.py dist."""
import fcntl
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import tempfile
import zipfile

from script.package_bkpt_linux import (TERMS_SHA, additional_sources, build, check_output,
                                       checksums, digest)
from studio_sources import (editor_sources, prepare_toolkit, release_sources,
                            stage_studio_tools, verify_sources)

KIND = 'bkpt-mac-dmg-v1'
NAME = 'BKPT Analyzed Studio'


def run(*args):
    subprocess.run(args, check=True)


def installer(work, volume, name, payload, terms, version, identifier):
    """Apple Installer shows each independent license before installing into the user's home."""
    if digest(terms) != TERMS_SHA:
        raise ValueError('Unrecognized optional tool agreement')
    resources = work / identifier
    resources.mkdir()
    shutil.copyfile(terms, resources / 'Agreement.txt')
    receipt = payload / 'Library/Application Support/bkpt' / identifier / 'accepted-terms.txt'
    receipt.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(terms, receipt)
    component = identifier + '.pkg'
    pkgid = 'com.bkptlabs.' + identifier
    components = work / (identifier + '.plist')
    run('pkgbuild', '--analyze', '--root', payload, components)
    bundles = plistlib.loads(components.read_bytes())
    for bundle in bundles:
        bundle['BundleIsRelocatable'] = False
        bundle['BundleOverwriteAction'] = 'upgrade'
    components.write_bytes(plistlib.dumps(bundles))
    run('pkgbuild', '--root', payload, '--component-plist', components, '--install-location', '/',
        '--identifier', pkgid, '--version', version, work / component)
    distribution = resources / 'Distribution.xml'
    distribution.write_text(f'''<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
  <title>{name}</title>
  <license file="Agreement.txt"/>
  <domains enable_anywhere="false" enable_currentUserHome="true" enable_localSystem="false"/>
  <options customize="never" require-scripts="false" hostArchitectures="arm64"/>
  <choices-outline><line choice="install"/></choices-outline>
  <choice id="install" visible="false"><pkg-ref id="{pkgid}"/></choice>
  <pkg-ref id="{pkgid}" version="{version}">{component}</pkg-ref>
</installer-gui-script>
''', encoding='utf-8')
    run('productbuild', '--distribution', distribution, '--package-path', work,
        '--resources', resources, volume / (name + '.pkg'))


def editor(root, binary_dir, app, info, source):
    contents = app / 'Contents'
    mac = contents / 'MacOS'
    resources = contents / 'Resources'
    mac.mkdir(parents=True)
    licenses = resources / 'licenses'
    licenses.mkdir(parents=True)
    for binary, name in [('bkpt-analyzed-studio', 'zed'), ('cli', 'cli')]:
        run('lipo', '-verify_arch', 'arm64', binary_dir / binary)
        shutil.copy2(binary_dir / binary, mac / name)
    for name in ('LICENSE-GPL', 'LICENSE-APACHE'):
        shutil.copyfile(root / name, licenses / name)
    shutil.copyfile(binary_dir.parent / 'linux-credits.md', licenses / 'THIRD-PARTY.md')
    (resources / 'SOURCE.txt').write_text(f"{source.name}\n{digest(source)}\nBKPT_STUDIO_VERSION={info['version']}\n")
    (resources / 'BUILD-INFO.json').write_text(json.dumps(info, indent=2))
    iconset = binary_dir.parent / 'bkpt.iconset'
    iconset.mkdir(exist_ok=True)
    for size in (16, 32, 128, 256, 512):
        for scale, suffix in [(1, ''), (2, '@2x')]:
            pixels = str(size * scale)
            run('sips', '-z', pixels, pixels, root / 'crates/zed/resources/bkpt-app-icon.png',
                '--out', iconset / f'icon_{size}x{size}{suffix}.png')
    run('iconutil', '-c', 'icns', iconset, '-o', resources / 'bkpt.icns')
    plist = dict(CFBundleIdentifier='com.bkptlabs.AnalyzedStudio', CFBundleName=NAME,
                 CFBundleDisplayName=NAME, CFBundleExecutable='zed', CFBundlePackageType='APPL',
                 CFBundleIconFile='bkpt', CFBundleVersion=info['version'],
                 CFBundleShortVersionString=info['version'], NSHighResolutionCapable=True)
    for name in ('Permissions.plist', 'SupportedPlatforms.plist'):
        body = (root / 'crates/zed/resources/info' / name).read_text()
        plist.update(plistlib.loads(f'<plist version="1.0"><dict>{body}</dict></plist>'.encode()))
    (contents / 'Info.plist').write_bytes(plistlib.dumps(plist))
    run('codesign', '--force', '--sign', '-', mac / 'cli')
    sign(app)
    if b'--uninstall' in subprocess.check_output([mac / 'cli', '--help'], timeout=10):
        raise ValueError('Disable the upstream uninstaller in the packaged CLI')


def sign(app):
    run('codesign', '--force', '--sign', '-', app)
    run('codesign', '--verify', '--deep', '--strict', app)


def optional_packages(root, work, volume, app, toolkit, info):
    full = work / 'full'
    installed = full / 'Applications' / app.name
    shutil.copytree(app, installed)
    bins = installed / 'Contents/Resources/bins'
    stage_studio_tools(toolkit, bins)
    info['toolkit_manifest_sha256'] = digest(bins / 'BUILD-INFO.json')
    run(bins / 'bkpt', 'guide')
    sign(installed)
    installer(work, volume, 'Studio with Toolkit', full, bins / 'licenses/BKPT-TOOLS-EULA.txt',
              info['version'], 'studio-toolkit')
    view = root.parent / 'ViewAlyzer-RS/dist/macos/ViewAlyzer.app'
    run('codesign', '--verify', '--strict', '--deep', view)
    cli = view / 'Contents/MacOS/viewalyzer-cli'
    version = json.loads(subprocess.check_output([cli, '--headless', 'version', '--json'], timeout=15))
    if (version.get('git_sha') != info['sources']['app_ref']['sha'][:12] or version.get('dev_keys') is not False
            or version.get('edition') != 'full' or version.get('app') != 'ViewAlyzer'):
        raise ValueError('ViewAlyzer identity differs from the selected release')
    hello = {'id': 1, 'command': {'op': 'hello', 'min_version': 4, 'max_version': 4}}
    reply = subprocess.check_output([cli, '--headless', 'inspect'], input=json.dumps(hello) + '\n',
                                    text=True, timeout=10)
    if json.loads(reply) != {'id': 1, 'result': {'Ok': {'kind': 'hello', 'version': 4}}}:
        raise ValueError('ViewAlyzer inspection protocol 4 required')
    info['viewalyzer'] = dict(version=version['version'], inspection_protocol=4)
    payload = work / 'view'
    shutil.copytree(view, payload / 'Applications/ViewAlyzer.app', symlinks=True)
    registration = payload / 'Library/Application Support/bkpt/viewalyzer/inspection-4'
    registration.parent.mkdir(parents=True)
    registration.symlink_to('../../../../Applications/ViewAlyzer.app')
    resources = view / 'Contents/Resources'
    installer(work, volume, 'ViewAlyzer', payload, resources / 'Legal/licenses/BKPT-TOOLS-EULA.txt',
              version['version'], 'viewalyzer')
    return resources


def usb_sources(toolkit, destination):
    libraries = list(toolkit.rglob('libusb*.dylib'))
    if not libraries:
        return
    # Homebrew verifies the source archive against its formula on fetch.
    formula = json.loads(subprocess.check_output(['brew', 'info', '--json=v2', 'libusb']))['formulae'][0]
    version = formula['versions']['stable']
    if not any(item['version'].split('_')[0] == version for item in formula['installed']):
        raise ValueError('Review the installed libusb version before packaging its sources')
    prefix = Path(subprocess.check_output(['brew', '--prefix', 'libusb'], text=True).strip()).resolve()
    if prefix.name.split('_')[0] != version:
        raise ValueError('Active Homebrew libusb does not match its source version')
    for library in libraries:
        bundled = subprocess.check_output(['dwarfdump', '--uuid', library]).split(b' (')[0]
        original = subprocess.check_output(['dwarfdump', '--uuid', prefix / 'lib' / library.name]).split(b' (')[0]
        if not bundled.startswith(b'UUID: ') or bundled != original:
            raise ValueError('Bundled libusb does not match the active Homebrew build')
    run('brew', 'fetch', '--build-from-source', 'libusb')
    source = Path(subprocess.check_output(['brew', '--cache', '--build-from-source', 'libusb'], text=True).strip())
    checksum = formula['urls']['stable']['checksum']
    if digest(source) != checksum:
        raise ValueError('libusb source differs from the Homebrew recipe')
    with zipfile.ZipFile(destination, 'a', zipfile.ZIP_DEFLATED) as archive:
        archive.write(source, 'libusb/' + source.name.split('--')[-1])
        archive.write(prefix / '.brew/libusb.rb', 'libusb/libusb.rb')
        archive.write(toolkit / 'licenses/libusb-LGPL-2.1.txt', 'libusb/COPYING')


def package(root, args, env, toolkit):
    if not args.stable:
        raise ValueError('Use dist --stable for the macOS distribution')
    output = Path(os.path.abspath(args.out or root / 'dist/mac/current'))
    target = (args.target_dir or Path(env['CARGO_TARGET_DIR'])).expanduser().resolve()
    if (output != output.resolve() or root.is_relative_to(output) or output.is_relative_to(target)
            or target.is_relative_to(output) or (output.is_relative_to(root) and not output.is_relative_to(root / 'dist/mac'))):
        raise ValueError('Unsafe macOS package directory')
    target.mkdir(parents=True, exist_ok=True)
    output.parent.mkdir(parents=True, exist_ok=True)
    with (target / '.bkpt-package.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        check_output(output, KIND)
        archive = args.source_archive.resolve() if args.source_archive else None
        snapshot = editor_sources(root, archive) if args.editor_only else release_sources(root)
        if toolkit:
            # Match the library whose source and recipe accompany the disk image.
            # The Toolkit bootstrap also searches ~/tools, which can contain another libusb.
            usb = Path(subprocess.check_output(['brew', '--prefix', 'libusb'], text=True).strip()).resolve()
            pc = usb / 'lib/pkgconfig'
            if not (pc / 'libusb-1.0.pc').is_file():
                raise ValueError('Install Homebrew libusb before packaging Studio')
            paths = os.pathsep.join(filter(None, [str(pc), os.environ.get('PKG_CONFIG_PATH')]))
            build_env = dict(os.environ, PKG_CONFIG_PATH=paths)
            toolkit = prepare_toolkit(root, snapshot, preferred=toolkit, build_env=build_env,
                                      explicit=bool(args.toolkit_package), build_cache=target)
        revision = snapshot['sources']['studio_ref']['sha']
        version = build(root, target, args.profile, env, revision, True, 'aarch64-apple-darwin')
        info = dict(snapshot, package_kind=KIND, version=version, profile=args.profile)
        base = f'BKPT-Analyzed-Studio-{version}-{revision[:12]}'
        with tempfile.TemporaryDirectory(dir=output.parent) as scratch:
            work = Path(scratch)
            stage = work / 'candidate'
            stage.mkdir()
            source = stage / f'{base}-source.tar.gz'
            if archive:
                shutil.copyfile(archive, source)
            else:
                run('git', '-C', root, 'archive', '--format=tar.gz', '--prefix=BKPT-Analyzed-Studio/',
                    '-o', source, revision)
            volume = work / 'volume'
            app = volume / (NAME + '.app')
            editor(root, target / args.profile, app, info, source)
            resources = optional_packages(root, work, volume, app, toolkit, info) if toolkit else None
            (volume / 'Install.txt').write_text(
                'For the editor alone, drag BKPT Analyzed Studio.app into Applications.\n'
                + ('Alternatively, run Studio with Toolkit.pkg. Open ViewAlyzer.pkg separately for trace capture and replay.\n'
                   'Both installers use your home Applications folder. Choose only one Studio installation.\n'
                   if toolkit else '') + 'These apps are ad hoc signed and have not been notarized by Apple.\n')
            additional_sources(root, toolkit, target, stage / f'{base}-additional-sources.zip', resources)
            if toolkit:
                usb_sources(toolkit, stage / f'{base}-additional-sources.zip')
            disk = stage / f'{base}-arm64.dmg'
            run('hdiutil', 'create', '-volname', NAME, '-srcfolder', volume, '-format', 'UDZO', disk)
            run('hdiutil', 'verify', disk)
            (stage / 'BUILD-INFO.json').write_text(json.dumps(info, indent=2))
            (stage / 'SHA256SUMS').write_text(checksums(stage))
            if args.editor_only:
                if editor_sources(root, archive) != snapshot:
                    raise ValueError('Studio sources changed during packaging')
            else:
                verify_sources(root, snapshot)
            check_output(output, KIND)
            previous = work / 'previous'
            if output.exists():
                output.rename(previous)
            try:
                stage.rename(output)
            except OSError:
                if previous.exists():
                    previous.rename(output)
                raise
