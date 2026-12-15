"""The add-on page loads only files of its own release (HomeHub WI-416). No private media.

A browser keeps what it cached at a fixed URL, so a rollback to an older bundle is safe only
if the older page can never pick up a newer release's file. These tests package a bundle
laid out the way Trunk lays out www/index.html, from the real page, scripts and Rust
inline JavaScript, and walk what the packaged page and its files reference.
"""
import hashlib
import json
from pathlib import Path
import re
import shutil
import tempfile
import unittest
from package_library import FIXED_FILES, RELEASES, ROOT, package
from private_library_manifest import sha256_file
from release_urls import check

WWW = ROOT / 'www'
CRATE = 'systemless-org'
SLIM = ('clockwerx-personal-10', '/clockwerx/', '/private/clockwerx.img',
        'delirium-personal-11', '/delirium/', '/private/delirium.img',
        'blobbo-full-personal-101', '/blobbo/', '/private/blobbo.img')
# Root paths the runtime may name without asset_path, each with its reason.
RUST_EXEMPT = {
    '/ottertube-games.dev.json': 'a developer override fetched only on a loopback host, never in a bundle',
}
LOADABLE = r'(?:m?js|css|wasm|json|webmanifest|png|svg|ico|woff2?|img|kpk)'


def inline_js_blocks():
    """The Rust inline JavaScript that wasm-bindgen writes out as the bundle's snippets."""
    blocks = []
    for path in sorted((WWW / 'src').rglob('*.rs')):
        blocks += re.findall(r'inline_js\s*=\s*r#"(.*?)"#', path.read_text(encoding='utf-8'), flags=re.S)
    return blocks


def without_test_modules(source):
    """Rust source without its test modules: from a `#[cfg(test)]` line and a `mod name {` line at
    the margin to the next `}` at the margin, as rustfmt lays them out."""
    return re.sub(r'^#\[cfg\(test\)\]\s*\nmod \w+ \{\n.*?^\}$', '', source, flags=re.S | re.M)


def trunk_like_dist(dist, markers=SLIM):
    """What Trunk makes of www/index.html, near enough for the packager and the check: its copied
    files and folders, a hashed stylesheet, the wasm-bindgen module with its snippets, and the
    start-up script and preloads. The WebAssembly is synthetic: just the markers the packager
    looks for."""
    html = (WWW / 'index.html').read_text(encoding='utf-8')
    head = []
    for tag in re.findall(r'<link data-trunk [^>]*>', html):
        rel = re.search(r'\brel="([^"]+)"', tag)[1]
        href = (re.search(r'\bhref="([^"]+)"', tag) or [None, None])[1]
        if rel == 'copy-file':
            shutil.copy2(WWW / href, dist / Path(href).name)
        elif rel == 'copy-dir':
            shutil.copytree(WWW / href, dist / Path(href).name)
        elif rel == 'css':
            data = (WWW / href).read_bytes()
            name = f'{Path(href).stem}-{hashlib.sha256(data).hexdigest()[:16]}.css'
            (dist / name).write_bytes(data)
            head.append(f'<link rel="stylesheet" href="/{name}"/>')
        elif rel == 'rust':
            wasm = b'\0asm' + b' '.join(marker.encode() for marker in markers)
            stem = f'{CRATE}-{hashlib.sha256(wasm).hexdigest()[:16]}'
            (dist / f'{stem}_bg.wasm').write_bytes(wasm)
            snippets = dist / 'snippets' / f'{CRATE}-0123456789abcdef'
            snippets.mkdir(parents=True)
            names = []
            for number, source in enumerate(inline_js_blocks()):
                (snippets / f'inline{number}.js').write_text(source, encoding='utf-8')
                names.append(f'./snippets/{snippets.name}/inline{number}.js')
            glue = ''.join(f"import * as inline{n} from '{name}';\n" for n, name in enumerate(names))
            glue += (f"export default async function init(options) {{\n"
                     f"  const fallback = new URL('{CRATE}_bg.wasm', import.meta.url);\n"
                     f"  return fetch(options?.module_or_path ?? fallback);\n}}\n")
            (dist / f'{stem}.js').write_text(glue, encoding='utf-8')
            head.append(f"<script type=\"module\">\nimport init, * as bindings from '/{stem}.js';\n"
                        f"const wasm = await init({{ module_or_path: '/{stem}_bg.wasm' }});\n</script>")
            head += [f'<link rel="modulepreload" href="/{name[2:]}" crossorigin="anonymous">'
                     for name in [f'./{stem}.js', *names]]
            head.append(f'<link rel="preload" href="/{stem}_bg.wasm" crossorigin="anonymous" as="fetch" type="application/wasm">')
        else:
            raise AssertionError('A Trunk asset this fixture does not lay out: ' + tag)
        html = html.replace(tag, '', 1)
    (dist / 'index.html').write_text(html.replace('</head>', ''.join(head) + '</head>', 1), encoding='utf-8')


class SlimBundle:
    """A temporary Trunk-like dist, its fixture media and the Blobbo row."""
    HOSTS = ['https://ottertube.example', 'http://127.0.0.1:8098']

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.media = self.root / 'media'; self.media.mkdir()
        for slug in ('koji', 'clockwerx', 'delirium'):
            (self.media / f'{slug}.img').write_bytes(b'synthetic image ' + slug.encode())
        (self.media / 'clockwerx-preview.png').write_bytes(b'synthetic preview')
        image = self.root / 'blobbo-source.img'; image.write_bytes(b'synthetic blobbo')
        self.manifest = self.root / 'additions.json'
        self.manifest.write_text(json.dumps(dict(schema_version=1, entries=[dict(
            slug='blobbo', id='blobbo-full-personal-101', title='Sample', summary='Synthetic test',
            image_path=str(image), image_sha256=sha256_file(image), architecture='68k',
            executable_path='Volume/Folder/Sample', screen_size=[800, 600], screen_depth=8)])), encoding='utf-8')
        self.dist = self.new_dist('dist')

    def new_dist(self, name):
        dist = self.root / name; dist.mkdir()
        trunk_like_dist(dist)
        return dist

    def package(self, dist=None, hosts=None):
        dist = dist or self.dist
        package(dist, self.manifest, self.media, hosts or self.HOSTS)
        html = (dist / 'index.html').read_text(encoding='utf-8')
        return html, re.search(r'<meta name="systemless-asset-base" content="/releases/([0-9a-f]{16})/">', html)[1]


class ReleaseUrlTests(SlimBundle, unittest.TestCase):
    def test_the_packaged_page_loads_every_file_from_its_release_folder(self):
        html, release = self.package()
        self.assertEqual(check(self.dist), [])
        base = f'/{RELEASES}/{release}/'
        # The scripts the packager adds, Trunk's module and wasm, the stylesheets, the icons.
        for name in ('runtime-profiler.js', 'game-controls.mjs', 'ottertube-addon.js', 'ottertube-link.js',
                     'ottertube-kiosk.css', 'manifest.webmanifest', 'assets/icons/favicon.svg'):
            self.assertIn(f'"{base}{name}"', html)
            self.assertTrue((self.dist / RELEASES / release / name).is_file(), name)
        self.assertRegex(html, re.escape(f"from '{base}{CRATE}-") + r'[0-9a-f]{16}\.js\'')
        self.assertRegex(html, re.escape(f"module_or_path: '{base}{CRATE}-") + r'[0-9a-f]{16}_bg\.wasm\'')
        # Only the fixed files stay at the root, and the page names none of them but the worker.
        root = {path.name for path in self.dist.iterdir()}
        self.assertEqual(root - FIXED_FILES, {RELEASES})
        named = set(re.findall(r'["\'](/[^"\'\s]*\.[a-z0-9]+)(?:[?#][^"\']*)?["\']', html))
        self.assertEqual({url for url in named if not url.startswith(base)}, {'/service-worker.js'})
        # The images are the release's too; the list keeps the routes the wasm was built with.
        metadata = json.loads((self.dist / 'private-library.json').read_text())
        self.assertEqual(metadata['asset_base'], f'{RELEASES}/{release}/')
        for entry in metadata['entries']:
            self.assertEqual(sha256_file(self.dist / metadata['asset_base'] / entry['image_path']), entry['image_sha256'])
        from serve_ottertube_link import bundle_policy
        self.assertEqual(bundle_policy(self.dist)[0], {'/clockwerx', '/delirium', '/blobbo'})

    def test_a_rollback_can_never_pair_one_release_with_another_releases_files(self):
        _, older = self.package()
        newer_dist = self.new_dist('newer')
        gpu = newer_dist / 'renderer-gpu.js'
        gpu.write_text(gpu.read_text(encoding='utf-8') + '\n// a later release\n', encoding='utf-8')
        _, newer = self.package(newer_dist)
        self.assertNotEqual(older, newer)

        def urls(dist):
            return {'/' + path.relative_to(dist).as_posix(): path.read_bytes()
                    for path in dist.rglob('*') if path.is_file()}
        old, new = urls(self.dist), urls(newer_dist)
        # A URL both releases serve has the same bytes in both, so whatever a browser cached from
        # the newer one is right for the older one. The page itself is always revalidated.
        for url in old.keys() & new.keys():
            if url not in ('/index.html', '/private-library.json'):
                self.assertEqual(old[url], new[url], url)
        self.assertEqual({url for url in old.keys() & new.keys() if url.startswith('/' + RELEASES)}, set())
        # The same build packaged again is the same release, in the same folder.
        again = self.new_dist('again')
        self.assertEqual(self.package(again)[1], older)
        self.assertEqual(urls(again), {**old, '/index.html': urls(again)['/index.html']})

    def test_packaging_again_reopens_the_release_first(self):
        _, release = self.package()
        before = {path.relative_to(self.dist).as_posix(): sha256_file(path) for path in self.dist.rglob('*') if path.is_file()}
        html, again = self.package(hosts=['https://other.example'])
        self.assertEqual(again, release)
        self.assertEqual(html.count('systemless-asset-base'), 1)
        self.assertEqual(html.count('systemless-ottertube-hosts'), 1)
        self.assertEqual([path.name for path in (self.dist / RELEASES).iterdir()], [release])
        after = {path.relative_to(self.dist).as_posix(): sha256_file(path) for path in self.dist.rglob('*') if path.is_file()}
        self.assertEqual({name for name in before if before[name] != after.get(name)},
                         {'index.html', 'ottertube-link.json'})
        self.assertEqual(check(self.dist), [])

    def test_a_refused_packaging_leaves_a_packaged_bundle_as_it_was(self):
        self.package()
        before = {path.relative_to(self.dist).as_posix(): sha256_file(path) for path in self.dist.rglob('*') if path.is_file()}
        # A valid manifest whose game the wasm was not built with: refused before anything moves.
        row = json.loads(self.manifest.read_text(encoding='utf-8'))
        row['entries'][0]['id'] = 'blobbo-full-personal-102'
        self.manifest.write_text(json.dumps(row), encoding='utf-8')
        with self.assertRaisesRegex(ValueError, 'missing private library entry'):
            self.package()
        after = {path.relative_to(self.dist).as_posix(): sha256_file(path) for path in self.dist.rglob('*') if path.is_file()}
        self.assertEqual(after, before)
        self.assertEqual(check(self.dist), [])

    def test_a_release_folder_the_page_does_not_name_is_refused(self):
        stray = self.dist / RELEASES / ('f' * 16); stray.mkdir(parents=True)
        (stray / 'game-controls.mjs').write_text('// left over', encoding='utf-8')
        with self.assertRaisesRegex(ValueError, 'release folder its page does not name'):
            self.package()
        # The same beside a valid packaged release (two releases in one folder, as on a server):
        # refused before anything moves.
        shutil.rmtree(self.dist / RELEASES)
        self.package()
        stray.mkdir(parents=True)
        (stray / 'game-controls.mjs').write_text('// left over', encoding='utf-8')
        before = {path.relative_to(self.dist).as_posix(): sha256_file(path) for path in self.dist.rglob('*') if path.is_file()}
        with self.assertRaisesRegex(ValueError, 'release folder its page does not name'):
            self.package()
        after = {path.relative_to(self.dist).as_posix(): sha256_file(path) for path in self.dist.rglob('*') if path.is_file()}
        self.assertEqual(after, before)

    def test_a_new_script_the_page_names_is_moved_into_the_release(self):
        # Trunk copies a new file and the page names it by its fixed name: the packager rebases it.
        (self.dist / 'late-addition.js').write_text('export const late = 1;\n', encoding='utf-8')
        index = self.dist / 'index.html'
        index.write_text(index.read_text(encoding='utf-8').replace(
            '</head>', '<script type="module" src="/late-addition.js"></script></head>', 1), encoding='utf-8')
        html, release = self.package()
        self.assertIn(f'src="/{RELEASES}/{release}/late-addition.js"', html)
        self.assertEqual(check(self.dist), [])

    def test_a_fixed_name_reference_fails_packaging(self):
        def append(name, text):
            def mutate(dist):
                path = next(dist.glob(name))
                path.write_text(path.read_text(encoding='utf-8') + text, encoding='utf-8')
            return mutate

        def page(dist):
            index = dist / 'index.html'
            index.write_text(index.read_text(encoding='utf-8').replace(
                '</head>', '<script src="/private-library.json"></script></head>', 1), encoding='utf-8')
        # Each is a way a file could again be loaded under a name every release shares.
        cases = {
            'the page names a file kept at the root': page,
            'a copied script imports a root path': append('renderer-gpu.js', "\nimport('/renderer-transport.js');\n"),
            'a copied script starts a worker by a relative name': append('renderer-client.js', "\nnew Worker('renderer-worker.js');\n"),
            'a copied script names a root file in a string': append('renderer-owner.js', "\nconst late = '/gpu-compute-worker.js';\n"),
            'the stylesheet names a root font': append('style-*.css', '\n@font-face{src:url("/assets/fonts/late.woff2")}\n'),
        }
        for name, mutate in cases.items():
            with self.subTest(name):
                dist = self.new_dist(re.sub(r'\W+', '-', name))
                mutate(dist)
                with self.assertRaisesRegex(ValueError, 'outside its release folder'):
                    self.package(dist)

    def test_the_runtime_names_its_own_files_through_asset_path(self):
        # A root path compiled into the wasm is mapped into the release folder only by
        # paths::asset_path. Every other root file name in the browser's Rust is a fixed name.
        found = {}
        for path in sorted((WWW / 'src').rglob('*.rs')):
            source = without_test_modules(path.read_text(encoding='utf-8'))
            # A string that starts with a root file name, whole or with a query: "/x.js?runtime=...".
            for match in re.finditer(r'"(/[\w./\-]+\.' + LOADABLE + r')(?=["?#])', source):
                if not re.search(r'\basset_path\(\s*$', source[:match.start()]):
                    found.setdefault(match[1], []).append(path.relative_to(ROOT).as_posix())
        self.assertEqual({name: where for name, where in found.items() if name not in RUST_EXEMPT}, {})


if __name__ == '__main__':
    unittest.main()
