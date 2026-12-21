#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later

"""Check Cargo metadata from stdin for accidental private BKPT dependencies."""

import json
from pathlib import Path
import sys
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from studio_sources import VIEW_CRATES, VIEW_ROOT


def check_view_sources(views):
    allowed = {'va-view-assets': {'gpui'}, 'va-view-data': {'serde'},
               'va-presentation': {'gpui', 'serde', 'va-view-assets', 'va-view-data'},
               'va-view-session': {'gpui', 'va-view-data', 'va-presentation'}}
    for name in VIEW_CRATES:
        directory = views / name
        for path in directory.rglob('*'):
            if path.resolve() != path:
                raise ValueError(f'Review redirected view input {path}')
            if path.suffix == '.rs':
                header = path.read_bytes().splitlines()[:1]
                if header != [b'// SPDX-License-Identifier: GPL-3.0-or-later']:
                    raise ValueError(f'Review the license header in {path}')
        manifest = tomllib.loads((directory / 'Cargo.toml').read_text(encoding='utf-8'))
        package = manifest['package']
        deps = manifest['dependencies']
        library = 'assets.rs' if name == 'va-view-assets' else 'src/lib.rs'
        if (directory.resolve() != directory or package['name'] != name or package.get('publish') is not False
                or package.get('license') != 'GPL-3.0-or-later'
                or set(deps) != allowed[name] or 'build' in package or (directory / 'build.rs').exists()
                or manifest.get('lib', {}).get('path', 'src/lib.rs') != library
                or set(manifest.get('lib', {})) - {'path'}
                or (directory / library).resolve() != directory / library
                or set(manifest) - {'package', 'lib', 'features', 'dependencies'}):
            raise ValueError(f'Review the native view dependency boundary in {directory}')
        for dep, spec in deps.items():
            spec = {'version': spec} if isinstance(spec, str) else spec
            if set(spec) - {'version', 'features', 'default-features', 'path'}:
                raise ValueError(f'Unexpected dependency source for {name}/{dep}')
            if dep in VIEW_CRATES:
                if not spec.get('path') or (directory / spec['path']).resolve() != views / dep:
                    raise ValueError(f'Unexpected dependency path for {name}/{dep}')
            elif 'path' in spec:
                raise ValueError(f'Unexpected external path for {name}/{dep}')


def main() -> int:
    metadata = json.load(sys.stdin)
    root = Path(metadata["workspace_root"]).resolve()
    views = root / VIEW_ROOT
    check_view_sources(views)
    allowed = {
        "bkpt_host", "bkpt_toolkit_client", "bkpt-client", "bkpt-protocol",
        "bkpt-debug-model", "bkpt-debug-runtime", "bkpt-debug-ui", "va-gpui-kit",
        "bkpt_build", "bkpt_process", "bkpt_agent", "bkpt_firmware_client",
        "bkpt_system_graph",
        # ViewAlyzer's view layer. It depends only on gpui and serde. The
        # ViewAlyzer engine stays a separate, private program.
        "va-presentation", "va-view-session",
    }
    errors = []
    direct_views = {"va-presentation", "va-view-session"}
    seen_views = set()
    for package in metadata["packages"]:
        for dependency in package.get("dependencies", []):
            name = dependency["name"]
            if name.startswith(("bkpt-", "bkpt_", "va-", "va_")) and name not in allowed:
                errors.append(f'{package["name"]} depends on private or unreviewed BKPT package {name}')
            path = dependency.get("path")
            if name in direct_views:
                seen_views.add(name)
                if dependency.get("source") or not path or Path(path).resolve() != views / name:
                    errors.append(f'{package["name"]} must use {views / name} for {name}')
            elif path and not Path(path).resolve().is_relative_to(root):
                errors.append(f'{package["name"]} has an external local dependency: {path}')
            source = dependency.get("source") or ""
            if "github.com/bkpt-labs/" in source.lower():
                errors.append(f'{package["name"]} imports BKPT source through Git: {name}')
    if direct_views - seen_views:
        errors.append(f'Missing reviewed native view dependencies: {sorted(direct_views - seen_views)}')
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    print("BKPT boundary passed. Studio uses the four vendored view crates.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
