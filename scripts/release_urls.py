"""Check that a packaged OtterTube bundle's page loads only files of its own release.

A browser keeps what it cached at a fixed URL. If the page loaded one script at a fixed
name, a rollback could pair that script, cached from a newer release, with an older
release's WebAssembly. The packager therefore moves every file the page loads into
`releases/<id>/` (package_library.seal_release). This check walks what the packaged page
and its files actually reference (HTML attributes and inline scripts, JavaScript imports,
workers, fetches and root-path strings, CSS `url()`, the web manifest's icons) and reports
every reference that is not inside that folder, or that names a file it does not hold.

It reads the packaged output, never a list of names, so a fixed-name file added later fails
it. Run it on a packaged bundle: `python scripts/release_urls.py <dist>`.
"""
import argparse
import json
import posixpath
import re
from html.parser import HTMLParser
from pathlib import Path

# Root URLs the page may still name, each with its reason.
FIXED_REFERENCES = {
    '/service-worker.js': 'the service worker: its script URL is its registration (a new URL per '
                          'release would register a second worker); the packaged one is a no-op '
                          'with no fetch handler, and a browser revalidates a worker script itself',
}
# wasm-bindgen's fallback when init() is given no path: an unhashed `<crate>_bg.wasm` beside the
# module. Never fetched, because Trunk's start-up script always passes the hashed WebAssembly.
UNUSED_GLUE_DEFAULT = re.compile(r'[\w\-]+_bg\.wasm\Z')
ASSET_BASE = re.compile(r'/releases/[0-9a-f]{16}/\Z')
LOADABLE = r'(?:m?js|cjs|css|wasm|json|webmanifest|png|svg|ico|jpe?g|gif|webp|woff2?|ttf|otf|img|kpk|hfv|sit|mp3|ogg|wav)'
QUOTE = r'(["\'`])'
# (pattern, how a relative reference resolves): `file` against the referencing file, `base`
# against the explicit base argument, `context` against whatever page or worker runs it.
JS_REFERENCES = (
    (re.compile(r'\b(?:import|export)\b[^;"\'`]*?\bfrom\s*' + QUOTE + r'([^"\'`]+)\1'), 'file'),
    (re.compile(r'\bimport\s*' + QUOTE + r'([^"\'`]+)\1'), 'file'),
    (re.compile(r'\bimport\s*\(\s*' + QUOTE + r'([^"\'`]+)\1'), 'file'),
    (re.compile(r'\bnew\s+URL\s*\(\s*' + QUOTE + r'([^"\'`]+)\1\s*(?:,([^)]*))?\)'), 'base'),
    (re.compile(r'\bnew\s+(?:Shared)?Worker\s*\(\s*' + QUOTE + r'([^"\'`]+)\1'), 'context'),
    (re.compile(r'\bimportScripts\s*\(\s*' + QUOTE + r'([^"\'`]+)\1'), 'context'),
    (re.compile(r'\bfetch\s*\(\s*' + QUOTE + r'([^"\'`]+)\1'), 'context'),
    (re.compile(r'\.(?:register|addModule)\s*\(\s*' + QUOTE + r'([^"\'`]+)\1'), 'context'),
    (re.compile(r'\bmodule_or_path\s*:\s*' + QUOTE + r'([^"\'`]+)\1'), 'context'),
    # Any other string that names a root file: a URL passed on or built elsewhere.
    (re.compile(QUOTE + r'(/[\w.\-/]+\.' + LOADABLE + r')(?:[?#][^"\'`\s]*)?\1'), 'context'),
)
CSS_REFERENCES = (
    re.compile(r'url\(\s*(["\']?)([^"\')\s]+)\1\s*\)'),
    re.compile(r'@import\s+(["\'])([^"\']+)\1'),
)
# Elements and attributes through which a page loads something.
HTML_LOADS = {('script', 'src'), ('link', 'href'), ('img', 'src'), ('source', 'src'),
              ('audio', 'src'), ('video', 'src'), ('iframe', 'src'), ('embed', 'src'),
              ('object', 'data'), ('input', 'src'), ('track', 'src')}
# A <link> rel that loads nothing: a hint to another origin, or a link for people and robots.
LINK_LOADS_NOTHING = {'preconnect', 'dns-prefetch', 'canonical', 'alternate', 'author', 'help',
                      'license', 'next', 'prev', 'search', 'bookmark', 'external', 'nofollow',
                      'noopener', 'noreferrer', 'tag'}


class _Page(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.loads, self.scripts, self.styles, self.base = [], [], [], None
        self._inline = None

    def handle_starttag(self, tag, attrs):
        attrs = {name: value or '' for name, value in attrs}
        if tag == 'meta' and attrs.get('name') == 'systemless-asset-base':
            self.base = attrs.get('content', '')
        if tag == 'base' and attrs.get('href'):
            self.loads.append(('<base href>', attrs['href']))
        if tag == 'link' and set(attrs.get('rel', '').lower().split()) <= LINK_LOADS_NOTHING:
            return
        for name in ('srcset', 'imagesrcset'):
            for candidate in filter(None, (part.strip().split(' ')[0] for part in attrs.get(name, '').split(','))):
                self.loads.append((f'<{tag} {name}>', candidate))
        for element, name in HTML_LOADS:
            if tag == element and attrs.get(name):
                self.loads.append((f'<{tag} {name}>', attrs[name]))
        if tag == 'script' and not attrs.get('src'):
            self._inline = self.scripts
        if tag == 'style':
            self._inline = self.styles
        if attrs.get('style'):
            self.styles.append(attrs['style'])

    def handle_endtag(self, tag):
        if tag in ('script', 'style'):
            self._inline = None

    def handle_data(self, data):
        if self._inline is not None:
            self._inline.append(data)


def _origin_independent(url):
    """A reference to another origin, or to no file at all (data:, blob:, a fragment)."""
    return bool(re.match(r'[a-z][a-z0-9+.\-]*:', url, re.I)) or url.startswith('//') or url.startswith('#') or url.startswith('${')


def _resolve(url, against):
    path = re.split(r'[?#]', url, maxsplit=1)[0]
    if path.startswith('/'):
        return posixpath.normpath(path) + ('/' if path.endswith('/') and path != '/' else '')
    return posixpath.normpath(posixpath.join(posixpath.dirname(against), path))


class _Report:
    def __init__(self, dist, base):
        self.dist, self.base, self.problems = dist, base, []

    def root_reference(self, where, url, path):
        if path in FIXED_REFERENCES:
            return
        if not self.base or not path.startswith(self.base):
            self.problems.append(f'{where}: {url!r} is a fixed-name reference outside the release folder')
        elif not (self.dist / path.lstrip('/')).is_file():
            self.problems.append(f'{where}: {url!r} names a file the release folder does not hold')

    def reference(self, where, url, file_url, how, base_argument=''):
        url = url.strip()
        if not url or _origin_independent(url):
            return
        if url.startswith('/'):
            self.root_reference(where, url, _resolve(url, '/'))
        elif how == 'file' or (how == 'base' and re.search(r'\bself\.location\b|\bimport\.meta\.url\b', base_argument)):
            path = _resolve(url, file_url)
            if (how == 'base' and 'import.meta.url' in base_argument and UNUSED_GLUE_DEFAULT.match(url)
                    and not (self.dist / path.lstrip('/')).is_file()):
                return
            self.root_reference(where, url, path)
        else:
            self.problems.append(f'{where}: {url!r} is relative to whatever page or worker loads it; '
                                 'name it from the release folder (self.location or import.meta.url)')

    def javascript(self, where, source, file_url):
        # Comments are read too: stripping them safely needs a tokenizer (a string such as
        # "image/*" would start one), and a reference in a comment is cheap to reword.
        seen = set()
        for pattern, how in JS_REFERENCES:
            for match in pattern.finditer(source):
                key = (match.start(2), match[2])
                if key in seen:
                    continue
                seen.add(key)
                self.reference(where, match[2], file_url, how,
                               match[3] if pattern.groups >= 3 and match[3] else '')

    def css(self, where, source, file_url):
        source = re.sub(r'/\*.*?\*/', '', source, flags=re.S)
        for pattern in CSS_REFERENCES:
            for match in pattern.finditer(source):
                self.reference(where, match[2], file_url, 'file')


def check(dist):
    """Every problem with the packaged bundle in `dist`, as text; an empty list means none."""
    dist = Path(dist)
    page = _Page()
    page.feed((dist / 'index.html').read_text(encoding='utf-8'))
    page.close()
    base = page.base
    report = _Report(dist, base if base and ASSET_BASE.match(base) else None)
    if report.base is None:
        report.problems.append(f'index.html: no usable <meta name="systemless-asset-base"> ({base!r})')
    else:
        try:
            metadata = json.loads((dist / 'private-library.json').read_text(encoding='utf-8'))
        except (OSError, ValueError):
            metadata = {}
        if '/' + str(metadata.get('asset_base', '')) != report.base:
            report.problems.append('private-library.json: asset_base does not name the page\'s release folder')
    # The page: a game route, one folder below the root.
    page_url = '/clockwerx/'
    for where, url in page.loads:
        report.reference(f'index.html {where}', url, page_url, 'context')
    for source in page.scripts:
        report.javascript('index.html <script>', source, page_url)
    for source in page.styles:
        report.css('index.html <style>', source, page_url)
    folders = [report.base.strip('/')] if report.base else []
    files = [dist / name for name in ('service-worker.js',) if (dist / name).is_file()]
    files += [path for folder in folders for path in sorted((dist / folder).rglob('*')) if path.is_file()]
    for path in files:
        file_url = '/' + path.relative_to(dist).as_posix()
        if path.suffix in ('.js', '.mjs', '.cjs'):
            report.javascript(file_url, path.read_text(encoding='utf-8', errors='replace'), file_url)
        elif path.suffix == '.css':
            report.css(file_url, path.read_text(encoding='utf-8', errors='replace'), file_url)
        elif path.suffix == '.webmanifest':
            try:
                icons = json.loads(path.read_text(encoding='utf-8')).get('icons') or []
            except ValueError:
                report.problems.append(f'{file_url}: not JSON')
                icons = []
            for icon in icons:
                if isinstance(icon, dict) and isinstance(icon.get('src'), str):
                    report.reference(f'{file_url} icon', icon['src'], file_url, 'file')
    return report.problems


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('dist', type=Path, help='a packaged OtterTube bundle')
    args = parser.parse_args()
    problems = check(args.dist)
    for problem in problems:
        print(problem)
    if problems:
        parser.exit(1, f'{len(problems)} reference(s) outside the release folder or missing\n')
    print('Every file the page loads is in its release folder:', args.dist)
