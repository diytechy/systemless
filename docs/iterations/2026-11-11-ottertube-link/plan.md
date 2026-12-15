# Mac games inside OtterTube, with per-child saves: plan (2026-11-11)

Status: plan only. Nothing is built. Scope: the emulated ClockWerx, Delirium and Blobbo (not the ClockWerx HTML5 port, which is
separate work on `SVG-Port`). Work happens in the worktree `C:\Projects\systemless-ottertube-saves`, branch
`research/ottertube-saves`; the main checkout and `D:\SystemlessBuild\private-library-20261107` are not touched.

V = read in code or measured. U = unproven, a test decides.

## 1. Answers first

- **Where the emulation runs: in the child's browser.** Systemless is WebAssembly in a web worker on the device that shows the
  game (V: `www/src/worker_runtime.rs`, `emulator-worker.js`). A server only hands out files. The hub would never run a game.
- **What a three-game bundle weighs:** about 35 MB: the 14 MB WebAssembly file plus images of 8 MB (ClockWerx), 2 MB (Delirium)
  and 8 MB (Blobbo) (V, measured in the active build). The full 61-game library is 1.3 GB; this plan does not ship it.
- **How it links to OtterTube: each game is an "At home" add-on.** OtterTube opens the game's page, tells it who is playing by a
  private id (never a name) and hands back that child's save (V: OtterTube `docs/ADDONS.md` sections 6-7).
- **Controls: Systemless already has an on-screen layer** (a joystick and up to four labelled buttons, mapped to Mac keys per
  game) and a gamepad adapter. ClockWerx and Delirium have layouts (V: `www/private_library.rs:55-75`). Blobbo is played by
  clicking in a direction, which a tap already does (V: its first-pass report). What is unproven is that the layer shows and
  works inside OtterTube's desktop window (section 5).

## 2. The shape

```
 child's device                                home network
 +-----------------------------------+        +---------------------------+
 | OtterTube (desktop app or browser)|        | hub: Caddy, static files  |
 |  +------------------------------+ |  https | macgames.<home name>/     |
 |  | add-on view / frame          |<---------|   index.html, .wasm       |
 |  |  Systemless page             | |        |   /private/clockwerx.img  |
 |  |   wasm worker = the Mac      | |        |   /private/delirium.img   |
 |  |   control layer, filter      | |        |   /private/blobbo.img     |
 |  +-------^----------------------+ |        |   addons.json + .sig      |
 |          | init(subject, saved)   |        +---------------------------+
 |          | checkpoint(save text)  |
 |  OtterTube keeps the save per user (and syncs it, section 4)
 +-----------------------------------+
```

Three pieces of work, in three repositories:

| Piece | Repository | Size |
|---|---|---|
| A. "Inside OtterTube" mode, save bridge, slim three-game build | Systemless (this worktree) | the main build |
| B. A LAN-only https site for the bundle, and the signed add-on list | HomeHub + MiniPC-Deployer | small: one Caddy site, one folder, one release step |
| C. Entries in a home list; tests in raw touch; possibly where saves sync | OtterTube | none to small, depending on section 4 |

## 3. Piece A: Systemless

All of it behind one switch (a build feature `ottertube` plus the page noticing it is opened by OtterTube), so the existing
library build and its saves behave exactly as today.

1. **Slim build.** The game list is fixed at compile time (V: `www/build.rs:41-43`). Add a build variant that compiles only the
   three entries and their images. Own output folder and own Cargo target folder on `D:` (for example
   `D:\SystemlessBuild\ottertube-link\`), so the running library build and the other session's caches are never written.
2. **Connect before boot.** Vendor OtterTube's `ottertube-addon.js` (one file). On a game route, call `connect`, send `ready`,
   and wait for `init` before creating the machine. Today the route boots at page load (V: `www/src/catalogue.rs:234-241`).
   No answer within a few seconds means "not inside OtterTube": show a plain message, do not boot with shared saves.
3. **Per-child saves.** `init` carries `subject` (32 hex, the same on every device for this child and this game) and `saved`.
   - Namespace the local store by subject: the key becomes `{game_id}@{subject}\0{path}` (V: today `{game_id}\0{path}`,
     `www/src/save_store.rs:224`). Guest (`subject` null) gets a memory-only session: nothing kept.
   - If `saved` is present, unpack it into the overlay the machine loads at boot (V: the restore path at
     `www/src/emulator.rs:438-460`).
4. **Checkpoint out.** The worker already posts `saveFiles` on every change (V: `emulator-worker.js:120-126`). Collect it,
   and at most once per 2 s send one checkpoint: a versioned text holding every changed file with its FULL path, both forks,
   type, creator and dates, deflated then base64. Limit 256 KiB per save (OtterTube's); ClockWerx today is about 20 KB (V).
   Over the limit: keep playing, show nothing to the child, record it for the parent page. Not the MacBinary export: that
   loses folders (V: `save_store.rs:349-373`).
5. **Do not lose the tail.** OtterTube tears an add-on down at once on leaving and keeps only the last acknowledged
   checkpoint. So: checkpoint immediately on the first change after a quiet spell, flush on `pagehide`, and keep the
   namespaced local copy as a second source; at `init`, take whichever of local and `saved` is newer (a counter inside
   the save text).
6. **Saved paths per game.** Root `System Folder/Preferences/` is never saved in the browser (V: `emulator.rs:1495-1512`).
   - ClockWerx: Scores and Settings land in `ClockWerx/System Folder/Preferences/`, which is saved (V).
   - Delirium: preferences and high scores, path to be traced (U).
   - Blobbo: its preference file is opened at ROOT `System Folder/Preferences/Blobbo Preferencs` (V: its report), which is
     the excluded path; saved games are files the player writes (U where). Fix per game with an allow-list of extra saved
     paths in the entry, not by lifting the exclusion for everyone.
7. **Kiosk manners.** In this mode: no "All games" and "Library" links (V: they reach all games,
   `scripts/game-controls.mjs:100`), no Saved files tab, no fullscreen button (OtterTube owns the window), a
   `frame-ancestors` header naming OtterTube's origins, and an Exit that calls the add-on `exit`.
8. **Name entry.** ClockWerx asks for a player name to start a game (V: its notes). Either pre-seed one neutral pilot per
   child in the save, or accept typing. A typed name inside a save is the privacy question in section 4.

Checks for A: unit tests for the save text (round trip, both forks, paths, size refusal, version); a browser test with a fake
OtterTube host page doing `init` and reading checkpoints for two subjects, proving one child never sees the other's file.

## 4. Where saves live and sync

OtterTube offers an add-on two modes (V: `docs/ADDONS.md` section 7). A third needs new OtterTube work.

| | How | Syncs to | Cost | Catch |
|---|---|---|---|---|
| **1. `save: host`** (recommended to start) | OtterTube stores the checkpoint under the user | the family's devices, through the user service (Cloudflare), like game progress | nothing new in OtterTube | 256 KiB per save; about 4 MiB per device for all users and add-ons; a typed pilot name would reach Cloudflare |
| **2. `save: self` + a save endpoint on the hub** | the page PUTs the save to the hub, keyed by `subject`; the hub writes it to the media share | the media share only; nothing leaves home | a small hub service with write access; LAN-only | new moving part on the hub; no save when the hub is down unless the local copy carries it |
| **3. Host saves that follow the creations folder** | OtterTube writes add-on saves into the parent-set network path, as it does creations | the family's own folder | an OtterTube change (new record route, conflict rule) | largest; a design of its own |

Recommendation: **pilot on mode 1**, with a neutral pre-seeded pilot name so no typed name is in the save. It is built,
works in a browser and on the desktop, and the three games are far under the limits. Decide between staying there and
mode 2 after the pilot, on the Owner's call about what may reach Cloudflare. The save text is the same in every mode, so
the choice does not change piece A.

"Sync to the media location that is already handled" maps to mode 2 or 3. Mode 2 fits an add-on today: the add-on's own
origin is the hub, so a same-origin PUT needs no OtterTube change, and `subject` is stable across devices. It does put a
writing service on the hub, which OtterTube's build-out plan ("the hub stays out of the loop") did not plan for; that
ruling would be amended for this.

## 5. Controls, a controller, filters

What exists (V):
- Touch or pen on the picture is a one-button Mac mouse (`www/src/components/game_screen.rs:3500-3520`).
- The on-screen layer: a joystick and labelled buttons per entry, each bound to a Mac key. It appears only when the entry
  enables it AND the screen matches `(hover: none) and (pointer: coarse) and (orientation: landscape)` or a short
  landscape window (`www/src/style.css:1750-1751`).
- A gamepad adapter that presses the same keys (`scripts/game-controls.mjs`), needing the picture to have focus.
- Picture scaling: crisp or smooth. The picture is drawn through WebGL shaders (`www/src/presentation.rs`).

| Game | Play needs | Plan |
|---|---|---|
| ClockWerx | four timed actions; menus by tap | existing layout (Swing, Bounce, Flip, Reverse); buttons sized for a child; pause button |
| Delirium | move, fire, bomb, thrust, reverse | existing layout (joystick + four); arcade pace on glass is the risk: judge by play |
| Blobbo | click a direction; menus | taps work as is; optional four-arrow pad bound to its keys once the keys are read from its settings |

To build:
1. **Show the layer by request, not by media query.** In OtterTube mode the layer is on whenever the entry has one. On the
   desktop's touch monitor the media query may not match (a mouse is attached), which would hide it (U).
2. **Layout per game in the entry** (position, size, which buttons), so a new game is data, not code.
3. **Multi-touch:** joystick and a button at once. Works in a browser; inside OtterTube's raw-touch add-on view it is
   unproven (OtterTube lists raw touch on add-on views as an open item) (U). This is the main feasibility test.
4. **Controller:** the adapter needs keyboard focus in the game's view; OtterTube in raw touch gives its window the keyboard
   only after a mouse click, by design. Test whether a pad reaches an add-on view; if not, it needs a small OtterTube change
   (focus the add-on view on gamepad input) (U).
5. **Filters:** add a picture option beyond crisp and smooth, as a fragment-shader pass (scanlines or a soft CRT look), chosen
   per entry with a parent-side override. Optional; after the pilot.

## 6. Piece B: serving it

The player needs its own origin root (V: root-relative URLs), and a home list needs https on a name whose every address is
private (V: `docs/ADDONS.md` section 5; loopback and public addresses are refused).

- **Hub (recommended).** It already serves OtterTube's web build and update channel through Caddy, LAN-only, with real
  certificates. Add one more LAN-only name (for example `macgames.<home name>`, a labelled exception, no wildcard) serving a
  read-only folder: the 35 MB bundle and the signed `addons.json`. Load on the hub: static files, fetched once per device and
  cached. Release step: a publish script from the dev PC, like the OtterTube update publish.
- **Dev PC** as the server: works for a pilot (Caddy locally with a LAN name), but every device then depends on this PC
  being on. Use it only if the hub is ruled out.
- The bundle holds original game files. LAN-only serving behind the home network is the same boundary as the hub's other
  private content, but Systemless `AGENTS.md` says preparation "does not authorize deployment". Serving it from the hub is
  therefore an explicit Owner decision, recorded before anything is published.
- Away from home the tile is greyed on a desktop and says "This app works at home" (V). That is acceptable for these games.

## 7. Piece C: OtterTube

- One home list, three entries (`save: host`, touch type per game). Signed with the list key; the parent adds the list once.
- Tests on the real touch monitor: the layer in raw touch, two fingers, a controller, leaving mid-game, user switch
  (the view must close and the next child must get their own save), Guest keeps nothing.
- `docs/DECISIONS.md` row "ClockWerx: no emulator" is amended: an emulator is acceptable where it has a fitted control
  layer and the play is judged good (the Owner, 2026-11-11). The HTML5 port stays the preferred route if it lands.
- Possible small changes, only if tests demand: gamepad focus for add-on views; the 4 MiB device cap if more games follow.

## 8. Order of work

| Step | What | Proves | Stop if |
|---|---|---|---|
| 0 | Decisions in section 9 | | |
| 1 | Slim build of the three games in its own folders; open it locally | the variant builds without touching the library | |
| 2 | Save text + namespacing + fake-host browser test | two children, two saves, restore works (ClockWerx first) | a game's progress cannot be captured as files |
| 3 | Control layer forced on; child-sized layouts; Blobbo taps | playable by touch in a plain browser | Delirium is not playable on glass: drop it from the first set |
| 4 | Serve from a LAN https name (dev PC first), signed home list, open in OtterTube desktop | the add-on handshake, raw touch, multi-touch, leaving, user switch | raw touch cannot drive an add-on view: needs OtterTube work first |
| 5 | Hub site + publish script; second device | a save follows the child to another device | |
| 6 | Controller, filter, more games | | |

Steps 1 to 3 touch only this worktree and can start now. Step 4 is the first that needs the Owner at the touch monitor.

## 9. Decisions for the Owner

1. Hub serves the three-game bundle on a LAN-only https name: yes or no (section 6).
2. Saves: start with OtterTube's own per-user save, syncing through the user service, with no typed names in it; decide the
   media-share route after the pilot (section 4). Or go straight to the hub save endpoint.
3. ClockWerx name entry: one pre-seeded neutral pilot per child, or let children type.
4. Blobbo: Full 1.0.1 (the registered copy in the library) is the one to ship at home: confirm.

### Decided by the Owner, 2026-11-11

1. Yes: the hub serves the bundle on a LAN-only https name. Serving a private network is not the "deployment" the
   Systemless guide withholds. Other sessions are working on the hub: coordinate before any hub change.
2. The player name should ideally be the child's own, so a child jumps straight in. An add-on is given only the private id,
   never a name (OtterTube's rule), so this needs either an OtterTube change (pass a display name to home add-ons) or the
   HTML5 port. Until then: a pre-seeded neutral pilot per child, no typing.
3. Blobbo Full 1.0.1, as far as recalled.
4. Proceed with the work.

## 10. Not known yet

- Whether the control layer and two-finger play work inside OtterTube's raw-touch add-on view (step 4).
- Where Delirium and Blobbo write scores and saved games, and whether the allow-list covers them (step 2).
- Whether a controller reaches an add-on view without an OtterTube change.
- Real-time pace of the three games on the kids' devices (only the dev PC has been measured).
- No game has had a browser save taken out and put back; step 2 is the first such test.

## Status, 2026-11-11 (after steps 1 to 3)

Steps 1, 2 and 3 are built on `research/ottertube-saves`, reviewed three rounds by
Codex Sol and Opus (medium), all findings fixed or declined (IPv6 origin spelling).

- Build: `scripts\Build-OtterTubeLink.ps1 -OtterTubeHost <origin>`; output only under
  `D:\SystemlessBuild\ottertube-link\`. Bundle 33.6 MB, three routes.
- Proof, headless Chrome against the fake host only: save test 72/72
  (`verify-r5-saves`), touch-only controls test 41/41 (`verify-r5-controls`).
- NOT proven: anything in real OtterTube (raw touch, two fingers in the add-on view,
  signed list, sync, device cap), real fingers and pace, sound.
- Touch rough edges found: Delirium's own pointer sits 56 lines below the finger;
  ClockWerx restart is Stop, OK, Play; Blobbo's stick moves several cells per push;
  Mac file dialogs and menus are small and all reachable by a child.
- Next: step 4 (LAN https name, signed home list, trial in OtterTube desktop).

## Status, 2026-11-11 (after step 6: scripts, stripped menus, controller)

Built on `research/ottertube-saves` through `2797be55`, two review rounds (Codex Sol
and Opus, medium), all findings fixed except the one below.

- Per-game data: `www/src/ottertube-games.json` (screens as region hashes, scripts,
  blocked controls and menu bar, tap offset, stick steps, controller mapping, boot
  patches), checked by `ottertube_data.rs`, run by `ottertube_play.rs`.
- Proof, headless Chrome against the fake host with a stubbed controller: controls
  78/78 (`verify-r7-controls`), scripts 26/26 (`verify-r7-scripts`), saves 72/72
  (`verify-r7-saves`).
- Open, deferred to the next builder round (Sol, recheck): a touch held back for a
  fresh screen look has no identity, so a cancelled touch still clicks and an older
  tap's timer can release a newer tap early (`ottertube_play.rs` ~527). Low: it only
  affects spots blocked on some other screen, and the result is a short click.
- Open, the Owner's call: Delirium writes its score table only on its own Quit; a new
  score is lost on Exit, Back or Home. Offered: Exit quits first (5 to 7 s) only when
  a score was entered that session.
- Blobbo Save once stored the game as "s" (a stray Drop key in the dialog); guarded
  by a name check and retry, root cause in the emulator's key handling not found.
- OtterTube, read from code only: Start and Guide go Home at once with an add-on up
  (no wait for a last save); the browser add-on frame's `allow` lacks `gamepad`.
- NOT proven: real OtterTube, a real controller, real fingers, sound.
- Hosting for the trial: the Owner offered this dev PC. An At home list needs a real
  certificate and a name resolving only to a private address (hosts file is
  honoured; loopback refused). Waiting on the Owner: use of the Cloudflare DNS token
  for the certificate, and one elevated hosts line.

## Status, 2026-11-19 (Delirium quit-first, one button owner; hosting on the hub)

Built on `research/ottertube-saves` through `1db48fcd`; reviews closed (round 6: Opus
nothing, Sol one MEDIUM, fixed; round 7 recheck: both nothing).

- The Owner's rulings, 2026-11-12: the hub serves the bundle at `macgames.<domain>`,
  LAN-only, certificate by Caddy's existing dns-01 token; Delirium quits first on Exit
  when a new score was entered this visit.
- Delirium: the detector is the name-entry screen seen during the visit (the score file
  is unchanged until the game quits). Measured quits: 0.43 s from the menu, 2.33 s from
  the name screen, 4.34 s mid-game, against a 10 s cap; no new score or Guest leaves in
  about 20 ms. Still lost: a score entered just before OtterTube's Start or Guide.
- Touch: held-back touches have an identity, and one press at a time owns the guest's
  mouse button (held-back or ordinary); only the owner moves or releases it.
- Proof, headless Chrome against the fake host: controls 78/78, scripts 40/40, saves
  72/72 (`verify-r9-*`); cargo test 143; two mutant builds caught. Known residual
  (Opus): an ordinary owner is not cleared on unmount; the kiosk mounts once per page.
- Hosting: the hub work is handed off in HomeHub
  `docs/HANDOFF_MACGAMES_SITE_2026-11-12.md`. The payload is assembled in
  `D:\SystemlessBuild\ottertube-link\site\` (ready marker `macgames-build.json`); the
  list's key is outside every repository.
- NOT proven: real OtterTube, a real https name, a real controller, real fingers, sound.

## Blobbo's "s" save: cause investigation, 2026-11-28 (HomeHub WI-233)

Question: why did Blobbo's Save once store the game as "s" (status of 2026-11-11 above)?
Answer: a likely cause, shown in the emulator but not proven against the real game. No
behaviour was changed; the guard stays.

**Most likely cause (U for the real game, V for the emulator mechanism).** A stale
auto-key for Drop, overtaken by Command-S:

1. Drop (the S key) is held to KeyThresh (16 ticks, about 267 ms). At that tick advance
   the emulator posts an auto-key "s" to the event queue, with no Command bit
   (`post_auto_key_if_due`, `src/systems/macintosh/trap/event.rs`, called from
   `advance_guest_tick` in `runner/mod.rs`). The run slice can end right after a tick
   advance, so the game may not poll before the page's next input.
2. In that gap the page lets go of S (the Save script takes the keys over) and the
   script presses Command-S.
3. The game's GetNextEvent picks the later key-down before the earlier auto-key: the
   Event Manager ranks key-downs (FIFO) above auto-keys (`toolbox_event_priority`, per
   Macintosh Toolbox Essentials pp. 2-18 to 2-19). The game opens Save.
4. The auto-key outlives its key's release by design (existing test
   `autokey_is_posted_when_ticks_advance_before_the_next_poll`), so the next event the
   native Save dialog takes (`service_standard_file_put_tracking` pops the queue front)
   is a plain "s". It replaces the selected "Untitled".

Evidence:
- Unit reproduction, committed as a characterization test:
  `standard_put_reads_an_auto_key_that_a_later_command_key_overtook`
  (`src/systems/macintosh/trap/toolbox/tests.rs`). It runs the four steps above against
  the dispatcher and ends with the dialog's name "s". It records the present behaviour
  and does not endorse it.
- Timing fits the observation. The controller test holds B (Drop) for 250 ms, about 15
  ticks, then releases B and presses R2 together
  (`www/scripts/verify-ottertube-controls-cdp.mjs`, "blobbo by controller"). With
  message latency, that release lands near the 16-tick threshold, which fits "once in
  six tries".
- The symptom is exact: one character over a fully selected default name, and that
  character is Drop's.

Ruled out (V, by reading the code; covered by existing tests where they exist):
- Page key owners (`KeyOwners::transitions`, `src/controller_router.rs`): a script's
  takeover sends S up before the script's Command-S, and a chord is let go in reverse
  (S before Command).
- Worker hold-down (`press`/`release`, `www/src/emulator-worker.js`, MIN_PRESS_TICKS 6):
  a deferred release is applied before the same key goes down again. Command and S
  pressed in one task share a start tick, and S's release is queued first.
- Worker command queue (`postSystemlessWorkerCommand`, `www/src/browser_bridge.rs`):
  order is kept. Only a trailing mouse move is coalesced.
- Emulator key-down de-duplication (`push_key_down_with_threshold`): it drops a down only
  while that key is still down. The page always sends the up first.
- A Command-modified "s" reaching the dialog: the dialog ignores characters typed with
  Command (`standard_file_put_key_action`). So the stray event was posted before Command
  went down, which matches an auto-key from Drop.

Not settled, and why nothing was changed:
- Inside Macintosh says auto-keys are generated "while the original key is still held
  down" and ranks them below key-downs, but does not say whether they sit in the OS
  queue. The emulator queues them eagerly, keeps them after release (a deliberate,
  tested choice), and still gives them the lower rank. That mix is what lets a later
  key-down overtake an earlier auto-key, and it reaches all 61 games. Changing it needs
  an Owner decision and a real-Mac reference. Possible changes: (a) keep a queued
  auto-key in FIFO order with key events; (b) drop queued auto-keys when a new
  non-modifier key-down is posted; (c) generate auto-keys only at poll time, while the
  key is still down (this reverses the existing survive-release test).
- Not reproduced with Blobbo itself: the game and the browser rig are not in this
  environment.

Guard decision: **the guard stays** (`save-confirm` in `src/ottertube-games.json`, test
`blobbo_save_checks_the_name_before_it_confirms`). The cause is not fixed, and the
guard handles this mechanism: the first dialog uses up the stale auto-key, and the
retried dialog opens clean. The same gap could put any printable held key into a Save
name, in any game whose Save comes from a script while a key may be held. If the
emulator's auto-key model changes, flip the characterization test and review the guard.

Fix, 2026-12-12 (Owner ruling 2026-12-07, option b): a new non-modifier key-down now
drops every auto-key still in the queue (`drop_queued_auto_keys` in
`src/systems/macintosh/trap/event.rs`, called where key-downs are posted). Auto-keys
still survive a plain key release, a modifier press and a repeated host key-down for a
key already held. The characterization test is flipped
(`standard_put_keeps_its_name_when_command_s_follows_a_stale_auto_key`: the dialog keeps
"Untitled"). The guard stays until the Owner checks Blobbo in the real game and decides
whether to remove it.

## The bundle's files and their URLs: one folder per release, 2026-12-15 (HomeHub WI-416)

Why: a browser keeps what it cached at a fixed URL. Before this change the slim bundle's wasm
and main module had hashed names but other scripts did not (`game-controls.mjs`,
`emulator-worker.js`, the renderer and OtterTube scripts, the stylesheets, `audio-worklet.js`,
the fonts and the disk images). After a rollback, a browser that had loaded the newer bundle
could pair one of those newer scripts with the older wasm.

What `scripts/package_library.py` writes for the OtterTube bundle now:

- **The page's own files** go into `releases/<id>/`. That covers Trunk's output, the scripts the
  packager adds, `manifest.webmanifest`, the icons, fonts and `private/*.img` with their previews.
  `<id>` is 16 hex digits of a SHA-256 over every file's path and contents. The same build
  packaged again gets the same folder; any change gets a new one, so a folder never changes.
  Packaging a bundle again checks its inputs first, then moves the files back and starts over; a
  run that refuses its inputs leaves the bundle as it was.
- **The page points at its folder** with `<meta name="systemless-asset-base"
  content="/releases/<id>/">`, first in its head. Every quoted root path in the page that names a
  moved file is rewritten into the folder; `/service-worker.js` keeps its fixed URL. The runtime
  maps the root paths compiled into the wasm (the emulator and renderer workers,
  `audio-worklet.js`, the disk images) through `paths::asset_path`. A page without the tag, such
  as the public site or a development build, still loads from `/`. Scripts in the folder reach
  their siblings by relative URL, and the stylesheet names its fonts relative to itself.
- **Files that keep a fixed URL:** `index.html` (the page behind `/clockwerx/`, `/delirium/` and
  `/blobbo/`, which the server always revalidates), `service-worker.js`, `private-library.json`,
  `ottertube-link.json`, `LICENSE-systemless.txt` and `_headers`, plus the signed `index.json`
  and `index.json.sig` added beside them. Reasons:
  - The service worker's script URL is its registration, so a per-release URL would register a
    second worker. The packaged worker is a no-op with no fetch handler, and a browser checks a
    worker script against the server itself.
  - `private-library.json` and `ottertube-link.json` are read by the server and the launchers,
    never by the page. The page takes its OtterTube origins from a meta tag.
- **`private-library.json`** keeps each `image_path` as the route compiled into the wasm
  (`private/clockwerx.img`) and adds `asset_base` (`releases/<id>/`). On disk an image is
  `<asset_base><image_path>`. Anything that checks or hashes the images in a bundle (the site's
  build record, the checks after a delivery) must read it there.
- **The full private library** (`Play-MacGames.cmd`, no `--ottertube-host`) keeps the flat
  layout. Its only server is the loopback `serve_library.py`, and its launcher, bundle selector
  and SpectreLaunch export read that layout.

**The check:** `scripts/release_urls.py` walks what the packaged page and its files reference:
HTML attributes and inline scripts, imports, workers, fetches and root-path strings in every
script, CSS `url()` and the manifest's icons. It reports any reference outside the release
folder, and any file the folder lacks. Packaging an OtterTube bundle runs it and refuses to
finish if it finds a problem. To check a bundle by hand, run `python scripts/release_urls.py
<dist>`. `scripts/test_release_urls.py` packages a bundle laid out as Trunk lays out
`www/index.html`, from the real page, scripts and Rust inline JavaScript. It also checks that the
browser's Rust names its own files only through `asset_path`.

**Rollback rule (replaces the one set at WI-411's deploy gate):** rolling back to an older
bundle is safe even after clients have loaded a newer one, as long as the three game routes
stay `no-cache`. Extract the older archive into the site folder as usual. The newer release
folder may stay; nothing names it any more, and a tab still open on it keeps working. This holds
between bundles packaged by this version or later. A bundle packaged before it used fixed names,
so the only safe rollback to one is to the last such bundle that clients loaded. The new
release never wrote those fixed names, so the browsers still hold that bundle's own copies.

Not proven by this change: a browser loading a sealed bundle from the hub, or a real rollback
there. The local proof used synthetic fixture images; see the WI-416 commit messages.
