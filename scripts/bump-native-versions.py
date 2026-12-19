"""Advance the three version declarations of each SDK-dependent release."""
from pathlib import Path
import runpy

parse_bundle = runpy.run_path(str(Path(__file__).with_name('check-immutable-versions.py')))['parse_bundle']


def bump(root):
    changes = {}
    for manifest in sorted(root.glob('bundles/*/*/bundle.yaml')):
        text = manifest.read_text()
        name, version, kind = parse_bundle(text, manifest)
        if kind != 'native' or name == 'hya/hashline':
            continue
        prefix, patch = version.rsplit('.', 1)
        new = f'{prefix}.{int(patch) + 1}'
        native = manifest.parent / 'native'
        for path, key in ((manifest, '  version: '), (native / 'Cargo.toml', 'version = '),
                          (native / 'src/lib.rs', 'version = ')):
            old = f'{key}"{version}"'
            data = path.read_text()
            if data.count(old) != 1:
                raise ValueError(f'{path}: expected exactly one {old}')
            changes[path] = data.replace(old, f'{key}"{new}"')
    for path, updated in changes.items():
        path.write_text(updated)
    print(f'Updated {len(changes) // 3} Native bundle versions')


if __name__ == '__main__':
    bump(Path('.'))
