"""Package an opt-in private library after Trunk completes; never publish it."""
import argparse
import hashlib
import ipaddress
import json
import re
import shutil
from pathlib import Path
from private_library_manifest import BUILTINS, load_manifest, sha256_file
from release_urls import check as release_problems

ROOT=Path(__file__).resolve().parents[1]
GAMES=('koji','clockwerx','delirium')
# The OtterTube add-on bundle (Cargo feature `ottertube`): these three and no others.
OTTERTUBE_SLUGS=('clockwerx','delirium','blobbo')
ORIGIN=re.compile(r'(https?)://([a-z0-9.\-]+|\[[0-9a-f:.]+\])(?::([0-9]{1,5}))?\Z')
NUMERIC_LABEL=re.compile(r'(?:[0-9]+|0x[0-9a-f]*)\Z')
DOTTED_QUAD=re.compile(r'(?:(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])\Z')

def ipv6_host(literal, origin):
    """`[address]` as a browser serialises it (WHATWG URL): lower-case hex, no leading zeros,
    the first longest run of two or more zero pieces written `::`, never a dotted IPv4 tail."""
    try:
        packed=ipaddress.IPv6Address(literal[1:-1]).packed
    except ValueError:
        raise ValueError('Name OtterTube origins in full: not an IPv6 address: '+repr(origin)) from None
    pieces=[format(int.from_bytes(packed[i:i+2],'big'),'x') for i in range(0,16,2)]
    start,length=None,1
    i=0
    while i<8:
        j=i
        while j<8 and pieces[j]=='0': j+=1
        if j-i>length: start,length=i,j-i
        i=max(j,i+1)
    if start is None:
        return '['+':'.join(pieces)+']'
    return '['+':'.join(pieces[:start])+'::'+':'.join(pieces[start+length:])+']'

def normalise_origin(origin):
    """An origin as a browser reports it, or ValueError.

    A browser's `event.origin` is lower-case and leaves the default port out, and the add-on
    client compares the listed origins to it exactly. `HTTPS://Host:443` would be listed and
    never matched, so it is rewritten, as is an IPv6 address spelled out in full; an IPv4
    address a browser would rewrite (`127.000.000.001`, `0x7f.1`) is refused rather than
    guessed at, and so is anything that is not an origin.
    """
    if not isinstance(origin, str):
        raise ValueError('Name OtterTube origins in full: https://host[:port], no path or wildcard')
    match = ORIGIN.match(origin.strip().lower())
    if not match:
        raise ValueError('Name OtterTube origins in full: https://host[:port], no path or wildcard: '+repr(origin))
    scheme, host, port = match.groups()
    if host.startswith('['):
        host=ipv6_host(host,origin)
    elif NUMERIC_LABEL.match(host.rstrip('.').rsplit('.',1)[-1]) and not DOTTED_QUAD.match(host):
        # A browser reads a host that ends in a number as an IPv4 address and rewrites it.
        raise ValueError('Name OtterTube origins in full: write an IPv4 host as four decimal numbers: '+repr(origin))
    if port is not None and not 0 < int(port) < 65536:
        raise ValueError('Name OtterTube origins in full: the port is out of range: '+repr(origin))
    if port is None or int(port) == (443 if scheme == 'https' else 80):
        return scheme+'://'+host
    return scheme+'://'+host+':'+str(int(port))

# A packaged OtterTube bundle keeps every file its page loads in releases/<id>/, <id> a hash of
# those files' names and contents, so a page only ever loads its own release's files. The page
# and the signed list stay at fixed URLs that the server always revalidates; a browser that has
# cached a newer release's files can then go back to an older page and its own folder, which
# is what makes a rollback safe after clients have loaded the newer one (HomeHub WI-416).
RELEASES='releases'
# What keeps a fixed URL: the page; the service worker, whose script URL is its registration
# (the packaged one is a no-op the browser revalidates itself); files read by the server or the
# launcher, never by the page; the licence; Cloudflare's header file; the signed list.
FIXED_FILES=frozenset({'index.html','service-worker.js','private-library.json','ottertube-link.json',
                       'LICENSE-systemless.txt','_headers','index.json','index.json.sig'})
ASSET_BASE=re.compile(r'<meta name="systemless-asset-base" content="/'+RELEASES+r'/([0-9a-f]{16})/">')
QUOTED_ROOT_PATH=re.compile(r'(["\'])/([^"\'\s?#]+)([?#][^"\']*)?\1')

def _remove_empty_folders(top):
    for folder in sorted((path for path in top.rglob('*') if path.is_dir()), key=lambda path: len(path.parts), reverse=True):
        if not any(folder.iterdir()): folder.rmdir()

def reopen_release(dist):
    """Undo seal_release on a bundle packaged before, so packaging again starts from Trunk's layout."""
    index=dist/'index.html'
    html=index.read_text(encoding='utf-8')
    match=ASSET_BASE.search(html)
    releases=dist/RELEASES
    folder=releases/match[1] if match else None
    # Every refusal comes before the first move, so a refused run leaves the bundle as it was.
    if releases.is_dir() and any(path.is_file() and folder not in path.parents for path in releases.rglob('*')):
        raise ValueError('The bundle holds a release folder its page does not name: build it again with Trunk')
    if match:
        moving=[path for path in folder.rglob('*') if path.is_file()] if folder.is_dir() else []
        for path in moving:
            if (dist/path.relative_to(folder)).exists():
                raise ValueError('Cannot unpack the packaged release: both it and the bundle hold '+path.relative_to(folder).as_posix())
        for path in moving:
            target=dist/path.relative_to(folder)
            target.parent.mkdir(parents=True,exist_ok=True)
            path.replace(target)
        if folder.is_dir():
            _remove_empty_folders(folder)
            if not any(folder.iterdir()): folder.rmdir()
        html=html.replace(match[0],'').replace('/'+RELEASES+'/'+match[1]+'/','/')
        index.write_text(html,encoding='utf-8')
        # The list must not name a folder that is gone, should this run stop before sealing again.
        listing=dist/'private-library.json'
        if listing.is_file():
            metadata=json.loads(listing.read_text(encoding='utf-8'))
            if metadata.pop('asset_base',None) is not None:
                listing.write_text(json.dumps(metadata, indent=2)+'\n', encoding='utf-8')
    if releases.is_dir():
        _remove_empty_folders(releases)
        if not any(releases.iterdir()): releases.rmdir()
    return html

def seal_release(dist, html):
    """Move every file but FIXED_FILES into releases/<id>/ and point the page there; return (html, id)."""
    files=sorted((path for path in dist.rglob('*') if path.is_file()), key=lambda path: path.relative_to(dist).as_posix())
    moving=[path for path in files if path.relative_to(dist).as_posix() not in FIXED_FILES]
    digest=hashlib.sha256()
    for path in moving:
        digest.update(path.relative_to(dist).as_posix().encode()+b'\0'+sha256_file(path).encode()+b'\n')
    release=digest.hexdigest()[:16]
    base='/'+RELEASES+'/'+release+'/'
    moved={path.relative_to(dist).as_posix() for path in moving}
    def rebase(match):
        quote,path,suffix=match[1],match[2],match[3] or ''
        return quote+base+path+suffix+quote if path in moved else match[0]
    html=QUOTED_ROOT_PATH.sub(rebase,html)
    # First in the head: the runtime reads it to find its own files (www/src/paths.rs).
    html=html.replace('<head>','<head><meta name="systemless-asset-base" content="'+base+'">',1)
    folder=dist/RELEASES/release
    for path in moving:
        target=folder/path.relative_to(dist)
        target.parent.mkdir(parents=True,exist_ok=True)
        path.replace(target)
    for path in dist.iterdir():
        if path.is_dir() and path.name != RELEASES:
            _remove_empty_folders(path)
            if not any(path.iterdir()): path.rmdir()
    return html,release

def package(dist, additions=None, media_directory=None, ottertube_hosts=None):
    dist=dist.resolve(strict=True)
    media_directory = Path(media_directory or ROOT/'www/private').resolve(strict=True)
    rows = load_manifest(additions) if additions else []
    slim = ottertube_hosts is not None
    builtins = [row for row in BUILTINS if not slim or row[0] in OTTERTUBE_SLUGS]
    if slim:
        if not ottertube_hosts:
            raise ValueError('Name OtterTube origins in full: https://host[:port], no path or wildcard')
        ottertube_hosts = list(dict.fromkeys(normalise_origin(host) for host in ottertube_hosts))
        if sorted([row[0] for row in builtins]+[row['slug'] for row in rows]) != sorted(OTTERTUBE_SLUGS):
            raise ValueError('The OtterTube bundle holds exactly: '+', '.join(OTTERTUBE_SLUGS))
    index=dist/'index.html'
    # Check the build against the inputs before anything moves, so a refused run leaves a bundle
    # packaged before exactly as it was.
    sealed=ASSET_BASE.search(index.read_text(encoding='utf-8'))
    wasm=list((dist/RELEASES/sealed[1] if sealed else dist).glob('*_bg.wasm'))
    if len(wasm)!=1:
        raise ValueError('Expected one Trunk WebAssembly bundle')
    binary=wasm[0].read_bytes()
    entries = [dict(id=identity, route='/'+route+'/', image_path='private/'+slug+'.img',
                    image_sha256=sha256_file(media_directory/(slug+'.img')),
                    source=media_directory/(slug+'.img')) for slug, route, identity in builtins]
    entries += [dict(id=row['id'], route='/'+row['slug']+'/', image_path=row['packaged_path'],
                     image_sha256=row['image_sha256'], source=Path(row['image_path'])) for row in rows]
    for entry in entries:
        for marker in (entry['id'],entry['route'],'/'+entry['image_path']):
            if marker.encode() not in binary:
                raise ValueError('Build is missing private library entry/route/media '+entry['id'])
    if slim:
        # A slim build that still carries another entry is the wrong build: refuse before copying.
        for slug, route, identity in BUILTINS:
            if (slug, route, identity) not in builtins and (identity.encode() in binary or ('/private/'+slug+'.img').encode() in binary):
                raise ValueError('Build is not the slim OtterTube variant: it still holds '+identity)
    html=reopen_release(dist)
    private=dist/'private';private.mkdir(exist_ok=True)
    for entry in entries:
        target = dist/entry['image_path']
        if entry['source'].resolve() != target.resolve():
            shutil.copy2(entry['source'], target)
        if sha256_file(target) != entry['image_sha256']:
            raise ValueError('Packaged media hash changed: '+entry['id'])
    public_entries = [{key: value for key, value in entry.items() if key != 'source'} for entry in entries]
    metadata={'schema_version':1, 'entries':public_entries}
    for game in (OTTERTUBE_SLUGS if slim else GAMES):
        preview=media_directory/f'{game}-preview.png'
        if preview.is_file(): shutil.copy2(preview,private/preview.name)
    shutil.copy2(ROOT/'scripts/game-controls.mjs',dist/'game-controls.mjs')
    shutil.copy2(ROOT/'scripts/runtime-profiler.js',dist/'runtime-profiler.js')
    shutil.copy2(ROOT/'www/src/emulator-worker.js',dist/'emulator-worker.js')
    title='<title>Macintosh Arcade</title><meta name="robots" content="noindex,nofollow">'
    html=re.sub(r'<!-- systemless-seo -->.*?<!-- /systemless-seo -->',title,html,flags=re.S)
    html=re.sub(r'<!-- systemless-fallback -->.*?<!-- /systemless-fallback -->','<p>Loading your Macintosh games…</p>',html,flags=re.S)
    html=re.sub(r'<link rel="preconnect"[^>]*>', '', html)
    html=html.replace('document.title = "Systemless";', 'document.title = "Macintosh Arcade";')
    html=re.sub(r'<!-- private-library -->.*?<!-- /private-library -->','',html,flags=re.S)
    css='''
.koji-toolbar{display:flex;flex-wrap:wrap;gap:12px;align-items:center;margin:12px 0}
.koji-toolbar button,.koji-toolbar select,.koji-toolbar a{font:inherit;padding:7px 12px}
.koji-toolbar span{font-size:13px;opacity:.8}
.koji-exit-fullscreen{display:none}
.game-canvas-wrap:fullscreen .koji-exit-fullscreen{display:block;position:absolute;top:12px;right:12px;z-index:100;padding:9px 14px;font:16px sans-serif}
.game-canvas-wrap:fullscreen{display:flex;align-items:center;justify-content:center;background:#111}
.game-canvas-wrap:fullscreen canvas{width:min(100vw,calc(100vh * 4 / 3))!important;height:auto!important;max-width:100vw;max-height:100vh;object-fit:contain}
.game-download,.cli-hint,.library-filters,.game-wiki__actions,.game-wiki__hint,.github-link,[id$="-tab-issues"]{display:none!important}
.library-hero{padding-bottom:24px}.library-hero__copy h1{max-width:900px}
'''
    html=html.replace('</head>',f'<!-- private-library --><script type="module" src="/game-controls.mjs"></script><style>{css}</style><!-- /private-library --></head>')
    html=html.replace('<script src="/runtime-profiler.js"></script>','')
    html=html.replace('<head>','<head><script src="/runtime-profiler.js"></script>')
    if slim:
        # The page reads the origins from this tag; a static server sends the same list as frame-ancestors.
        shutil.copy2(ROOT/'www/vendor/ottertube-addon.js',dist/'ottertube-addon.js')
        shutil.copy2(ROOT/'www/src/ottertube-link.js',dist/'ottertube-link.js')
        shutil.copy2(ROOT/'www/src/ottertube-kiosk.css',dist/'ottertube-kiosk.css')
        tags=('<meta name="systemless-ottertube-hosts" content="'+' '.join(ottertube_hosts)+'">'
              '<script src="/ottertube-addon.js"></script><script src="/ottertube-link.js"></script>')
        html=html.replace('<!-- private-library -->','<!-- private-library -->'+tags,1)
        html=html.replace('<title>Macintosh Arcade</title>','<title>Macintosh game</title>')
        # After the site's own styles, so the one-game touch layout wins.
        html=html.replace('</style><!-- /private-library -->',
            '</style><link rel="stylesheet" href="/ottertube-kiosk.css"><!-- /private-library -->',1)
        (dist/'ottertube-link.json').write_text(json.dumps({'schema_version':1,'hosts':ottertube_hosts,
            'frame_ancestors':"frame-ancestors "+' '.join(ottertube_hosts)},indent=2)+'\n',encoding='utf-8')
    (dist/'service-worker.js').write_text("self.addEventListener('install',()=>self.skipWaiting());self.addEventListener('activate',e=>e.waitUntil(self.clients.claim()));\n",encoding='utf-8')
    (dist/'manifest.webmanifest').write_text(json.dumps({'name':'Macintosh Arcade','short_name':'Mac Games','start_url':'/','scope':'/','display':'standalone','theme_color':'#111111','background_color':'#111111'}),encoding='utf-8')
    shutil.copy2(ROOT/'LICENSE',dist/'LICENSE-systemless.txt')
    if slim:
        # The add-on is served by a cache that is not told about releases: give it release URLs.
        html,release=seal_release(dist,html)
        # Image paths stay the routes compiled into the wasm; the files are under asset_base.
        metadata['asset_base']=RELEASES+'/'+release+'/'
    index.write_text(html,encoding='utf-8')
    # Server/launcher consume these exact packaged routes, without source paths.
    (dist/'private-library.json').write_text(json.dumps(metadata, indent=2)+'\n', encoding='utf-8')
    if slim:
        # Walk what the packaged page and its files reference: nothing may name a file outside it.
        problems=release_problems(dist)
        if problems:
            raise ValueError('The packaged page loads files outside its release folder:\n'+'\n'.join(problems))
    print('Private browser library ready:',dist,'entries:',len(entries))

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('dist',type=Path)
    parser.add_argument('--additions',type=Path)
    parser.add_argument('--media-directory',type=Path)
    parser.add_argument('--ottertube-host',action='append',metavar='ORIGIN',
        help='Package the slim OtterTube add-on bundle; repeat for each OtterTube origin (https://host[:port])')
    args=parser.parse_args()
    package(args.dist,args.additions,args.media_directory,args.ottertube_host)
