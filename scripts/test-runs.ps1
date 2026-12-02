# The runs that check a build with the game before it goes to main: one after another, each with
# its settings, what to do in it, and its log. Read the logs with scripts\check-runs.ps1.
#   scripts\test-runs.ps1 -Exe <path of your own copy's executable>            all runs, in order
#   scripts\test-runs.ps1 -Exe <path> -Run defaults,filephys                   only these
#   scripts\test-runs.ps1 -Exe <path> -Run next                                the runs that follow the first round
#   scripts\test-runs.ps1 -Exe <path> -Run corpus                              the runs that came of reading the Whiplash corpus
#   scripts\test-runs.ps1 -Exe <path> -Run fixes                               the runs for the fixes of the night of 2026-11-28
#   scripts\test-runs.ps1 -Exe <path> -Run mj                                  the runs for what was ported on 2026-11-29
#   scripts\test-runs.ps1 -List                                           what the runs are
# Before each run it says what to do and waits for Enter (s skips the run, q ends). Close the game
# by its window when the run's time is up; the script then asks what you saw (one line, kept
# beside the log) and goes on to the next run.
# -Out      where the logs go (target\runs)
# -NoAsk    no questions: each run starts at once and nothing is asked after it
# -Quiet    the console shows warnings, errors and the frame lines only (the log has every line)
# -Build    diag (the default, with the memory and A/B lines the checks read) or release
# Do not build or run tests while a run is going: on 32 GB the compiler takes the commit the
# title needs and the run ends ("The paging file is too small").
param(
    [string]$Exe,
    [string[]]$Run = @('all'),
    [switch]$List,
    [string]$Out,
    [switch]$Quiet,
    [switch]$NoAsk,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    # (For trying the script itself: another script in play.ps1's place.)
    [string]$Play
)

# The runs. `Gate`: its checks must pass before the build goes to main (it is what everyone runs,
# with nothing set). The others each turn ONE new thing on: a fault in one of them is that
# switch's, and the switch stays off.
$runs = @(
    @{ Name = 'warmup'; Gate = $true; Minutes = 0
       More = @{ VICTORY_PIPELINE_LOWEST = '0'; VICTORY_PIPELINE_WORKERS = '12'; VICTORY_PIPELINE_SLOW = '0' }
       About = 'The first start of this build: every shader is translated again and every pipeline made anew.'
       Do = 'Load your save and stand still until the picture is whole and steady (the frame line''s "being made" is 0); it can take many minutes. Then walk for a minute and close the game. No frame time of this run counts.'
       Look = 'Does it start, load and show a whole picture.' }
    @{ Name = 'defaults'; Gate = $true; Minutes = 10
       More = @{}
       About = 'Nothing set: what goes to main. The translator fixes, the texture-barrier fix, the slot fixes and the new log lines are all in this run.'
       Do = 'The usual route: a minute standing where you load, then walking, then a drive past traffic; go to the sea or a shore once (the ocean''s read-back) and indoors once.'
       Look = 'Anything wrong that was right before: vehicles (paint, panels), textures black or wrong, flicker, the water, faces and clothes, the HUD.' }
    @{ Name = 'filephys'; Minutes = 10
       More = @{ VICTORY_FILE_PHYSICAL = '1' }
       About = 'The title''s physical memory in temporary files instead of the page file (about 6 GB off the commit limit). Needs about 7 GB free in %TEMP%.'
       Do = 'The usual route, as in "defaults".'
       Look = 'Hitches or long stalls (the disk is written), textures arriving late, anything black.' }
    @{ Name = 'blocks'; Minutes = 10
       More = @{ VICTORY_TEXTURE_BLOCK_MB = '8'; VICTORY_TEXTURE_PLACE = 'fullest' }
       About = 'Texture blocks of 8 MiB that drain. This died 9 s after the start before the barrier fix.'
       Do = 'The usual route with a drive: streaming is what fills and empties blocks.'
       Look = 'Does it start at all; textures black for a frame; a crash.' }
    @{ Name = 'bvhmiss'; Minutes = 5
       More = @{ VICTORY_BVH_MISS = '1' }
       About = 'With the ray-tracing builder off, rays miss instead of walking unbuilt memory. Some shaders are translated once more.'
       Do = 'Go where plants looked purple or shade had bluish blotches; then one dim room.'
       Look = 'Plants and shade: green and even, or as before? Dim rooms: darker than before?' }
    @{ Name = 'sweep'; Minutes = 10
       More = @{ VICTORY_HOST_TEXTURE_SWEEP = '1'; VICTORY_POOL_STATS = '1' }
       About = 'Copies of textures whose title memory is no longer mapped are let go after a second; and the count of small textures.'
       Do = 'The usual route with a drive, and turn back the way you came once (textures needed again).'
       Look = 'Textures that come back late or black after turning back.' }
    @{ Name = 'slab'; Minutes = 5
       More = @{ VICTORY_DYNAMIC_SLAB = '128' }
       About = 'A list takes its descriptor slots 128 at a time.'
       Do = 'The usual route with the busiest place you know (most draws).'
       Look = 'Objects missing or flickering in busy scenes.' }
    @{ Name = 'chunk'; Minutes = 4
       More = @{ VICTORY_AB = '20,VICTORY_WIDE_CHUNK'; VICTORY_WIDE_CHUNK = '16' }
       About = 'A/B, 20 s phases: refreshes handed to the helper threads 16 at a time.'
       Do = 'STAND STILL outdoors in a busy place for the whole run, camera still. Do not move: the phases are compared.'
       Look = 'Flicker that comes and goes every 20 s.' }
    @{ Name = 'holdpages'; Minutes = 4
       More = @{ VICTORY_AB = '20,VICTORY_ASK_HOLD_PAGES'; VICTORY_CRITICAL_PATH = '1' }
       About = 'A/B, 20 s phases: the write watch''s askings hold only their pages.'
       Do = 'STAND STILL in the same place as in "chunk" for the whole run.'
       Look = 'Flicker or wrong geometry that comes and goes every 20 s.' }
    @{ Name = 'askfirst'; Minutes = 6
       More = @{ VICTORY_AB = '20,VICTORY_ASK_FIRST'; VICTORY_ASK_HOLD_PAGES = '1'; VICTORY_CRITICAL_PATH = '1' }
       About = 'A/B, 20 s phases: the asking begun early on a thread of its own.'
       Do = 'STAND STILL in the same place for 3 minutes, then walk the same short stretch back and forth for 3.'
       Look = 'Flicker, stale or wrong geometry in the on phases: if any, this switch is dropped.' }
    @{ Name = 'framegen'; Minutes = 3; FrameGen = $true
       More = @{ VICTORY_PANEL = '1' }
       About = 'Frame generation, as before, with the panel (F3): its badge says "X2 FG" while frames are generated.'
       Do = 'Walk and turn the camera; open the map or the phone once.'
       Look = 'The panel''s badge; the HUD and the panel sharp or smeared; anything new against the last -FrameGen run.' }
    @{ Name = 'kbm'; Minutes = 3
       More = @{ VICTORY_KBM_PC = '1' }
       About = 'Keyboard and mouse as the pad: W A S D, F2 or ~ locks the mouse for looking, Esc or P frees it; left button fire, right button aim.'
       Do = 'Unplug or leave the pad alone. Walk with the keys, lock the mouse and look around, open the pause menu and come back.'
       Look = 'Does looking work and stop when unlocked; does the cursor hide and come back.' }
    @{ Name = 'tearing'; Minutes = 2; Corpus = $true
       More = @{ VICTORY_ALLOW_TEARING = '1'; VICTORY_VSYNC = '0' }
       About = 'Presents that may tear (for displays with variable refresh).'
       Do = 'Walk and turn the camera; change between windowed and full screen once if you use that.'
       Look = 'A picture at all after the change of window; tearing is expected.' }
    # The two below are not part of "all": they look for a flicker of the whole picture. Every
    # frame is read back and compared with its neighbours (slower), and the pictures around a
    # frame that differs from both in a quarter of its blocks or more are saved.
    @{ Name = 'flicker'; Minutes = 8; Extra = $true
       More = @{ VICTORY_POP_WATCH = '60-900'; VICTORY_POP_MIN_BLIPS = '220'; VICTORY_POP_FOLDER = '{out}\flicker-pictures' }
       About = 'This build with nothing else set, every frame compared with its neighbours: catches the split-second flicker of the whole picture.'
       Do = 'Go where you saw the flicker and STAND STILL with the camera still (a moving camera hides it from the comparison). Stay several minutes; note the clock time when you see one.'
       Look = 'Each flicker you see: say how many and roughly when.' }
    @{ Name = 'flicker-main'; Minutes = 8; Extra = $true; Worktree = '.claude\worktrees\main-check'
       More = @{ VICTORY_POP_WATCH = '60-900'; VICTORY_POP_FOLDER = '{out}\flicker-main-pictures' }
       About = 'The same with the build of main from before this work (its own executable and its older shader cache): does main flicker too?'
       Do = 'The same place and the same standing still as in "flicker", as long.'
       Look = 'Each flicker you see: say how many and roughly when.' }
    # The runs after the first round (-Run next), for memory first: each builds on a trial that
    # passed. Compare their private bytes and "left to commit" with "defaults".
    @{ Name = 'small'; Minutes = 10; Extra = $true; Next = $true
       More = @{ VICTORY_POOL_SMALL = '1'; VICTORY_POOL_STATS = '1' }
       About = 'Small textures at multiples of 4 KiB in their blocks: by the count of the first round they hold 3.5 GB and would hold 0.9. Off since two lost devices on 2026-11-25; the likely cause was fixed since.'
       Do = 'The usual route with a drive: streaming makes and frees small textures. If the picture freezes and the game ends, that is the answer too.'
       Look = 'A crash or a freeze; small textures wrong (signs, decals, clothes, faces).' }
    @{ Name = 'sweepblocks'; Minutes = 10; Extra = $true; Next = $true
       More = @{ VICTORY_HOST_TEXTURE_SWEEP = '1'; VICTORY_TEXTURE_BLOCK_MB = '8'; VICTORY_TEXTURE_PLACE = 'fullest' }
       About = 'The two memory trials that passed, together: dead copies let go AND blocks small enough to empty, so that what is let go comes back as commit.'
       Do = 'The usual route with a drive, and turn back the way you came once.'
       Look = 'Textures late or black after turning back; a crash.' }
    @{ Name = 'lean'; Minutes = 15; Extra = $true; Next = $true
       More = @{ VICTORY_HOST_TEXTURE_SWEEP = '1'; VICTORY_TEXTURE_BLOCK_MB = '8'; VICTORY_TEXTURE_PLACE = 'fullest'; VICTORY_POOL_SMALL = '1'; VICTORY_POOL_STATS = '1'; VICTORY_BVH_MISS = '1' }
       About = 'Everything that passed, together, for longer: the candidate for the next defaults. Run it only if "small" and "sweepblocks" both went well.'
       Do = 'The usual route, 15 minutes, with a drive, the shore and a room.'
       Look = 'Anything wrong at all: this is what would become the default.' }
    @{ Name = 'vsync'; Minutes = 5; Extra = $true; Next = $true
       More = @{ VICTORY_VSYNC = '1' }
       About = 'Every present waits for the display''s refresh: does the split-second flicker of the whole picture go away? (It is in main too, and not in the frames we render.)'
       Do = 'Stand where you saw the flicker, camera still, as in the "flicker" run.'
       Look = 'Flickers: fewer, none, or as before. Also say what the display is and whether FreeSync / variable refresh is on.' }
    # The runs that came of reading the Whiplash corpus on 2026-11-28 (-Run corpus): no build is
    # needed for them, each sets one thing. Compare with "lean" (the defaults of today).
    @{ Name = 'burylag'; Minutes = 20; Extra = $true; Corpus = $true
       More = @{ VICTORY_BURY_LAG = '16' }
       About = 'NOW A DEFAULT of play.ps1 (2026-11-28), so this run is "defaults" by another name. Host lists are reset 16 landed submissions after their own, not 64: fewer alive, and their command memory (blocks of 32 MB, 5.4 GB in "lean") with them. Another AMD tester: about 2 GB less. The lag was put in against lost devices.'
       Do = 'The usual route for 20 minutes, with a drive, the shore and a room: as "lean".'
       Look = 'A freeze and the game ending (a lost device): that is the answer too. Anything drawn wrong that was right.' }
    @{ Name = 'portrt'; Minutes = 5; Extra = $true; Corpus = $true; RayTracing = $true
       More = @{ VICTORY_AB = '20,VICTORY_PORT_RT'; VICTORY_RT_STAMPS = '1' }
       About = 'With -RayTracing. A/B, 20 s phases: the wait of the submitting thread for one small fill of upload memory (21-31 ms every second frame on another RX 9070 XT) taken away. Shaders may be translated once more at the start.'
       Do = 'Wait until the picture is whole, then STAND STILL outdoors with the camera still for the whole run: the phases are compared.'
       Look = 'Lighting that changes every 20 s, flicker, anything black in the on phases.' }
    @{ Name = 'samplers'; Minutes = 6; Extra = $true; Corpus = $true
       More = @{ VICTORY_LIBRARY_STATIC_SAMPLERS = '0' }
       About = 'Pipelines whose programs read fixed samplers are made anew at each start, not taken from the library of an earlier one (on an NVIDIA card those read the wrong samplers: recoloured plants). The start takes longer: wait for the picture.'
       Do = 'Wait until the picture is whole (the frame line''s "being made" is 0). Then go where faces at a middle distance looked green or wrong, and to plants that had odd colours.'
       Look = 'Faces at a middle distance and plants: right now, or as before?' }
    @{ Name = 'pipewait'; Minutes = 8; Extra = $true; Corpus = $true
       More = @{ VICTORY_PIPELINE_WAIT_MS = '50' }
       About = 'A frame waits at most 50 ms for pipelines being made, not 500: three of the long frames of earlier runs were one such wait each.'
       Do = 'The usual route with a drive into parts of the map you have not been in today (new pipelines).'
       Look = 'Hitches: fewer or as before. Objects missing for a moment where they were not (their pipeline was not waited for).' }
    # The runs for the fixes of the night of 2026-11-28 (-Run fixes), in this order: the first is
    # this build's first start (every shader translated again: the translator's version is 5).
    @{ Name = 'fixes'; Minutes = 0; Extra = $true; Fixes = $true
       More = @{ VICTORY_PIPELINE_LOWEST = '0'; VICTORY_PIPELINE_WORKERS = '12'; VICTORY_PIPELINE_SLOW = '0' }
       About = 'The first start with the fixes: every shader is translated again and every pipeline made anew. The translator fixes and the face formula pass''s integer pipeline are on with nothing set.'
       Do = 'Load your save and stand still until the picture is whole (the frame line''s "being made" is 0); it can take many minutes. Then go to people: look at faces close, at a middle distance and far, and stay there a minute (remember the place: the next run goes back to it). Then a short walk and a drive past traffic. LAST: open the pause menu and close it again, twice (another tester''s game ends there), then close the game. No frame time of this run counts.'
       Look = 'Faces at a middle distance: right now, or green / wrong as before? Anything that was right and is wrong now (vehicles, plants, water, clothes, the HUD). Did the pause menu end the game?' }
    @{ Name = 'faces0'; Minutes = 4; Extra = $true; Fixes = $true
       More = @{ VICTORY_FORMULA_INTEGER = '0' }
       About = 'The face formula pass''s integer pipeline turned off: the same place as in "fixes", to see that a change of the faces is this fix''s and nothing else''s.'
       Do = 'Go to the same people at the same distances as in "fixes" and stay a minute; then close the game.'
       Look = 'Faces at a middle distance against the run before: the same, or worse here?' }
    @{ Name = 'quadguard'; Minutes = 6; Extra = $true; Fixes = $true
       More = @{ VICTORY_QUAD_GUARD = '1' }
       About = 'OFF unless set. Pixel programs that read a neighbouring pixel inside a branch take their own value where the neighbour is not running, in place of a stale one (5,587 of the title''s shaders have such reads). The pixel shaders are translated once more at the start: wait for the picture. Its price would show as shimmering or over-sharp texture at the edges of leaves and fences.'
       Do = 'Wait until the picture is whole. Then: the faces again; cars in the sun (paint, glass); bright lights and the sun through trees (bloom); plants, fences and hair close up.'
       Look = 'White or bright specks, faces, car paint: better, worse or the same as in "fixes"? Edges of leaves, fences and hair: shimmer or over-sharp?' }
    @{ Name = 'awake'; Minutes = 5; Extra = $true; Fixes = $true
       More = @{ VICTORY_CARD_AWAKE = 'turns' }
       About = 'play.ps1 keeps the card''s clocks up between submissions; here it is on for 20 s and off for 20 s in turns. On an NVIDIA card the frame rate was HIGHER with it off (19.0 against 17.4), and it was never measured here.'
       Do = 'Wait until the picture is whole, then STAND STILL outdoors with the camera still for the whole run: the turns are compared.'
       Look = 'Does the picture run smoother or rougher every 20 s?' }
    @{ Name = 'rtanswer'; Minutes = 6; Extra = $true; Fixes = $true; RayTracing = $true
       More = @{ VICTORY_BVH_TRACE = '1' }
       About = 'With -RayTracing: the two ray-tracing fixes are on (a structure''s compacted size answered at once, so that a structure is not copied over its neighbours; structure views in heap memory give their address). The ray-tracing shaders are translated again at the start.'
       Do = 'Wait until the picture is whole. A minute standing outdoors, then walk into a lit interior and out again, then a short drive. The same route in the next two runs.'
       Look = 'White specks: fewer, none, or as before? Lighting indoors. How it runs against ray tracing before.' }
    @{ Name = 'rtanswer0'; Minutes = 6; Extra = $true; Fixes = $true; RayTracing = $true
       More = @{ VICTORY_BVH_TRACE = '1'; VICTORY_BVH_SIZE_ANSWER = '0' }
       About = 'With -RayTracing and the size answer turned OFF: the comparison for "rtanswer" (the structure views'' fix stays on).'
       Do = 'The same route as in "rtanswer".'
       Look = 'White specks and the lighting against the run before: more here?' }
    @{ Name = 'rtfaults'; Minutes = 6; Extra = $true; Fixes = $true; RayTracing = $true
       More = @{ VICTORY_BVH_TRACE = '1'; VICTORY_BVH_FAULTS_ALL = '8192' }
       About = 'With -RayTracing: four times as many pages may be brought in for the ray walkers (the 2,048 allowed were all taken in 32 of 34 samples of the last ray-tracing run, and 120-131 pages a frame had no copy).'
       Do = 'The same route as in "rtanswer".'
       Look = 'White specks against "rtanswer". Does the game stall or end (memory)?' }
    # The runs for what was ported from another fork on 2026-11-28, midnight (-Run gray). Everything
    # ported that changes behaviour is OFF unless set; the first run sets nothing but the new lines.
    @{ Name = 'graybase'; Minutes = 6; Extra = $true; Gray = $true
       More = @{ VICTORY_THREAD_CPU = '1' }
       About = 'Nothing new turned on: the new lines only (where the submitting thread stands, its preparing split further, a line for every frame of 100 ms or more, our buffers alive by kind). The baseline for the runs after it.'
       Do = 'A minute standing where you load, then the usual walk and a drive past traffic. Remember the route: "cardkb", "cast" and "flipup" take it again.'
       Look = 'Anything wrong that was right before (nothing should differ from the last build).' }
    @{ Name = 'cuts'; Minutes = 8; Extra = $true; Gray = $true
       More = @{ VICTORY_AB = '20,VICTORY_KNOWN_FIRST,VICTORY_RETIRE_ONCE,VICTORY_RESET_ASIDE' }
       About = 'Three small cuts to the submitting thread''s own work, each on and off in turns of 20 s (eight combinations, 160 s a round): refreshes known to copy nothing set aside first, a repeated retire let go at once, list resets left to the helper thread.'
       Do = 'Wait until the picture is whole, then STAND STILL in a busy place (traffic and people in view) with the camera still for the whole run: the turns are compared.'
       Look = 'Anything flashing, missing or black as the turns change every 20 s.' }
    @{ Name = 'cutsall'; Minutes = 8; Extra = $true; Gray = $true
       More = @{ VICTORY_KNOWN_FIRST = '1'; VICTORY_RETIRE_ONCE = '1'; VICTORY_RESET_ASIDE = '1'; VICTORY_PRESIZE = '1'; VICTORY_CARD_DIRTY_LIST = '1' }
       About = 'All five cuts on for the whole run: does the picture stay right and the game hold while moving.'
       Do = 'The usual route with a drive, the sea or a shore once and indoors once.'
       Look = 'Anything wrong that was right in "graybase": objects stale or frozen in place, textures wrong, a crash.' }
    @{ Name = 'cardkb'; Minutes = 6; Extra = $true; Gray = $true
       More = @{ VICTORY_CARD_BUFFERS_MIN_KB = '64' }
       About = 'The title''s buffers from 64 KiB up keep their copy in the card''s memory (now: from 2 MiB), so the submitting thread no longer snapshots and compares 42-44 MB a frame of them (about 3 ms). Its price is card memory, which counts as commit: watch "left to commit".'
       Do = 'The same route as "graybase".'
       Look = 'Textures arriving late or black (the card fuller), stalls, the game ending (memory).' }
    @{ Name = 'cast'; Minutes = 6; Extra = $true; Gray = $true
       More = @{ VICTORY_ALIAS_CAST = '1' }
       About = 'The title''s packed light (written as whole numbers, read as colours) is read in place through a format cast, not copied into a buffer and a second texture at every change: about 0.3-0.5 GB less card memory by estimate. A test on this card showed the cast gives the right values.'
       Do = 'The same route as "graybase"; look at the sky, at light bouncing indoors and at shaded sides of buildings and cars.'
       Look = 'The sky, ambient and bounced light, reflections: the same as in "graybase"? Anything black, rainbow-coloured or blocky.' }
    @{ Name = 'flipup'; Minutes = 6; Extra = $true; Gray = $true
       More = @{ VICTORY_FLIP_AFTER_UPLOAD = '1' }
       About = 'A texture slot keeps its old texture until the new one''s upload has run (at most 8 s), where it could show a copy nothing had been put in yet: textures black for a moment while streaming.'
       Do = 'The same route as "graybase", and drive fast through parts of the map you have not been in today (streaming).'
       Look = 'Textures black for a moment as they stream in: fewer than in "graybase"? Textures staying blurry or old for longer than before?' }
    @{ Name = 'thinmore'; Minutes = 5; Extra = $true; Gray = $true
       More = @{ VICTORY_AB = '20,VICTORY_THIN_MORE' }
       About = 'Ten threads translating the title''s draw lists in place of eight, on and off in turns of 20 s. The eight are 72-89 % busy and the submitting thread stands 5-12 ms a frame; whether it stands at lists is what "graybase" says.'
       Do = 'Wait until the picture is whole, then STAND STILL in a busy place with the camera still for the whole run.'
       Look = 'Does the picture run smoother or rougher every 20 s?' }
    @{ Name = 'pack'; Minutes = 5; Extra = $true; Gray = $true
       More = @{ VICTORY_BUDGET_PACK = '1' }
       About = 'Each list''s small indirect budget is a slot of a shared buffer, not a 64 KiB buffer of its own: up to about 95 MB less commit.'
       Do = 'The usual walk and a drive past traffic.'
       Look = 'Objects missing or flickering (props, plants, crowds: they are drawn by indirect draws).' }
    # The runs for what was ported from another line on 2026-11-29 (-Run mj). Two fixes aimed at
    # skin and tattoos are ON with nothing set (16-bit values through tables as whole numbers; a
    # texture copy cut to the level it goes into); the rest counts or is off unless set.
    @{ Name = 'mjwarm'; Minutes = 0; Extra = $true; Mj = $true
       More = @{ VICTORY_PIPELINE_LOWEST = '0'; VICTORY_PIPELINE_WORKERS = '12'; VICTORY_PIPELINE_SLOW = '0' }
       About = 'The first start of this build (translator version 7): every shader is translated again and every pipeline made anew.'
       Do = 'Load your save and stand still until the picture is whole and steady (the frame line''s "being made" is 0); it can take many minutes. Then close the game. Nothing of this run counts.'
       Look = 'Does it start, load and show a whole picture.' }
    @{ Name = 'mjbase'; Minutes = 8; Extra = $true; Mj = $true
       More = @{}
       About = 'Nothing set: the two fixes for skin and tattoos are on, and the new lines count (copies cut to their level, slots whose swap was lost, bakes that sampled what was not on the card, which of the resolve''s two views is depth, the refreshes'' own work and standing).'
       Do = 'Go to people: several faces close up, bare arms and tattoos, a crowd. Then a minute standing in a busy place. Remember the route: "halves0", "clip0" and "keptsweep" take it again.'
       Look = 'Skin, tattoos and faces: wrong on anyone? Note the time on the clock when you see one. Anything else that was right before and is wrong now.' }
    @{ Name = 'halves0'; Minutes = 6; Extra = $true; Mj = $true
       More = @{ VICTORY_HALF_VIEWS = '0' }
       About = 'The comparison for "mjbase": 16-bit values through tables as before (the one face program''s own fix stays). Its first start translates the shaders again (a cache of its own): wait for "being made" 0 before judging.'
       Do = 'The same people and places as "mjbase".'
       Look = 'Skin, tattoos and faces against "mjbase": worse here, the same, or better?' }
    @{ Name = 'clip0'; Minutes = 6; Extra = $true; Mj = $true
       More = @{ VICTORY_COPY_CLIP = '0' }
       About = 'The comparison for "mjbase": texture copies larger than the level they go into are passed whole as before (they are still counted).'
       Do = 'The same people and places as "mjbase".'
       Look = 'Skin and tattoos against "mjbase": worse here, the same, or better?' }
    @{ Name = 'keptsweep'; Minutes = 6; Extra = $true; Mj = $true
       More = @{ VICTORY_KEPT_SWEEP = '120' }
       About = 'A texture slot left showing another texture after its swap was lost is made again from its own after 120 frames (with nothing set such slots are only counted). Worth it only if "mjbase" counted lost swaps.'
       Do = 'The same people and places as "mjbase", and a drive (streaming).'
       Look = 'Wrong textures on skin, arms or objects that stay wrong: fewer than in "mjbase"? Any texture flashing to another one.' }
    @{ Name = 'beside'; Minutes = 8; Extra = $true; Mj = $true
       More = @{ VICTORY_AB = '20,VICTORY_STORE_BESIDE,VICTORY_COPY_BESIDE' }
       About = 'The title''s writes into guarded memory are done through our own view without opening the block (no protection change, no wait for the guards'' lock), on and off in turns of 20 s (four combinations). The switches were in the tree and never run.'
       Do = 'Wait until the picture is whole, then STAND STILL in a busy place (traffic and people in view) with the camera still for the whole run: the turns are compared.'
       Look = 'Anything flashing, stale, frozen or black as the turns change every 20 s; a crash.' }
    @{ Name = 'noreset'; Minutes = 5; Extra = $true; Mj = $true
       More = @{ VICTORY_AB = '20,VICTORY_ASK_NORESET' }
       About = 'An asking of the write watch resets only the pages it found written, on and off in turns of 20 s (the askings are about 5 ms of the submitting thread''s frame).'
       Do = 'Wait until the picture is whole, then STAND STILL in a busy place with the camera still for the whole run.'
       Look = 'Anything stale or frozen (an object that stops moving, a texture that does not update) every 20 s.' }
    @{ Name = 'ports67'; Minutes = 8; Extra = $true; Mj = $true
       More = @{ VICTORY_AB = '20,VICTORY_PORT_GUARD,VICTORY_PORT_JOURNAL' }
       About = 'Renderer ports 6 and 7 together, on and off in turns of 20 s (four combinations): each was measured alone with no gain, never both in the world. They bear on the refreshes ahead of writes (12 ms) and the wait for the heaps'' records (3.7 ms).'
       Do = 'Wait until the picture is whole, then STAND STILL in a busy place with the camera still for the whole run.'
       Look = 'Anything flashing, stale or black as the turns change every 20 s; a crash.' }
    @{ Name = 'truedepth'; Minutes = 5; Extra = $true; Mj = $true
       More = @{ VICTORY_AB = '20,VICTORY_AMBIENT_TRUE_DEPTH' }
       About = 'The stand-in for bounced light reads the scene''s depth from the resolve''s other view, on and off in turns of 20 s. CHANGES THE PICTURE (no ray tracing): only worth it if "mjbase" says the view read today is a stencil plane.'
       Do = 'Stand indoors in a lit room with corners, furniture and a person in view, camera still; then the same outdoors in shade.'
       Look = 'Every 20 s: do creases and corners get shading, do walls and skin look less banded, or does the light go wrong or switch off?' }
    @{ Name = 'rtstamps'; Minutes = 8; Extra = $true; Mj = $true; RayTracing = $true
       More = @{ VICTORY_RT_STAMPS = '1'; VICTORY_BVH_TRACE = '1' }
       About = 'With -RayTracing: the card''s time by pass (builder, walks, the rest, the twelve longest pipelines), now that the size answer is on; and whether placed pages keep their number (on with nothing set).'
       Do = 'A minute standing where you load, then the usual walk; stay the whole 8 minutes (does one pass grow over the run?).'
       Look = 'White specks, dark patches, the lighting indoors. Does it get slower over the run?' }
    @{ Name = 'rtband'; Minutes = 5; Extra = $true; Mj = $true; RayTracing = $true
       More = @{ VICTORY_AMBIENT_RT = '0.7,8' }
       About = 'With -RayTracing: the ceiling on the title''s traced light is lifted (0.7,8 for 0.7,1.5); the floor that covers black holes stays.'
       Do = 'A cutscene or an interior you know to be darker with ray tracing than without, and the same walk as "rtstamps".'
       Look = 'Cutscenes and rooms: as bright as without ray tracing now? Anything blown out or with white specks.' }
    # ONE RUN for the vehicles' missing panels and black paint (-Run repanels). On 2026-11-28 a
    # run with the reach at 1 MiB had them right ("textures/panels looked good"); the default
    # since is a cheaper 256 KiB. This is 1 MiB again, in the cheaper form, with two other
    # suspects flipping so that the log names the one at fault if it is not the reach.
    @{ Name = 'repanels'; Minutes = 8; Extra = $true
       More = @{ VICTORY_ROOT_REACH_KB = '1024'; VICTORY_LEADS = '1' }
       About = 'ONE RUN for the vehicles: a view that ends within 1 MiB of its 4 MiB line gets a window over the line (256 KiB today), so that what a vehicle''s programs read past the line is the title''s bytes and not zeros. Nothing new built; no picture cost; watch "left to commit". (The first form of this run also flipped VICTORY_KEEP_SHOWN, which the A/B helper turns fully OFF in half its phases: black flicker everywhere. Taken out.)'
       Do = 'Go where trucks and vans drive or are parked (the places you saw panels missing) and stay among them for the whole run; walk round a few, near and far.'
       Look = 'Are panels (doors, hoods, bodies) and paint right on EVERY truck and van now? If one is wrong, say which kind of vehicle and what is missing.' }
    # ONE RUN for the two things built from the Fluxer reading of 2026-11-29 (-Run cpu1): the
    # threads a frame goes through one priority step higher, flipping every 20 s (its off is the
    # plain off), and the title's pools in sections of 2 MiB for the whole run (read once; the
    # 185 MB heap of port 1 stays one section). Compare the long frames with reall-warm.log.
    @{ Name = 'cpu1'; Minutes = 12; Extra = $true
       More = @{ VICTORY_AB = '20,VICTORY_WORK_PRIORITY'; VICTORY_THREAD_CPU = '1'
                 VICTORY_SECTION_PIECE_MB = '2' }
       About = 'ONE RUN, two new things: our submitting thread at highest priority and its landing, sending and translating threads above normal, on and off every 20 s (another 9070 XT owner: 47.5 to 45.2 ms); and the title''s memory pools in sections of 2 MiB in place of 256 MB for the whole run (another fork: frames over 100 ms from about 50 a run to 2-12). The picture must be the same.'
       Do = 'Stand still where you load for the first 6 minutes (no input: the phases are compared), then drive 6 minutes through traffic, turning round now and then (the long frames).'
       Look = 'Sound: any crackle or drop-out in some 20 s stretches and not others (the priorities). Anything that fails to load or a slower start (the sections). Hitches while driving: fewer than usual?' }
    # ONE RUN for the title's constant buffers on 256 bytes (-Run cbv; ported from ReVIctory on
    # 2026-11-29 after a developer's claim of 64.5 -> 38.9 ms). The title's code is patched at
    # load for the whole run (byte-checked; "all": six places and two allocation entries; a ring
    # of 64 pages in place of 32), and VICTORY_CBV_DIRECT, which binds the title's own table
    # slots in place of making each table afresh, flips every 20 s (its off is the plain off).
    # "cbv256" is the same with the six places only: run it if "cbv" does not start or looks wrong.
    @{ Name = 'cbv'; Minutes = 10; Extra = $true
       More = @{ VICTORY_TITLE_CBV_ALIGN = 'all'; VICTORY_TITLE_RING_PAGES = '64'
                 VICTORY_AB = '20,VICTORY_CBV_DIRECT' }
       About = 'ONE RUN: the title is patched at load to put its per-draw constant buffers on 256 bytes, and every 20 s our layer turns on and off binding them where the title has them (no copy, no table made afresh: 18,000 tables a frame today). The picture must be the same in both halves.'
       Do = 'Stand where you load for 5 minutes (traffic and people around if you can), then walk and drive for 5.'
       Look = 'In some 20 s stretches and not others: props, people or cars flickering, popping, drawn with wrong colours or in wrong places; anything frozen. Hitches of a different kind than usual (the title waiting for its ring).' }
    @{ Name = 'cbv256'; Minutes = 10; Extra = $true
       More = @{ VICTORY_TITLE_CBV_ALIGN = '256'; VICTORY_TITLE_RING_PAGES = '64'
                 VICTORY_AB = '20,VICTORY_CBV_DIRECT' }
       About = 'As "cbv", with the title patched at its six per-draw places only (not the two allocation entries).'
       Do = 'As "cbv".'
       Look = 'As "cbv".' }
    # "cbva": the other fork's own patch (5 bytes in the ring's fast path: every reservation rounded
    # up to 256 bytes, so the callers "cbv" does not reach are on 256 too), alone, the ring 24 MiB.
    @{ Name = 'cbva'; Minutes = 15; Extra = $true
       More = @{ VICTORY_TITLE_CBV_ALIGN = 'alloc'; VICTORY_TITLE_RING_PAGES = '96'
                 VICTORY_AB = '20,VICTORY_CBV_DIRECT' }
       About = 'As "cbv", with the patch a developer of another fork gave us in place of ours: everything the title takes from its constant ring is on 256 bytes, not only what six places ask for. Every 20 s our layer turns binding in place on and off.'
       Do = 'Stand where you load for the whole 15 minutes if you can (traffic and people around): the frame time is compared between the 20 s halves, and moving spoils it.'
       Look = 'As "cbv": flicker, wrong colours or places in some 20 s stretches and not others; hitches of a new kind (the title waiting for its ring).' }
    # "cbve": both together ("cbva" alone left 10,400 tables a frame not on 256 bytes: the ring's
    # cursor is not kept on 256 by that patch alone; with our entries it should be).
    @{ Name = 'cbve'; Minutes = 15; Extra = $true
       More = @{ VICTORY_TITLE_CBV_ALIGN = 'every'; VICTORY_TITLE_RING_PAGES = '96'
                 VICTORY_AB = '20,VICTORY_CBV_DIRECT' }
       About = 'As "cbva", with our own patch of the six places and two entries beside the other fork''s: the last try at getting every constant buffer on 256 bytes. Every 20 s our layer turns binding in place on and off.'
       Do = 'As "cbva": stand where you load for the whole 15 minutes.'
       Look = 'As "cbv".' }
    # ONE RUN for what was ported from the "VIctory Native" archive on 2026-11-30 (-Run native).
    # Three flip every 20 s, all eight combinations in turn (each one's off is the plain off):
    # descriptor writes in bursts, the pool of list upload buffers (48 MB in its on phases) and
    # the look at unchanged ranges by 1 MiB blocks. Four hold for the whole run: nulls copied
    # (the same bytes, made once), a write under a texture picked by index bringing its look
    # forward, card steps learning the title's late writes, and the CHECK of memory the title
    # made read-only to the GPU (it changes nothing: no warning means the skip is safe to try).
    # Not in it: VICTORY_GPU_RO_SKIP (cannot be judged beside its check, and it takes fills out
    # of the learning's reach) and VICTORY_CMP64_DWORDS (a new shader cache key: a long start).
    @{ Name = 'native'; Minutes = 14; Extra = $true
       More = @{ VICTORY_AB = '20,VICTORY_DESC_BATCH,VICTORY_UPLOAD_POOL_MB,VICTORY_NOTE_BLOCKS'
                 VICTORY_DESC_NULLS = '1'; VICTORY_TITLE_WRITES_TELL = '1'
                 VICTORY_CARD_STEPS_LEARN = '1'; VICTORY_GPU_RO_CHECK = '1' }
       About = 'ONE RUN for seven things ported from another fork, none of which may change the picture. Every 20 s three of them turn on and off in all combinations: descriptors written to the card''s heap in bursts (148 ns a write measured on this card against 18-26 in bursts), list upload buffers taken from a 48 MB pool in place of made new (94 a second standing), unchanged ranges found by 1 MiB blocks (7,765 empty refreshes a frame). For the whole run: textures a shader picks by index looked at sooner after the title writes under them, card steps sent the safe way where the title rewrites constant buffers after sending, and a check that nothing writes memory the title made read-only to the GPU.'
       Do = 'Stand still where you load for the first 7 minutes (no input: the eight phases are compared, and moving spoils it). Then 7 minutes among traffic: walk round vans and trucks near and far, and look at signs, posters and screens.'
       Look = 'In some 20 s stretches and not others: wrong or missing textures, flicker, anything frozen, a hang. For the whole run: are vans'' and trucks'' bodies free of stretched triangles? Do signs and screens still show stale or trailing pictures? Is it slower than usual?' }
    # RUN ON 2026-11-30 ("native"): VICTORY_CARD_STEPS_LEARN learned one page as the world loaded
    # and from then on 2.4-2.9 submissions a frame waited for flights (6.8 ms a frame in the
    # mean, 16 in the city, against 0.2 without it): the run was slower for it throughout. The
    # user saw odd lighting at night. "native2" is the same without the learning, the texture
    # look (0.00 looks brought forward: it did nothing) and the check (clean), at NIGHT, and with
    # the nulls in the flip so that the lighting can be laid to a switch or to none of them.
    @{ Name = 'native2'; Minutes = 10; Extra = $true
       More = @{ VICTORY_AB = '20,VICTORY_DESC_BATCH,VICTORY_DESC_NULLS,VICTORY_NOTE_BLOCKS' }
       About = 'The second run for what was ported from another fork: only three things, turning on and off every 20 s in all eight combinations (descriptor writes in bursts, null descriptors copied, unchanged ranges found by blocks). What made the first run slow is left out.'
       Do = 'Go to where you saw the odd lighting, AT NIGHT, and stand still there for the whole 10 minutes, looking at it. Do not move: the phases are compared.'
       Look = 'Does the odd lighting come and go in 20 s stretches (then say roughly when, by the clock), is it there all the time, or is it gone? What does it look like (flicker, wrong colour, squares, light through walls) and on what?' }
    # WHY SOME FRAMES ARE LONG (-Run series; the user, 2026-11-30: steady AND faster, not a cap).
    # The default settings and one diagnostic: every counter of the five-second lines read at each
    # present, and every 240 frames a line of how the long frames lie among the others and what
    # they have that the others do not ("frame series"). Nothing else is changed.
    @{ Name = 'series'; Minutes = 6; Extra = $true
       More = @{ VICTORY_FRAME_SERIES = '1' }
       About = 'A measuring run on the default settings: for each frame, what our layer and the card did in it, so that the long frames can be laid to a cause. It changes nothing in the picture or the frame rate.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in a busy outdoor place for 3 minutes (no input at all). Then walk for 3 minutes.'
       Look = 'Nothing to look for: play as usual. Say only if it felt as uneven as it normally does.' }
    # RUN ON 2026-11-30 ("series"): in the world frames come long and short in strict turn (25 and
    # 75 ms, 19 and 83; a frame's time with the next one's -0.65 to -0.85) while the title makes
    # one every 50. The title may be ONE present ahead of our submitting thread
    # (VICTORY_SUBMIT_FRAMES=1): it runs a frame ahead, stands 26 ms at its next present, and our
    # thread then has that frame whole and shows it early, and has nothing of the next one.
    # "ahead": that limit at 0 and at 1 in turns of 30 s, the recorder at 120 frames a line.
    @{ Name = 'ahead'; Minutes = 6; Extra = $true
       More = @{ VICTORY_AB = '30,VICTORY_SUBMIT_FRAMES'; VICTORY_FRAME_SERIES = '120' }
       About = 'Why frames come long and short in turn: the game is allowed to get one whole frame ahead of our layer, and the two then take turns waiting for each other. Every 30 s this run turns that allowance off and on. Nothing in the picture changes.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in a busy outdoor place for the whole 6 minutes (no input: the 30 s stretches are compared).'
       Look = 'Does it feel smoother in some 30 s stretches than in others? If you move the camera a little at the very end: is the motion evener in one kind of stretch?' }
    # RUN ON 2026-11-30 ("ahead"): the limit at 0 did NOT even the frames (the user: "no more
    # stable than before"): mean 45.7-49.1 ms against 47.0-52.3, p90 68-71 against 57-65; the
    # title then stands 40-48 ms of every frame at its present. THE RECORDER PRINTED NOTHING in
    # that run (a fault of mine: it was on only for the value 1). "ahead2": the same with the
    # recorder mended and telling the title's own frame beginnings and present calls too, and
    # with the learning of card steps in the turns: the user found the run with it the steadiest,
    # and its per-frame picture is what a steady run looks like. Four combinations of 30 s.
    @{ Name = 'ahead2'; Minutes = 6; Extra = $true
       More = @{ VICTORY_AB = '30,VICTORY_SUBMIT_FRAMES,VICTORY_CARD_STEPS_LEARN'; VICTORY_FRAME_SERIES = '120' }
       About = 'The measuring run for uneven frames again, this time with the per-frame record working. Every 30 s it changes two things in all four combinations: whether the game may get a frame ahead of our layer, and the setting that made an earlier run slower but steadier. Nothing in the picture changes.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in the same busy street for the whole 6 minutes (no input).'
       Look = 'Which 30 s stretches feel steady, if any? Note the clock time of one that does (the title bar or your watch): I match it to the log.' }
    # RUN ON 2026-11-30 ("ahead2"; the user: "wow that was a lot more stable"): with the learning
    # on, 0-2 long frames of 120 and no turns (p90 58-60 ms, mean 55.0-55.5); with it off 26-69
    # long of 120 in turns (p90 67-70, mean 56-59), whatever the title's allowance. What the
    # learning does to that end is make the submitting thread wait for landings about three times
    # a frame. "even": that wait asked for by itself (VICTORY_FLIGHTS_AHEAD: at most 4 flights in
    # the air when a submission is prepared), on and off in turns of 30 s; the learning is not in it.
    @{ Name = 'even'; Minutes = 6; Extra = $true
       More = @{ VICTORY_AB = '30,VICTORY_FLIGHTS_AHEAD'; VICTORY_FLIGHTS_AHEAD = '4'; VICTORY_FRAME_SERIES = '120' }
       About = 'The steadiness of the last run, built on purpose: our layer stops itself from getting more than a few steps ahead of the card''s copy-backs. Every 30 s it is on, then off. Nothing in the picture changes.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in the same busy street for 4 minutes, then walk and turn the camera for 2.'
       Look = 'Is every second 30 s stretch as steady as the last run felt? If the game ever freezes for good, close it and tell me the time.' }
    # RUN ON 2026-12-01 ("even"): the bound at 4 IS even (0-2 long frames of 120, no turns, p90
    # 58-60 ms) and SLOWER: mean 53.4-54.8 ms at 7,000-7,200 draws against 44.3-46.5 without it
    # (frames of 26-34 and 54-58 in strict turn). At 4 the submitting thread waits 2.3 times a
    # frame, 10 ms, and the card is 52 % busy against 65. "even2": looser bounds, to find the
    # loosest that is still even: none, 10, 16 and 24 flights (a frame is about 19), 30 s each.
    @{ Name = 'even2'; Minutes = 8; Extra = $true
       More = @{ VICTORY_AB = '30,VICTORY_FLIGHTS_AHEAD,VICTORY_FLIGHTS_AHEAD_MORE'; VICTORY_FRAME_SERIES = '120' }
       About = 'The steady setting of the last run cost about 8 ms a frame. This run tries three looser versions of it against none, 30 s each, to find one that is steady without the cost. Nothing in the picture changes.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in the same busy street for the whole 8 minutes.'
       Look = 'Which 30 s stretches feel steady, and do any feel both steady and fast? Clock times help.' }
    # RUN ON 2026-12-01 ("even2"; the user: "none felt stable"): bounds of 10, 16 and 24 flights do
    # next to nothing (16 and 24 never act). Three agents then read the five runs and the code
    # (target\agents-1201\pacing): neither frame of a pair ends on a wait; a frame that is all in
    # the line is worked through in 30 ms, the next is worked at beside the translating threads for
    # 60; the pair's work is that of two even frames. "floor": the short frame's SHOW is held to
    # 95 % of the middle of the last eight (VICTORY_SHOW_FLOOR), on and off in turns of 30 s.
    @{ Name = 'floor'; Minutes = 6; Extra = $true
       More = @{ VICTORY_AB = '30,VICTORY_SHOW_FLOOR'; VICTORY_FRAME_SERIES = '120' }
       About = 'The try at frames that are both steady and as fast as the average is now: every 30 s our layer holds each early frame back until the average time has passed, so that the next one is not late. No frame is dropped and the picture does not change; the early frames are shown a few ms later.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in the same busy street for 4 minutes, then walk and turn the camera for 2.'
       Look = 'Is every second 30 s stretch steady? Does it feel as fast as the uneven stretches, or slower? Any new delay between the stick and the picture?' }
    # "floor2" (only if "floor" is steady, or to see more): the same with the title allowed TWO
    # presents ahead of our thread in turns too (never run: its risk is unknown; four combinations).
    @{ Name = 'floor2'; Minutes = 8; Extra = $true
       More = @{ VICTORY_AB = '30,VICTORY_SHOW_FLOOR,VICTORY_SUBMIT_FRAMES'; VICTORY_SUBMIT_FRAMES = '2'
                 VICTORY_SUBMIT_DEPTH = '128'; VICTORY_FRAME_SERIES = '120' }
       About = 'As "floor", and in half the stretches the game may also get two frames ahead of our layer in place of one (never tried before): four combinations of 30 s.'
       Do = 'As "floor", standing for the whole 8 minutes.'
       Look = 'Which stretches are steady, which fast? Anything wrong in the picture or a freeze in some stretches only (then tell me the time).' }
    # The freeze at a shot and the lag while aiming (2026-12-01). "triggers": the trigger watch
    # (VICTORY_TRIGGER_WATCH): a line for every press of a trigger (the frames' times before, in and
    # after it, each long frame with the pull before it, the rumble calls' time) and the stacks of
    # the busiest threads by what was held, in target\runs\triggers.stacks. Nothing else is changed.
    @{ Name = 'triggers'; Minutes = 4; Extra = $true
       More = @{ VICTORY_TRIGGER_WATCH = (Join-Path (Split-Path $PSScriptRoot) 'target\runs\triggers.stacks') }
       About = 'Measuring only: what the game and our layer do while a trigger is held. Nothing is changed in how it plays (the measuring itself costs a little while a trigger is held).'
       Do = 'Load your save with a gun in hand and wait until the picture is whole. Stand 20 s touching no trigger. Then, with a few seconds of nothing between each: AIM (left trigger) for 10 s, three times; FIRE without aiming (right trigger, single shots), five times; AIM AND FIRE, five times. Then walk for 20 s touching no trigger and close the game.'
       Look = 'Did the freeze at a shot and the lag while aiming come as usual? At every shot or only at the first ones? Was there sound and rumble at the shots?' }
    # "triggers3": the fix for what "triggers" found (a frame of 505 ms at a shot: 13 pipelines first
    # used there, each made by a worker at the lowest priority while the frame waited for it): a
    # worker making a pipeline that a draw waits for runs at normal priority (VICTORY_PIPELINE_URGENT,
    # on). The pipelines of the earlier runs' shots are made by now: this run needs effects NOT SEEN
    # BEFORE on this PC, or it shows nothing.
    @{ Name = 'triggers3'; Minutes = 4; Extra = $true
       More = @{ VICTORY_TRIGGER_WATCH = (Join-Path (Split-Path $PSScriptRoot) 'target\runs\triggers3.stacks') }
       About = 'The fix for the freeze at a shot: the effect''s first drawing on this PC is prepared at full speed while the frame waits for it. The effects of your earlier shots are prepared already, so this run must show NEW ones.'
       Do = 'Load your save and wait until the picture is whole. Stand 20 s touching no trigger. Then use weapons and targets you did NOT use in the runs before: another gun, shots at a car (glass, tyres, the tank), at water, at a wall close by, an explosive if you have one; aim for a few seconds before some of the shots. Then walk 20 s touching no trigger and close the game.'
       Look = 'At the FIRST shot of each new kind: a freeze as before, a short hitch, or nothing? Was any effect missing at a first shot (no flash, no smoke, no sparks)?' }
    # From the reading of another fork (jaxe, 2026-12-01; target\agents-1201\jaxe). Two runs.
    # "jaxeset": three settings that fork ships and ours has had off or never run, together in ONE
    # run (not an A/B: the first cannot be changed in a run), and a count that changes nothing:
    # - windows of title memory in card memory the CPU writes (1,024 MB while the card is under 90 %
    #   full): no copy of them in the PC's memory. Dropped here on 2026-11-26 at 4,096 MB / 97 %
    #   with the card 86 % full (black pop-in); the card is at 8.2 of 15.4 GB now.
    # - the title two presents ahead of our thread (with room for 128 submissions in the line).
    # - 16 parts of a submission prepared together where there were 8.
    # - VICTORY_PORT_CENSUS: of the title buffers and windows that get a host copy, how many are one
    #   stretch of a section and could be used in place (that fork's PORT_ALL), on the line
    #   "renderer port 1, a census". Decides whether PORT_ALL is worth building.
    # Compare with floor.log (the same street, standing then walking).
    @{ Name = 'jaxeset'; Minutes = 6; Extra = $true
       More = @{ VICTORY_WINDOWS_BAR_MB = '1024'; VICTORY_WINDOWS_BAR_PCT = '90'
                 VICTORY_SUBMIT_FRAMES = '2'; VICTORY_SUBMIT_DEPTH = '128'; VICTORY_JOIN_PARTS = '16'
                 VICTORY_PORT_CENSUS = '1'; VICTORY_FRAME_SERIES = '120' }
       About = 'Three settings another build of this project plays with and ours never did, all at once: some of our copies of the game''s memory go to the graphics card''s memory (less of the PC''s RAM used), the game may get two frames ahead of our layer, and more of a frame''s work is prepared together. The picture should be the same. A count is taken beside it that changes nothing.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in the same busy street as in "floor" for 4 minutes, then walk or drive and turn the camera for 2.'
       Look = 'Black or late textures (where and when by the clock)? Does it feel faster, slower, more or less even than usual? Any new delay between the stick and the picture?' }
    # "seriess": the Series S profile with the PC's FSR taking the title's upscaling (play.ps1
    # -SeriesS -FsrPC; VICTORY_FSR_PC is new here). A LOWER PICTURE on purpose: 1280x720 drawn and
    # brought to 1920x1080, the Series S detail levels. It is what that fork starts by default, and
    # where its users' 30 frames a second come from. Our -SeriesS without it drew wrong (the
    # console's FSR pipelines are refused). Its first start translates and makes everything anew.
    @{ Name = 'seriess'; Minutes = 6; Extra = $true; SeriesS = $true; FsrPC = $true
       More = @{ VICTORY_FRAME_SERIES = '120' }
       About = 'The game started as on the smaller console: it draws 1280x720 and AMD''s upscaler brings that to 1920x1080, with the smaller console''s detail. The picture is LOWER than usual on purpose; this run is to see how much faster it is and whether the picture is whole. Its first start takes minutes longer (everything is prepared anew) and has hitches as things are first drawn.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in the same busy street as in "floor" for 3 minutes, then walk or drive for 3.'
       Look = 'Is the picture whole (no wrong colours, no missing parts, the menus right)? How much softer or lower in detail than usual? How does the speed feel?' }
    # "caches" (2026-12-01, after that fork's per-list caches): VICTORY_DRAW_CACHES, on and off in
    # turns of 30 s. A list keeps which shader-resource table entries its draws handled, and what a
    # list's draws made ready for reading stays ready while the list only reads (a texture's first
    # use in a list, in a read state, no longer undoes it). Off is the code as it was. A missed
    # case would show as a texture stale, missing or wrong in the "on" stretches only.
    # Read: the "A/B phase" lines (median, p90 by draws), "shader-resource table entries per frame
    # with the lists' records" (how many were left alone), the translators' costs line (the longest
    # list, the waits for the placed-textures lock), "preparing" on the frame line.
    @{ Name = 'caches'; Minutes = 8; Extra = $true
       More = @{ VICTORY_AB = '30,VICTORY_DRAW_CACHES'; VICTORY_FRAME_SERIES = '120' }
       About = 'A shortcut in how our layer goes through the game''s drawing commands: what it prepared for one draw it does not prepare again for the next draws of the same batch. It is on for 30 s and off for 30 s in turns. The picture should be the same in both.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in the same busy street as in "floor" for 5 minutes, then walk or drive and turn the camera for 3.'
       Look = 'Anything wrong in the picture that comes and goes every 30 s (a texture black, old, flickering, a surface missing)? With the time by the clock if so.' }
    # RUN ON 2026-12-01 ("caches", standing; the user: the picture clean): three in four entries
    # left alone, the median 1.8 ms lower in five pairs of five, the slowest tenth 3.3. "caches2":
    # the same in turns while MOVING (what a default needs), and beside it the sampling profiler
    # from the third minute to the eighth (every 10 ms, the 28 busiest threads, our functions by
    # name): where a translating thread's time goes, before more of that fork's caches are ported
    # on a guess. The profiler costs the same in both kinds of stretch.
    @{ Name = 'caches2'; Minutes = 9; Extra = $true
       More = @{ VICTORY_AB = '30,VICTORY_DRAW_CACHES'; VICTORY_FRAME_SERIES = '120'
                 VICTORY_PROFILE = ('120,480,10,' + (Join-Path (Split-Path $PSScriptRoot) 'target\runs\caches2.profile')) }
       About = 'The shortcut of the run before, on and off every 30 s again, this time while you move; and a measurement beside it of where our layer''s time goes (it slows the game a little, the same all the time).'
       Do = 'Load your save and wait until the picture is whole. Then WALK AND DRIVE through busy streets for the whole run, turning the camera; keep going for at least 8 minutes by the clock before you close the game (the measurement is written at the eighth minute).'
       Look = 'Anything wrong in the picture that comes and goes every 30 s (a texture black, old, flickering, a surface missing)? With the time by the clock if so.' }
    # RUN ON 2026-12-01 ("caches2"): the caches give nothing that shows while moving. Its profile:
    # the translating threads spend 13.5 % of their working time in the allocator and the
    # submitting thread 14 %, growing per-list collections from nothing in every list. "room":
    # VICTORY_KEEP_ROOM (new: a list's steps and tables, and a recording's tables, in memory handed
    # on from the list before) and VICTORY_PRESIZE (in the tree, never run: what a submission's
    # steps do, and a range of the write watch's journal, sized once), each on and off in turns of
    # 20 s: four combinations. Nothing is done differently with either; only where memory comes from.
    # Read: the "A/B phase" lines by combination at like draws; "lists' steps and tables in memory
    # handed on" (taken up against left: do the rooms go round); "preparing"; the longest list.
    @{ Name = 'room'; Minutes = 9; Extra = $true
       More = @{ VICTORY_AB = '20,VICTORY_KEEP_ROOM,VICTORY_PRESIZE'; VICTORY_FRAME_SERIES = '120' }
       About = 'Two changes in how our layer gets its working memory for each batch of drawing commands (it reuses what the batch before used, in place of asking for it piece by piece), on and off in turns of 20 s. The picture cannot change by them.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in the same busy street as in "floor" for the whole 9 minutes.'
       Look = 'Nothing should look different. Anything wrong all the same, with the time by the clock.' }
    # RUN ON 2026-12-01 ("room"; the last five minutes in the street, 18 phases at 8,500-9,200 draws,
    # fitted with the draws): VICTORY_KEEP_ROOM -1.1 ms a frame, VICTORY_PRESIZE -0.8 to -1.1, each
    # give or take 0.6; the slowest tenth -1.4 and -1.7. "guard": the profile's next item, the
    # guards' lock the submitting thread waits for 12 % of its time: VICTORY_PORT_GUARD (the lock
    # shared by faults and refreshes; one of the eleven behind -Fast) on and off in turns of 20 s,
    # with the three of this evening on all the time (the caches, the room, the presizing), which
    # are so run together for the first time.
    @{ Name = 'guard'; Minutes = 8; Extra = $true
       More = @{ VICTORY_AB = '20,VICTORY_PORT_GUARD'; VICTORY_KEEP_ROOM = '1'; VICTORY_PRESIZE = '1'
                 VICTORY_DRAW_CACHES = '1'; VICTORY_FRAME_SERIES = '120' }
       About = 'This evening''s three shortcuts all on together for the whole run, and beside them one older setting on and off in turns of 20 s: how our layer''s threads share one lock while they bring the game''s memory up to date.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in the same busy street as in "floor" for 6 minutes, then walk or drive for 2.'
       Look = 'Anything wrong in the picture, all the time or coming and going every 20 s (reflections in stale squares on puddles or wheels, textures trailing, a texture black or old)? With the time by the clock.' }
    # RUN ON 2026-12-01 ("guard", 24 phases in the street, fitted with the draws): VICTORY_PORT_GUARD
    # -2.1 ms a frame (give or take 0.4), the median -2.4, the slowest tenth -2.0. But the run's
    # level with the three on (51.7 ms at 8,700 draws with the guard off) is that of "room" with
    # none of them (51.3): runs differ by more than the three give, so their sum is not shown yet.
    # "four" was NOT RUN (the user: "why are we doing so many tests"); the three are play.ps1's since.
    # "tables" (2026-12-01, the one run of the round on table building): a profile has 70 % of the
    # translating threads' time under the making of draws' tables, in some ten pieces of 2-7 %, and
    # the tree had switches for the largest that were never taken up, each within a run's noise by
    # itself. Here four flip, each by itself, in turns of 20 s (sixteen combinations, 5 min 20 s a
    # round), over play.ps1's settings:
    # - VICTORY_LIST_HOLDS: a list holds what its tables show, not every slot (7 % in the profile);
    # - VICTORY_LIST_VIEWS_OWNED: a recording's views stay with it when its thread turns away;
    # - VICTORY_NOTE_BLOCKS: unchanged ranges looked up by blocks (0.9 ms, twice measured);
    # - VICTORY_PORT_GUARD: the guards' lock shared (-2.1 ms in "guard").
    # And VICTORY_TABLE_CENSUS counts how many new tables differ from an earlier one of their list
    # only in their constant buffers: what making a table in one copy would go by (not built).
    # Read: the phases fitted as base + draws + four switches (the street's phases only); the line
    # "tables made afresh for draws, a census"; the translators' costs line; errors.
    @{ Name = 'tables'; Minutes = 14; Extra = $true
       More = @{ VICTORY_AB = '20,VICTORY_LIST_HOLDS,VICTORY_LIST_VIEWS_OWNED,VICTORY_NOTE_BLOCKS,VICTORY_PORT_GUARD'
                 VICTORY_TABLE_CENSUS = '1'; VICTORY_FRAME_SERIES = '120' }
       About = 'One run for four shortcuts in how our layer prepares each draw (two of them about the tables of textures a draw reads), each on and off by itself every 20 s, and a count beside them that changes nothing. This is the only run of this round.'
       Do = 'Load your save, wait until the picture is whole, then STAND STILL in the same busy street as in "floor" for at least 11 minutes by the clock from when you stand there (two full rounds of the sixteen combinations).'
       Look = 'Anything wrong in the picture that comes and goes (reflections in stale squares on puddles or wheels, textures trailing, black, old or missing)? With the time by the clock.' }
    # ONE RUN for memory (-Run remem): three settings that were in the tree and never run, each
    # read on a memory line of its own (the windows, the staging of textures, "the rest"), so one
    # run says what each gave. No code is new in it. Compare with reall-warm.log.
    # RUN ON 2026-11-29: the windows COST memory (three times as many, 0.5-0.8 GB more), the
    # other two showed nothing. Kept only as a record: do not run it again.
    @{ Name = 'remem'; Minutes = 12; Extra = $true
       More = @{ VICTORY_WINDOW_TAILS = '1'; VICTORY_WINDOW_KB = '1024'
                 VICTORY_STAGING_BLOCK_MB = '8'; VICTORY_STAGING_PLACE = 'fullest'
                 VICTORY_D3D12_DRED = 'faults' }
       About = 'ONE RUN for memory, nothing new built: windows of title memory on a 1 MiB grid without their unasked tails (they hold 4.1 GB for 2.9 GB ever copied), staging blocks of 8 MiB filled fullest first (704 MB held for 61 MB in use), and the card''s fault records without breadcrumbs (after a device loss the log names less). The picture must be the same.'
       Do = 'Stand a minute where you load, then walk 5 minutes and drive 5 through traffic, turning round now and then.'
       Look = 'Anything stale, frozen or wrong on moving things (people, cars, plants): the windows are the risk. Black or late textures while driving: the staging blocks. Is it slower?' }
    # What was ported on the evening of 2026-11-29 (-Run re). "rebase" first: its first start is
    # cold (translator version 8) and its new lines say which of the others are worth their run.
    # THE ONE RUN for all of it (-Run reall; not part of -Run re): what cannot be flipped is on for
    # the run, four switches flip in turns (16 combinations of 20 s, three times over), and the
    # counting lines of "rebase" are all in it. If it does not start or dies, run "rebase" instead.
    @{ Name = 'reall'; Minutes = 17; Extra = $true
       More = @{ VICTORY_AB = '20,VICTORY_PLANE_NOW,VICTORY_SWEEP_FIRST,VICTORY_LIST_HOLDS,VICTORY_FOUND_SCOPED'
                 VICTORY_SEND_STAGE = '1'; VICTORY_TITLE_SUBMIT_MERGE = '1'; VICTORY_PRESENT_ALONE = '1'
                 VICTORY_PLACED_STEPS = '1'; VICTORY_CUT_TABLES = '1'; VICTORY_PLAN_INDEXED = '1'; VICTORY_SNAP_SWEEP = '1'
                 VICTORY_ASK_NEAR = '1'; VICTORY_RECENT_FIND = '1'; VICTORY_THIN_URGENT = '1'; VICTORY_WINDOW_OUTSIDE = '1'
                 VICTORY_TEXTURE_LOOK_MS = '1000'; VICTORY_TITLE_STREAM_PROBE = '1' }
       About = 'ONE RUN for everything ported on the evening of 2026-11-29 that costs neither picture nor memory. THE FIRST START IS COLD (translator version 8): stand still until the picture is whole. On for the whole run: the send stage, the title''s submission merge, the present alone, the two faults'' fixes, the faster planners, the translators'' smaller pieces, the look interval, the streaming probe. Flipping every 20 s: the depth plane drawn before its use, the heap pass''s order, lists holding their tables, lookups by stretch.'
       Do = 'When the picture is whole: STAND STILL in a busy place (traffic, people, plants and shadows in view), camera still, for 6 minutes. Then walk for 5 minutes among people and plants, then drive for 5 through traffic.'
       Look = 'While standing: does the flicker of plants and shadows come and go every 20 or 40 s? Anything flashing, black, stale or frozen; faces; vehicles; the sound. A hang or a crash, and what was on screen.' }
    @{ Name = 'rebase'; Minutes = 10; Extra = $true; Re = $true
       More = @{}
       About = 'Nothing set: the new build as everyone gets it (the AVX2 unpacker, translator version 8, last words), with the new counting lines: what the 1,024 texture cap shortens, who made the write-back buffers, the translators'' costs, the write watch''s asking split, how often the heap pass went to the wrong list, steps beside a copy at its place. THE FIRST START IS COLD: stand still until the picture is whole before walking.'
       Do = 'Stand a minute where you load, then the usual walk and a drive through traffic; look at people''s faces, vehicles, plants and shadows as you go.'
       Look = 'Anything that looks other than the last build did (textures, faces, lighting); a crash.' }
    @{ Name = 'replane'; Minutes = 5; Extra = $true; Re = $true
       More = @{ VICTORY_AB = '20,VICTORY_PLANE_NOW' }
       About = 'A depth plane read later in the same list is drawn from its twin before that use, on and off in turns of 20 s. Today that use sees the plane a frame old (about once a frame): a lead for the flicker of plants and shadows.'
       Do = 'Stand where plants, shadow edges and moving traffic are in view and they flicker; move the camera slowly from side to side the whole run.'
       Look = 'Every 20 s: does the flicker of plants, shadows or lit edges stop and come back? Anything black or missing in the on turns.' }
    @{ Name = 'resweep'; Minutes = 5; Extra = $true; Re = $true
       More = @{ VICTORY_AB = '20,VICTORY_SWEEP_FIRST' }
       About = 'The heap pass''s refreshes go to the first list submitted in a frame, not the first translated, on and off in turns of 20 s. Worth it only if "rebase" counted lists that began the pass and were not their frame''s first. The submitting thread may wait for the pass: watch the frame time.'
       Do = 'Walk and drive where trees, props or people vanish for a frame.'
       Look = 'Every 20 s: do things still vanish for single frames? Is it slower in the on turns?' }
    @{ Name = 'recut'; Minutes = 5; Extra = $true; Re = $true
       More = @{ VICTORY_CUT_TABLES = '1'; VICTORY_AB = '20,VICTORY_PLACED_STEPS' }
       About = 'Two faults found in our tree: tables made ahead of a cut at a wait are made again behind it (on for the run), and steps on the card wait for a copy at its place (on and off in turns of 20 s; a test on this card was wrong 8 times of 8 without it). Worth it only if "rebase" counted either.'
       Do = 'The usual walk and a drive.'
       Look = 'One-frame flashes of wrong colour or geometry: fewer? Is it slower in the on turns?' }
    @{ Name = 'resend'; Minutes = 6; Extra = $true; Re = $true
       More = @{ VICTORY_SEND_STAGE = '1' }
       About = 'The end of each submission (the wait for the heaps'' records, the sends, the signal, the landing) on a thread of its own. Cannot be flipped in a run: compare with "rebase" standing in the same place.'
       Do = 'Stand a minute where you load in "rebase", camera still, then the same walk.'
       Look = 'Anything flashing, stale, out of order or frozen; a hang; a crash.' }
    @{ Name = 'resubmit'; Minutes = 8; Extra = $true; Re = $true
       More = @{ VICTORY_AB = '20,VICTORY_PRESENT_ALONE,VICTORY_ASK_NEAR' }
       About = 'The present''s copy without a round of the heaps'' records, and the write watch''s askings joined across 512 KiB in place of 8 MiB, on and off in turns of 20 s (four combinations).'
       Do = 'Wait until the picture is whole, then STAND STILL in a busy place with the camera still for the whole run.'
       Look = 'Anything flashing, stale or frozen as the turns change every 20 s.' }
    @{ Name = 'replan'; Minutes = 8; Extra = $true; Re = $true
       More = @{ VICTORY_AB = '20,VICTORY_PLAN_INDEXED,VICTORY_SNAP_SWEEP' }
       About = 'The two planners of the submitting thread in their faster forms (the same answers by test), on and off in turns of 20 s (four combinations).'
       Do = 'Wait until the picture is whole, then STAND STILL in a busy place with the camera still for the whole run.'
       Look = 'Nothing should change in the picture: say if anything does.' }
    @{ Name = 'remerge'; Minutes = 6; Extra = $true; Re = $true
       More = @{ VICTORY_TITLE_SUBMIT_MERGE = '1' }
       About = 'A load-time patch of the title: its cache-flush list goes in the call of the lists around it. The bytes are checked first; the log says "patched" or "not patched". Cannot be flipped in a run: compare with "rebase".'
       Do = 'Stand a minute where you load in "rebase", camera still, then the same walk.'
       Look = 'Does it start and load? Anything flashing or missing; a crash.' }
    @{ Name = 'relocks'; Minutes = 8; Extra = $true; Re = $true
       More = @{ VICTORY_AB = '20,VICTORY_LIST_HOLDS,VICTORY_FOUND_SCOPED'; VICTORY_RECENT_FIND = '1' }
       About = 'The translating threads: a list holds what its fresh tables show (one reference each), and lookups remembered by the stretch of memory they were found in, on and off in turns of 20 s (four combinations). Read the translators'' costs line.'
       Do = 'Wait until the picture is whole, then STAND STILL in a busy place with the camera still for the whole run.'
       Look = 'Anything flashing, black or stale as the turns change; a crash ("device removed") is the first switch''s.' }
    @{ Name = 'relocks2'; Minutes = 8; Extra = $true; Re = $true
       More = @{ VICTORY_AB = '20,VICTORY_LIST_VIEWS_OWNED,VICTORY_WINDOW_OUTSIDE'; VICTORY_THIN_URGENT = '1' }
       About = 'The translating threads: a recording keeps its made views while threads turn to others (up to 20 MiB), new windows made outside the lock, on and off in turns of 20 s; submitted lists translated first, on for the run.'
       Do = 'Half the run standing in a busy place, half driving (streaming makes new windows).'
       Look = 'Anything flashing, black or stale as the turns change.' }
    @{ Name = 'rekeep'; Minutes = 6; Extra = $true; Re = $true
       More = @{ VICTORY_AB = '30,VICTORY_KEEP_MOVED' }
       About = 'A slot written with another texture of the same description keeps its old copy only when the bytes say it is the same texture, on and off in turns of 30 s. A lead for the odd textures on faces. A refused slot is black until its own texture comes ("regray" makes that gray).'
       Do = 'Stand near people (faces, arms, clothes) for half the run, then walk among them.'
       Look = 'Every 30 s: wrong textures on faces and skin, fewer in the on turns? More black pop-in in the on turns?' }
    @{ Name = 'regray'; Minutes = 5; Extra = $true; Re = $true
       More = @{ VICTORY_AB = '30,VICTORY_WAIT_STANDIN'; VICTORY_KEEP_MOVED = '1' }
       About = 'CHANGES THE PICTURE: a slot whose texture waits shows gray in place of black, on and off in turns of 30 s. The wait is the same.'
       Do = 'Drive fast through the city so that textures stream in.'
       Look = 'Which do you prefer while textures stream in: black (off turns) or gray (on turns)?' }
    @{ Name = 'reagain'; Minutes = 6; Extra = $true; Re = $true
       More = @{ VICTORY_WAITING_AGAIN = '1' }
       About = 'A texture with no copy on the card whose view is written into a slot again in a later frame is made then. COSTS CARD MEMORY, WHICH IS COMMIT HERE: watch "left to commit"; end the run if it falls under 200 MB.'
       Do = 'The usual walk and a drive.'
       Look = 'Objects popping in and out: fewer than in "rebase"?' }
    @{ Name = 'reown'; Minutes = 5; Extra = $true; Re = $true
       More = @{ VICTORY_AB = '20,VICTORY_AMBIENT_OWN_LIGHT' }
       About = 'CHANGES THE PICTURE (no ray tracing): the stand-in for bounced light bounds the title''s light by the title''s own typical light, so a dark screen no longer darkens cars and road, on and off in turns of 20 s.'
       Do = 'Find a vehicle that is black where it should be painted and stand at it; look down at the road beside it; then a shaded street.'
       Look = 'Every 20 s: does the vehicle''s paint or the road get its brightness back? Is anything too bright?' }
    @{ Name = 'reearly'; Minutes = 5; Extra = $true; Re = $true
       More = @{ VICTORY_EARLY_DEPTH = '1' }
       About = 'Pixel programs whose console code tests depth before them get the host''s early test (630 programs ask and get the late one today). A COLD START: the shaders are translated again for this switch.'
       Do = 'Stand still until the picture is whole. Then look through windows and glass at people and things in front of and behind them; plants; water.'
       Look = 'Windows or glass drawn over what stands before them: gone? Anything missing or see-through that was not.' }
    @{ Name = 'relook'; Minutes = 5; Extra = $true; Re = $true
       More = @{ VICTORY_TEXTURE_LOOK_MS = '1000' }
       About = 'Texture slots waiting for their memory are looked at at least once a second (today up to 256 passes apart).'
       Do = 'Drive fast through the city so that textures stream in.'
       Look = 'Black or blurred textures while streaming: gone sooner than in "rebase"?' }
    @{ Name = 'rebarriers'; Minutes = 5; Extra = $true; Re = $true
       More = @{ VICTORY_AB = '20,VICTORY_JOIN_BARRIERS' }
       About = 'The title''s barriers joined (the card''s time), on and off in turns of 20 s. The switch was in the tree and never run.'
       Do = 'Wait until the picture is whole, then STAND STILL in a busy place with the camera still for the whole run.'
       Look = 'Anything flashing or black as the turns change every 20 s.' }
)

if ($List) {
    foreach ($r in $runs) {
        $set = if ($r.More.Count) { ($r.More.Keys | Sort-Object | ForEach-Object { "$_=$($r.More[$_])" }) -join ' ' } else { '(nothing set)' }
        $kind = if ($r.Gate) { 'GATE ' } elseif ($r.Next) { 'next ' } elseif ($r.Extra) { 'extra' } else { 'trial' }
        $time = if ($r.Minutes) { "$($r.Minutes) min" } else { 'as long as it takes' }
        $flag = if ($r.FrameGen) { ' -FrameGen' } elseif ($r.RayTracing) { ' -RayTracing' } elseif ($r.SeriesS) { ' -SeriesS -FsrPC' } else { '' }
        "{0,-10} {1}  {2,-19} {3}{4}" -f $r.Name, $kind, $time, $set, $flag
        "           $($r.About)"
    }
    return
}
if (-not $Exe) { Write-Host 'Give the title''s executable: -Exe <path>. -List shows the runs.'; exit 1 }
if (-not (Test-Path $Exe)) { Write-Host "No $Exe."; exit 1 }
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $Play) { $Play = Join-Path $PSScriptRoot 'play.ps1' }
if (-not $Out) { $Out = Join-Path $root 'target\runs' }
New-Item -ItemType Directory -Force $Out | Out-Null
$names = $runs | ForEach-Object { $_.Name }
$wanted = if ($Run -contains 'all') { $runs | Where-Object { -not $_.Extra } | ForEach-Object { $_.Name } }
    elseif ($Run -contains 'next') { $runs | Where-Object { $_.Next } | ForEach-Object { $_.Name } }
    elseif ($Run -contains 'corpus') { $runs | Where-Object { $_.Corpus } | ForEach-Object { $_.Name } }
    elseif ($Run -contains 'fixes') { $runs | Where-Object { $_.Fixes } | ForEach-Object { $_.Name } }
    elseif ($Run -contains 'gray') { $runs | Where-Object { $_.Gray } | ForEach-Object { $_.Name } }
    elseif ($Run -contains 're') { $runs | Where-Object { $_.Re } | ForEach-Object { $_.Name } }
    elseif ($Run -contains 'mj') { $runs | Where-Object { $_.Mj } | ForEach-Object { $_.Name } }
    else { $Run }
$unknown = $wanted | Where-Object { $_ -notin $names }
if ($unknown) { Write-Host "No run named $($unknown -join ', '). The runs: $($names -join ', ')."; exit 1 }

# What is run: the commit, what is changed on top of it, and the executable's time.
$commit = (& git -C $root rev-parse --short HEAD 2>$null)
$branch = (& git -C $root rev-parse --abbrev-ref HEAD 2>$null)
$changed = @(& git -C $root status --porcelain 2>$null).Count
$victory = Join-Path $root "target\$Build\victory.exe"
$built = if (Test-Path $victory) { (Get-Item $victory).LastWriteTime.ToString('yyyy-MM-dd HH:mm') } else { 'missing' }
$colour = [regex]'\x1b\[[0-9;]*m'
$shown = [regex]' (WARN|ERROR) |fps, [\d.]+ ms/frame|frame times:|A/B phase|host GPU'

foreach ($r in $runs | Where-Object { $_.Name -in $wanted }) {
    $busy = @(Get-Process cargo, rustc -ErrorAction SilentlyContinue)
    Write-Host ''
    Write-Host ("=== {0} ({1}) ===" -f $r.Name, $(if ($r.Gate) { 'gate' } else { 'trial' })) -ForegroundColor Cyan
    Write-Host $r.About
    $set = if ($r.More.Count) { ($r.More.Keys | Sort-Object | ForEach-Object { "$_=$($r.More[$_])" }) -join ' ' } else { '(nothing set)' }
    Write-Host "Settings: $set$(if ($r.FrameGen) { ' -FrameGen' })$(if ($r.RayTracing) { ' -RayTracing' })$(if ($r.SeriesS) { ' -SeriesS' })$(if ($r.FsrPC) { ' -FsrPC' })"
    Write-Host "Do:       $($r.Do)"
    Write-Host "Look at:  $($r.Look)"
    Write-Host ("Time:     {0}" -f $(if ($r.Minutes) { "about $($r.Minutes) minutes, then close the game by its window" } else { 'as long as it takes, then close the game by its window' }))
    if ($busy) { Write-Host 'A build is running (cargo or rustc): wait for it to end, it takes the memory the title needs.' -ForegroundColor Yellow }
    $answer = if ($NoAsk) { '' } else { Read-Host 'Enter to start, s to skip this run, q to stop here' }
    if ($answer -eq 'q') { break }
    if ($answer -eq 's') { continue }

    $log = Join-Path $Out "$($r.Name).log"
    $writer = New-Object System.IO.StreamWriter($log, $false, (New-Object System.Text.UTF8Encoding($false)))
    $began = Get-Date
    $writer.WriteLine("# run $($r.Name); settings: $set$(if ($r.FrameGen) { ' -FrameGen' })$(if ($r.RayTracing) { ' -RayTracing' })$(if ($r.SeriesS) { ' -SeriesS' })$(if ($r.FsrPC) { ' -FsrPC' }); build $Build of $built; branch $branch at $commit with $changed files changed; started $($began.ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ'))")
    # (`{out}` in a setting: the folder of the logs. A folder named there is made.)
    $more = @{}
    foreach ($k in $r.More.Keys) { $more[$k] = $r.More[$k].Replace('{out}', $Out) }
    if ($more.VICTORY_POP_FOLDER) { New-Item -ItemType Directory -Force $more.VICTORY_POP_FOLDER | Out-Null }
    $switches = @{ Exe = $Exe; More = $more; Build = $Build }
    # A run of another build: that worktree's own play.ps1 and executable.
    $play = $Play
    if ($r.Worktree) {
        $play = Join-Path $root (Join-Path $r.Worktree 'scripts\play.ps1')
        if (-not (Test-Path (Join-Path $root (Join-Path $r.Worktree "target\$Build\victory.exe")))) {
            $writer.Close(); Write-Host "No build in $($r.Worktree): this run is left out." -ForegroundColor Yellow; continue
        }
    }
    if ($r.FrameGen) { $switches.FrameGen = $true }
    if ($r.RayTracing) { $switches.RayTracing = $true }
    if ($r.SeriesS) { $switches.SeriesS = $true }
    if ($r.FsrPC) { $switches.FsrPC = $true }
    try {
        # Every line of the layer as it wrote it: one record a line, without the console's wrapping
        # and colour codes (what `Tee-Object` kept), in UTF-8.
        & $play @switches *>&1 | ForEach-Object {
            $line = $colour.Replace("$_", '')
            $writer.WriteLine($line)
            if (-not $Quiet -or $shown.IsMatch($line)) { $line }
        }
    } finally {
        $took = (Get-Date) - $began
        $writer.WriteLine("# run $($r.Name) ended after $([int]$took.TotalSeconds) s")
        $writer.Close()
    }
    Write-Host ("The run took {0:0.0} minutes; its log: {1}" -f $took.TotalMinutes, $log)
    if ($NoAsk) { continue }
    $note = Read-Host 'What did you see? (one line; with the time by the clock if something was wrong; Enter for nothing wrong)'
    if (-not $note) { $note = 'nothing wrong seen' }
    Set-Content -Path (Join-Path $Out "$($r.Name).notes.txt") -Value $note -Encoding utf8
}
Write-Host ''
$where = if ($Out -ne (Join-Path $root 'target\runs')) { ' -Dir "' + $Out + '"' } else { '' }
Write-Host ('Done. Read the runs with: scripts\check-runs.ps1' + $where)
