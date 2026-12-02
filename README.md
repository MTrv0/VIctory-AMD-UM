# VIctory on an RX 9070 XT, 32 GB

A fork of [VIctory](https://github.com/Marvisak/VIctory), a compatibility layer
that runs an Xbox Series title natively on Windows from files the user supplies.
This one starts from [avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX)
and is worked on and measured on a smaller PC: a Radeon RX 9070 XT (16 GB) and
32 GB of RAM.

## The goal

**The Series X version at 4K output with ray tracing on, looking the way it does
on the Xbox**, on a PC with 32 GB of RAM and a 16 GB card.

In this order:

1. **A correct picture.** Textures and models reach full detail and stay there
   (no pop-in or pop-out, no flickering trees), and lighting is right: not too
   dark, not too bright, no flicker.
2. **Then the frame rate:** 30 fps or more, then as high a frame rate and as low
   frame times as the PC allows.
3. **Then memory:** room to spare on 32 GB.

The console shares one memory between its processor and its graphics chip; a PC
with a card of its own has two. The layer keeps copies of title memory on the
card and brings changes over in both directions, and most of a frame goes there.
The work here is on that: what can be read by the card in place, what is better
mirrored on the card, and what each copy costs.

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's developer
or publisher.

## Where it stands (2026-11-30)

**2026-12-01: even frames.** In the open world the frames came short and long
in strict turn, about 30 and 60 ms where the mean said 46: of 120 frames, 51 to
81 were long ones. A recorder of every frame's own share of the layer's
counters (`VICTORY_FRAME_SERIES`) showed that neither frame ends on a wait: a
frame that is all there and translated is worked through quickly, the title is
let go at that show and has then only begun the next one, which is worked at
beside the translating threads for twice as long. `scripts\play.ps1` now sets
`VICTORY_SHOW_FLOOR=1`: a frame is not shown before 95 % of the middle time of
the last eight has passed since the one before. Standing in one street on an
RX 9070 XT: 2 to 7 long frames of 120, the slowest tenth at 54-55 ms where it
was 58-61, the mean 48.5-48.9 ms against 46.0-47.6. No frame is dropped and the
picture is the same; the frames that came early are shown 5 to 8 ms later.
`-More @{VICTORY_SHOW_FLOOR='0'}` goes back.

**2026-12-01: the freeze at a shot.** A frame of half a second to a second at
the first shot of a gun, and shorter hitches when aiming, were looked into with
a recorder of what the process does while a pad's trigger is held
(`VICTORY_TRIGGER_WATCH`). They are the first drawing of an effect on this PC:
its pipelines were never made, the frame waits for them (up to half a second a
frame), and one compile in the driver takes from 2 ms to a second, a few of
them 9 to 16 s. A worker making a pipeline that a draw waits for now runs at
normal priority for it (`VICTORY_PIPELINE_URGENT`, on); that is not enough for
the long ones. What removes it is making every pipeline on record ahead:
`scripts\play.ps1 -WarmOnly -WarmAll`, or **Prebuild everything** in the
launcher; about an hour for 83,579 pipelines on 8 cores, once for a build and
a driver (see "The warm-up before the start"). The pad's rumble calls were
timed too and cost nothing.

**2026-12-01: from a reading of eikkapine's "jaxe", and a profile.** That fork
runs well for many people mostly by what its launcher starts: the Series S
profile (1280x720 drawn, brought to 1080p by the PC's FSR), a lock at 30 frames
a second, and every pipeline on record made before each start. On this PC the
Series S profile gives no frame at all (the title sends the same draws and one
thread of ours sets the frame: 50.3 ms against 48.8, with the card at 22 ms
busy for 29 and 5.6 GB of its memory used for 8.2); `play.ps1 -SeriesS -FsrPC`
is there for PCs short of memory (the PC's FSR takes the title's own upscaling,
which makes that profile's picture whole). Of its code, a list's record of the
table entries its draws handled was written here (`VICTORY_DRAW_CACHES`). A
profile of our own threads then named what the reading had not: 13.5 % of the
translating threads' time and 14 % of the submitting thread's in the allocator
(`VICTORY_KEEP_ROOM`, `VICTORY_PRESIZE`), and the submitting thread waiting an
eighth of its time for the guards' lock (`VICTORY_PORT_GUARD`, with `-Fast`:
2.1 ms a frame). `play.ps1` sets the first three: about 1 to 2 ms a frame each
standing in a street at 8,000-9,000 draws, each measured on and off in turns
within a run; their sum together is not measured. Two more followed from one run of four
switches in turns (`VICTORY_LIST_HOLDS` 1.1 ms, `VICTORY_NOTE_BLOCKS` 0.7), and a
count closed the making of a table in one copy (28 % of the new tables).

**2026-11-30/12-01: from a reading of astrongaimodel's "VIctory Native".** Most
of what that line names was here already; eight things were ported, each off
unless set, and run. One gave a gain here (unchanged ranges looked up by 1 MiB
blocks, `VICTORY_NOTE_BLOCKS=1`: 1.7 to 0.9 ms a frame on the submitting
thread). Descriptor writes in bursts and a pool of upload buffers work and
showed no gain; three are in the tree and not usable as built (the rows below
say why). The release build now keeps the card's fault records and has the
sampling profiler.

**2026-11-30: `scripts\play.ps1` starts without the eleven newest settings;
`-Fast` sets them.** A tester on an RX 7900 XT who had played the build of
2026-11-28 for more than twenty hours saw, on the builds after it, screen
reflections in stale square tiles (puddles, wet wheels), textures that
trailed, and more hitching. What `play.ps1` had begun to set since that build
was read against it: the eight settings of 2026-11-29 below, the end of a
submission on a thread of its own, a depth plane drawn before its use, and
frame threads at a higher priority. None is proven to be the cause, and which
it is has not been found; two short runs here without them looked right, so
they wait behind `-Fast` until someone finds it. The price is what they gave:
about 5 ms of 52 a frame in the one run of the eight, about 2 of 45 for the
priorities. The vehicles' fix (`VICTORY_ROOT_REACH_KB=1024`) stays set. If you
see those faults with `-Fast` and not without, one setting given back at a
time (`-More @{VICTORY_SEND_STAGE='1'}`) says which: please open an issue.

**After updating to this build the first start is long:** fixes changed
what the shader translator writes, so every shader is translated again and the
driver makes its pipelines anew. Leave it standing until the picture is whole
(the frame line's "being made" reaches 0), or run `victory shaders` and
`victory warm --used` first (under "How to run it").

Tested on one machine only: Windows 11, Ryzen 7 7800X3D, 32 GB RAM, Radeon
RX 9070 XT 16 GB. Series X profile, 3840x2160 output, in the open world, with the
settings `scripts\play.ps1` sets.

| | Frame | Memory |
|---|---|---|
| Ray tracing off, walking (7,000-9,000 draws) | 50-55 ms (18-20 fps), 9 frames in 10 under 63 ms | 23-25 GB private in one run of 7 minutes with the settings of the evening of 2026-11-28 (25-27 GB that afternoon, 28-30 GB before) |
| Ray tracing off, standing still | about 40 ms (25 fps) | the same |
| Ray tracing on (`-RayTracing`), walking (9,000 draws) | about 77 ms (13 fps) in one run of 7 minutes on the night of 2026-11-28; it was 92 ms on the same route without that night's fix | 27 GB private at the start of that run, 31.8 GB at its end with 0.3 GB of commit left: at the edge of 32 GB |
| Menus, loading screens | 33 ms (30 fps) | |

**2026-11-29:** one run of 15 minutes with what `scripts\play.ps1 -Fast` sets
(eight more settings, see "Fixed here"): 47 ms a frame at 7,300 draws in the
median (21 fps), 9 frames in 10 under 55 ms, private bytes 26.6 GB at most.
The run before it, on another route, had 52 ms at 7,800 draws and 27.4 GB. One
run, not a comparison on one spot: which setting gives how much is not measured.

It was 70-73 ms a frame (14 fps) on this PC with the settings of the fork it
started from. What sets the frame is the one thread that prepares and submits
the title's work to the card (about 40 of the 50 ms); the card is busy about
two thirds of a frame and has room. The figures are from runs of 4 to 7
minutes on routes that differ, read from the log's frame lines after the first
minute in the world; they are not a benchmark. Eighteen runs of 2026-11-28
(`scripts\test-runs.ps1`) had no error, no lost device and no run ended for
want of memory; the frame did not get shorter that day, the memory did.

Fixed here:

- **The frame is shorter with eight settings `scripts\play.ps1 -Fast` sets
  (2026-11-29; set without `-Fast` until 2026-11-30, see above).** What the title writes into memory the layer guards goes
  through the layer's own view without opening the block
  (`VICTORY_STORE_BESIDE`, `VICTORY_COPY_BESIDE`), an asking of the write
  watch resets only the pages it found (`VICTORY_ASK_NORESET`), renderer ports
  6 and 7 run together (`VICTORY_PORT_GUARD`, `VICTORY_PORT_JOURNAL`), and long
  refreshes are cut finer for the helper threads (`VICTORY_FINE_TAKE`). One
  run of 15 minutes with all of them: 47 ms a frame at 7,300 draws where the
  run before had 52 at 7,800, no error. Most of these were in the tree and had
  never been run together; reading
  [MJ26gaming/victory-rdna4-linux-rt-MJ26](https://github.com/MJ26gaming/victory-rdna4-linux-rt-MJ26),
  which runs them, pointed at them.
  **Not run on Linux:** that fork leaves port 6 off under Proton; with `-Fast`
  start there with `-More @{VICTORY_PORT_GUARD='0'}` if the title does not
  come up.
- **A texture slot could go on showing another texture for the rest of a run
  (2026-11-29).** When the swap to a slot's new texture was lost, nothing
  looked again. Such slots are now found and made from their own texture after
  120 frames (`VICTORY_KEPT_SWEEP=120`, set by `scripts\play.ps1 -Fast`; `0`
  only counts them): 918 in a run of 15 minutes. From the VI-BR-PORT line (edsuuu),
  by way of MJ26gaming's fork.
- **16-bit values read through tables move as whole numbers (2026-11-29).**
  The fix for the faces' formula pass covered one program; 77 programs (65 of
  the face network) read or write 16-bit values through a table the same way,
  and all of them now move the bits unconverted (`VICTORY_HALF_VIEWS`, on; `0`
  is as before). Faces still show wrong textures at times with it: it is not
  all of that fault. By tippythetaidum, from the same line. Every shader is
  translated again once (version 7).
- **Vehicles with panels missing or a body black in full sun (2026-11-29).**
  Doors and hoods gone off some trucks and vans, paint black where a door or
  a sign on the same vehicle was right, a stray triangle to the ground. The
  title binds a mesh's vertex block as a view without a length, with its
  streams megabytes apart; past a 4 MiB line of ours such a view read zeros
  unless it began within 256 KiB of the line. `scripts\play.ps1` now sets
  `VICTORY_ROOT_REACH_KB=1024` (a view within 1 MiB of the line gets a window
  over it): one short run among trucks and vans had none wrong. About 0.3 GB
  more commit. Streams farther past the line are still cut; `2560` reaches
  them at more commit. Found fixed the same way in VIctory-NVIDIA, by
  CristianCiubancan's measurements of a van's block.
- **From ReTerryDavis's ReVIctory, read on 2026-11-29 (not yet run in the
  game here).** On with nothing set: the texture unpacker steps 16 lanes at a
  time with AVX2 (the same bytes as before by test, about twice as fast on one
  thread; `VICTORY_BCPACK_AVX2=0` is the old one); three faults of the shader
  translator its instruction tests found (a lane written outside the active
  ones, the carry of a shift-and-add, float-to-integer conversions that now
  saturate), so every shader is translated again once (version 8), and those
  882 tests are kept; a note written without allocating when the system
  refuses memory (`VICTORY_LAST_WORDS=0`, `VICTORY_RESERVE_MB`); the warm
  never starts more than 8 processes (the driver reads its cache for the
  first 10 of an executable) and makes a pipeline again alone when its worker
  died. Off unless set, each to be judged by a run: a depth plane drawn from
  its twin before a use in the same list (`VICTORY_PLANE_NOW`), the heap
  pass's refreshes given to the frame's first list submitted
  (`VICTORY_SWEEP_FIRST`), tables made again behind a cut
  (`VICTORY_CUT_TABLES`), steps on the card that wait for a copy at its place
  (`VICTORY_PLACED_STEPS`), the end of a submission on a thread of its own
  (`VICTORY_SEND_STAGE`), the title's cache-flush list in the call of its
  neighbours (`VICTORY_TITLE_SUBMIT_MERGE`), and smaller ones the code names
  where it reads them. `scripts\test-runs.ps1 -Run reall` tries them together.
- **A pixel a program has discarded goes on with its neighbours (2026-11-29,
  pull request 4, by jac4e after Serph91P's for the project this one comes
  from).** Sums over a 2x2 block of pixels then read real neighbours: car glass
  is right with it. It also brought a fault, see "known to be wrong"
  (`VICTORY_LIVE_QUADS=0` is as before).
- Smaller, 2026-11-29: a texture copy larger than the level it goes into is cut
  to it (`VICTORY_COPY_CLIP`; it did not come up in 15 minutes here); with ray
  tracing a page placed on the card is not sent again over what the card built
  (`VICTORY_PLACE_TAKEN`); `VICTORY_WC_BAR=1` only for copies of 1 MiB or more.
- **On Linux the title stayed at its first black screen (2026-11-28, night).**
  Under Proton with vkd3d-proton (an RX 7800 XT on RADV) the settings of
  `scriptsplay.ps1` never got to the intro: 13 draws a frame for three
  minutes and no sound. The cause was the title's graphics heap read by the
  card in place (`VICTORY_PORT_CONSTANTS=1`); without it the same PC played,
  at about 53 ms a frame at 6,400 draws. The layer now leaves that setting
  off by itself under Wine. Found by a tester on CachyOS, who ran both. **Not
  run on Linux with this change yet**: until a build with it, start with
  `VICTORY_PORT_CONSTANTS=0` there.
- **Less memory held by the layer's own lists (2026-11-28, night).** A list the
  layer records the title's work into keeps its command memory when it is
  reset, and lists waited 64 landed submissions before they were used again:
  1,550 to 1,720 of them were alive, behind 174 blocks of 32 MB. They wait 16
  now (`VICTORY_BURY_LAG=16`, set by `scriptsplay.ps1`): about 1,000 alive,
  119 blocks, and 24.6 GB of private bytes at most in a run of 7 minutes where
  the run before had 26.6; the frame the same, no lost device. One run of 7
  and one of 13 minutes; a longer one is still to be made. Found by mcpeace
  (RX 7800 XT) and orelha (RX 9070 XT) in the Whiplash research corpus.
- **With ray tracing, every second frame was long (2026-11-28, night).** The
  submitting thread waited 40 to 49 ms for one small fill of upload memory
  until the card had landed everything. Without that wait
  (`VICTORY_PORT_RT=1`, set with `-RayTracing`) the frames come evenly: a
  tenth of them over 93 to 115 ms where it was 144 to 166, in an A/B run
  standing still. There are hardly more frames for it (92 ms a frame in the
  mean where it was 95): with ray tracing the card sets the frame. Found on
  this fork by orelha.
- **With ray tracing, structures were copied over one another (2026-11-28,
  late night).** The title asks its structure builder how large a structure
  is once packed, reads the answer before the builder's own store of it has
  come, takes that much memory by a stale figure and copies the structure
  over its neighbours: rays then walk what is not a structure. The size is
  now answered at the call (`VICTORY_BVH_SIZE_ANSWER`, on; `0` is as before;
  it acts only with the builder, so with `-RayTracing`), and structure views
  the title places in its heap memory give shaders their address. Two runs of
  the same route: 77 ms a frame with it and 92 without; in 600 frames no copy
  landed on another where 687 had, with 173 MB written over; pages the rays
  touched that held nothing 164 a frame where there were 1,037; fewer white
  specks and the lighting indoors right, by eye. Each packed structure now
  takes its unpacked size in the title's own pool. From VIctory-NVIDIA
  (tharun-37, Kikoarl, Rafa7046 for the trace line that measures it).
- **Faces: the pass that works out their expressions read its numbers wrong
  (2026-11-28, late night).** That compute pass reads seven buffers of 16-bit
  whole numbers through a descriptor table; the translation took them for
  16-bit fractions (measured on this card by a test: 0x7e01 came back as
  0xffff). It now has a second translation with whole-number views, used only
  while the views bound to it have those formats
  (`VICTORY_FORMULA_INTEGER`, on; `0` is as before). In two runs: faces wrong
  at all distances with it off, better with it on; one man's skin and tattoos
  were still wrong, so it is not all of the fault. From RAZDA4A-XEN.
- **Nine faults in the shader translator (2026-11-28, late night),** each a
  wrong translation that a card with waves 64 lanes wide takes too, each with
  a test, none yet tied to something seen in the picture: `s_min` and `s_max`
  set their flag to "the result is not zero" where the console sets the
  comparison; byte and halfword loads through a constant buffer returned the
  whole word; a lane read inside a whole-wave section of a value from before
  it came out as each lane's own; a 16-bit result that is to be sign-extended
  was zero-padded; half-float constants written into an instruction read as
  zero in a section; a changed rounding mode was not followed for half-float
  conversions; ray tests on instance nodes answered a miss where the hardware
  answers all ones; a wait loop of ordered pixels ran to its cap in lanes not
  running; and a translated shader another thread stored at the same moment
  was taken for a failure. The translator's version is 5: the first start of
  this build translates every shader again. From VIctory-NVIDIA (Melow-code,
  ghptc, 73N1X, Gaussian, mint17, yumaste, Kikoarl, Manley.B).
- **Smaller (2026-11-28, late night):** one lock where two were taken at
  every refresh of a host copy (Nazzgy); a texture's fingerprint is dropped
  with the memory it was taken of (mikey); and the sampling profiler
  (`VICTORY_PROFILE`) no longer reads past the top of a paused thread's stack
  while walking it (the fault was described by Wicked in the Whiplash corpus;
  checked by tests, not by a profiled run).
- **A save of the old layout could lose a part (2026-11-28, night).** When a
  save made by an older build was moved to the present layout and one of its
  files could not be read just then (another program held it), the rest was
  moved and the old folder removed. Now nothing is moved until all of it can
  be read. Found by skygabe and FBF on other lines of the project. Checked
  by a test; no save here was of the old layout.
- **On Intel processors the title could end at a `clzero` (2026-11-28,
  night).** The instruction is emulated where the processor lacks it; a line
  in a page that is read-only until its first write (the write watch keeps
  the title's pages so) was taken for not writable and reported as an illegal
  instruction. Found by skygabe, FBF and Chief Broseph (on an i7-13700K).
  Checked by a test only: this PC's processor has the instruction, so **it
  has not run with the game here; a report from an Intel PC is welcome.**
- **Black sand under water, and sound that cut in and out (2026-11-28,
  evening).** The title's indirect mesh draws carry their group count in the
  first of three numbers, and the clamp that guards them multiplied all three;
  the other two are not counts, so whole draws were thrown out (the sea bed
  among them). The music and speech streams ran dry when a frame was long and
  did not start again: the decoder now refills a stream that ran dry
  (`VICTORY_XMA_REFILL`, on; `0` is as before), and its thread runs above the
  others and looks every millisecond. Seen in one run of 3 minutes at a beach
  with the radio on: the sand right, the sound steady, the frame no longer
  than before (46 ms at 8,500 draws). From Zelbrad's pull request 2.
- **Purple plants and bluish blotches in shade (2026-11-28).** Without the
  ray-tracing structure builder the title's rays walked structures that were
  never built, and its screen probes turned what they found into violet
  light. Such rays now miss (`VICTORY_BVH_MISS=1`, set by `scripts\play.ps1`
  without `-RayTracing`; from VIctory-NVIDIA).
- **Less memory held on the card (2026-11-28):** host copies of textures whose
  title memory is no longer mapped are let go (16,000 of them, 2.3 GB, in
  seven minutes); texture blocks are 8 MiB, so a block that empties is given
  back; small textures lie at multiples of 4 KiB in their block, where 54,000
  of them held 3.5 GB in pieces of 64 KiB and now hold 0.9. The blocks of 8
  MiB ended a run at its start before: the host refuses an aliasing barrier
  for a texture too big for a block, which is no longer asked for.
- **Two faults of the shader translator (2026-11-28):** a division whose
  quotient was not a number overrode a zero numerator or an infinite
  denominator, and a select on a mask held as a number did not ask for the
  console's 32 lanes on a card whose waves are 64 wide. Whether either showed
  in the picture is not known.
- **The ocean's height map could not be copied back to the title** (its
  texture layout was not addressed): "a texture copied back could not be
  tiled" was in the log of the runs before, once each, and is in none since.
- **Smaller (2026-11-28):** a cancelled asynchronous call could complete
  another call's block; the storage queue's table was short of its last
  methods; the lists of a split submission kept their descriptor slots until
  the title reset them; the statistics panel ended the run at once on
  processors with two kinds of cores; `victory warm` marked pipelines it had
  left out as made.

- **Black flags, walls, clothes and road details, some for good, some until you
  moved nearer or further.** Small textures lie several to a 4 KiB block of
  title memory. When the title wrote a view of one, the views of its neighbours
  were taken to be of memory given to something else, and their slots were made
  empty and left out of the texture queue; a slot shaders pick by index stayed
  black until the title wrote it again. About 18,000 slots a run. They are now
  brought up to date from title memory instead (15 MB of uploads a run).
  `VICTORY_STALE_TEXTURES=start` is the rule as it was.
- **Frames of 100 to 230 ms in stretches while moving.** The title's physical
  memory was one section of 6.1 GiB mapped as about 100,000 views of a page,
  and a Windows worker that rebuilds large pages walks every view of a section
  for each page it moves. `scripts\play.ps1` now sets `VICTORY_SECTION_MB=256`:
  sections of 256 MB. Five runs with it had no frame sample over 100 ms; six
  without had six. Found and patched by ral-gamer.
- **Where the layer departed from the console's interface:** a size query that
  read every resource description after the first 8 bytes off; methods we have
  not written answering with a status where the caller expects a value or a
  structure; a queue table two methods short; newer device and list interfaces
  refused though their methods were there; a 32-bit wait that ignored its mask;
  three of the console's sampler address modes handed to the host as they were.
  None of these was known to show in the picture.
- **A texture slot picked by index could be taken as uploaded** when another
  draw had uploaded only its smaller levels (about 100 slots a run).

- **Props, plants and trees missing in a band of distance (about 10-20 m), with
  flickering shadows there.** A level-of-detail list that does not begin on 16
  bytes was read through a null view when it was kept for a recording, so every
  instance of the middle levels was drawn at instance 0's place with its pixels
  killed. The view is now moved as it is elsewhere (`VICTORY_LIST_TWINS_MOVE`,
  on). On AMD this is in the base too.
- **Shader writes in the first part of a big buffer never came back to title
  memory:** the compare of a shader-written range of 32 MiB or more on several
  threads left its first slice out.
- **The clamp of each indirect draw alone is not needed after the first fix**
  (`VICTORY_PORT_CONSTANTS_ORDER=0`): it cost 45 ms a frame on this PC.
- **The RDNA 4 shader compiler no longer crashes** on the pipelines it did (43
  of them here), by a pull request to the upstream project.

What is known to be wrong:

- **Without ray tracing, vehicles and some props in shade are near black.** The
  stand-in for the title's traced light does not reach their paint. With
  `-RayTracing` they are lit.
- **With ray tracing, some of the structures the title's rays walk are still
  wrong** (about 160 stray pages a frame; over 1,000 before the fix of the
  night of 2026-11-28, see above). Left alone that gives black rooms and
  black patches on shaded walls; `-RayTracing` therefore keeps the traced light
  within a band of the stand-in's estimate (`VICTORY_AMBIENT_RT=0.7,1.5`), which
  covers it and does not mend it. Some white specks may still show indoors.
  Letting the rays bring in more pages (`VICTORY_BVH_FAULTS_ALL=8192`) made
  the lighting indoors much worse in one run: leave it.
- ~~Some vehicles are wrong in full sun too: a body or a box painted black
  where it has a colour, and panels missing (doors, a hood).~~ **Fixed
  2026-11-28:** their paint programs read buffers bound a few hundred bytes
  before a 4 MiB line of our copies of title memory, and read zeros past it;
  such views now get a window over the line (`VICTORY_ROOT_REACH_KB`, 256).
  Three runs since, 40 minutes in all, without one.
- Black triangles hang from the open rear doors of some vans.
- A few black surfaces are still seen now and then; most are gone (see above).
- **The whole picture flickers for a split second now and then.** It was
  there before the changes of 2026-11-28 too. It is not in the frames the
  layer renders (every frame of two runs was compared with its neighbours:
  none differed from both in a quarter of the picture), and making every present wait for the display
  (`VICTORY_VSYNC=1`) did not end it. Not explained.
- **A few frames of 160 to 530 ms in every run of some minutes,** which the
  frame line's mean hides; the log's `frame times:` line now counts them.
- Faces, skin and tattoos show green or wrong textures at times: fewer since
  the fix of the night of 2026-11-28, still there after the fixes of
  2026-11-29 (see above).
- **A black light flickers near some shop windows (since 2026-11-29).** It
  comes with pull request 4 in two particle programs and is gone with
  `-More @{VICTORY_LIVE_QUADS='0'}` (which makes the shaders again once). Why
  is not found yet.
- **The stand-in for the title's traced light reads the wrong view for the
  scene's depth** (a stencil plane, found 2026-11-29): its shading of creases
  and corners never acts. `VICTORY_AMBIENT_TRUE_DEPTH=1` reads the right one;
  it changes the picture and has not been looked at in play, so it is off.
- **Memory is tight on 32 GB:** 0.2 to 1.3 GB of commit is left in play, and a
  run ends when the system refuses more. Since 2026-11-28 `scripts\play.ps1`
  holds less on the card and in its own lists (see "Fixed here"): 24.6 GB of
  private bytes at most in a run of 7 minutes, where it was 26.6 that afternoon
  and 29.5 before; what is left to commit did not rise with it (0.4 GB at the
  lowest), and a run of 13 minutes reached 29 GB as textures came in: longer
  runs are still to be made.
  Every megabyte in the card's memory is charged as commit too. Restart
  Windows before a long session, or give it a page file of 32 GB or more.
- **Small textures at multiples of 4 KiB were turned off once,** after the card
  was lost twice on 2026-11-25 with them; the likely cause was mended since
  and two runs (11 minutes) had no loss. If a run ends with "host GPU device
  removed", run with `-More @{VICTORY_POOL_SMALL='0'; VICTORY_BURY_LAG='64'}`
  and report it (the second is the wait before a host list is used again,
  shortened on 2026-11-28 for the memory it holds).
- The first run of a new build stutters while the driver makes pipelines
  (`victory warm` makes them ahead), and the world takes long to load in.

Measured and not worth it on this PC, so left off: `VICTORY_WIDE_CHUNK`,
`VICTORY_ASK_HOLD_PAGES`, `VICTORY_ASK_FIRST` and `VICTORY_DYNAMIC_SLAB` (A/B
runs of 2026-11-28: under a millisecond, or none at like draws), `VICTORY_PORT_CBV`,
`VICTORY_PORT_GUARD`, `VICTORY_PORT_JOURNAL`, `VICTORY_WIDE_SPIN`,
`VICTORY_LANE_CORE`, `VICTORY_WIDE_THREADS`, `VICTORY_WRITTEN_VIEWS`,
`VICTORY_PORT_RT` without `-RayTracing`, a bigger share of the card for windows
(`VICTORY_WINDOWS_BAR_PCT`). `VICTORY_SLOT_EVICT` (letting go of idle textures
that descriptor slots still show, from another fork) freed nothing here: the
title shows its textures through heaps its shaders pick from by index, and
which of those slots are read is not known. The title's two "load a pipeline
compiled ahead of time" calls are refused, and need not be written: it then
creates every one of those pipelines the usual way (28,000 a run, checked by
the shaders' own marks). Mapping title pages lazily, as another project
does, would save little here: 85 % of the views the card's page mappings make
are touched, and a mapping call takes 3 to 8 microseconds in play.

### Switches

`scripts\play.ps1` sets what this fork is played with; `-More @{NAME='value'}`
adds or overrides. Every `VICTORY_...` switch is described in a comment where it
is read.

| Switch | What it does |
|---|---|
| `-RayTracing` | The title's own ray-traced indirect light, kept in a band of the stand-in's estimate; about a third slower |
| `-Safe` | Without the newer, faster ways: the first thing to try when something is wrong |
| `-Fsr4K native`, `ultra`, `quality`, `balanced`, `performance` | AMD's FSR 4 on the host, from the full output size down to half of it a side (under "FSR 4 upscaling and frame generation") |
| `VICTORY_PORT_CONSTANTS=1` (set) | The title's 185 MB graphics heap is read by the card where the title writes it. Left off under Wine or Proton, where the title did not start with it (`force` turns it on there) |
| `VICTORY_CARD_BUFFERS_MIN_MB=2` (set) | Buffers from 2 MiB are compared on the card instead of on the processor |
| `VICTORY_SECTION_MB=256` (set) | The title's physical memory in sections of that many MB (`0`: one section, as before; 256 or more with the setting above) |
| `VICTORY_HOST_TEXTURE_SWEEP=1` (set) | Host copies of textures whose title memory is no longer mapped go after a second while the PC is short of memory (`0`: only by the card's own rule) |
| `VICTORY_TEXTURE_BLOCK_MB=8`, `VICTORY_TEXTURE_PLACE=fullest` (set) | Texture blocks of that size, new textures placed in the fullest, so that blocks empty and are given back (`64` and `first`: as before) |
| `VICTORY_POOL_SMALL=1` (set) | Small textures at multiples of 4 KiB in their block instead of 64 KiB (`0`: as before; the first thing to take out if the card is lost) |
| `VICTORY_BURY_LAG=16` (set) | Host lists are reset 16 landed submissions after their own instead of 64: about a third fewer alive and 0.7 to 1.1 GB less of their command memory in a run of 13 minutes, the frame the same (`64`: as before; take it out with the one above if the card is lost) |
| `VICTORY_PORT_RT=1` (set with `-RayTracing`) | With ray tracing every second frame waited 40 to 49 ms for the card; without that wait the frames come evenly (a tenth of them over 93 to 115 ms where it was 144 to 166; the mean frame 92 ms where it was 95) (`0`: as before) |
| `VICTORY_BVH_MISS=1` (set without `-RayTracing`) | The title's rays miss while the ray-tracing structures are not built, instead of walking unbuilt memory: ends the purple plants and bluish shade |
| `VICTORY_FILE_PHYSICAL=1` | The title's physical memory in temporary files instead of the page file (about 4 GB; `VICTORY_FILE_PHYSICAL_DIR` says where). It runs; what it saves is not measured yet |
| `VICTORY_KBM_PC=1` | Keyboard and mouse as the pad: W A S D, F2 or the key left of 1 locks the mouse for looking, Esc or P frees it, left button fire, right button aim |
| `VICTORY_ALLOW_TEARING=1`, `VICTORY_VSYNC=0` or `1` | Presents that may tear; the interval of every present |
| `VICTORY_POOL_STATS=1` | The textures in blocks counted by the size of their pieces |
| `VICTORY_STALE_TEXTURES=start` | The rule for textures packed into one block as it was before 2026-11-27 (slots made empty); `0`: no slot is ever taken to be stale |
| `VICTORY_VRAM_BUDGET_MB=<n>` | No more than that of the card's memory taken as the budget; less on the card is less commit, and textures held back. Not measured here |
| `VICTORY_RECHECK_LATE=<frames>` | Uploaded textures picked by index are looked at again for as long as they are shown, for a texture the title fills late |
| `VICTORY_PANEL=1` | The run's numbers on the picture (F3 shows and hides it): frame and submitting time, the card, its memory by kind, processor cores, and what is left to commit |
| `VICTORY_AB=<seconds>,<switch>,...` | Flips the named switches within one run and reports each phase (diagnostics builds) |
| `VICTORY_MAP_CENSUS=1` | The title's page-mapping calls by who asked for them, and whether the views they make are ever touched |
| `VICTORY_FAULT_SAMPLE_MS=5` | Paging per frame, and which threads stand on kernel locks |
| `VICTORY_CULL_PROBE=1` | The card's side of the title's culling and of the draws that follow it |
| `VICTORY_NEUTRAL=<rrggbbaa>` | The stand-in texture in a colour of its own, to tell a waiting texture from a dark one |
| `VICTORY_INPLACE_POOL=1` | An experiment: the title's physical pages as sections the card opens, so buffers are placed on them with no copy |
| `-SeriesS` (or `--console series-s` to `victory run`) | The Series S profile: the title draws at about 1280x720 for a 1080p output (a softer picture) and asks for less memory. It is for cards short of memory: it lightens the card's work, not the processor's, and the frame here is set by the processor (a tester on an RX 9070 XT and a Ryzen 5 7600X: 12 fps at 7,700 draws with the card a third busy). It does not go with `-Fsr4K` or `-FrameGen`: the host's FSR is for the Series X profile only. Not run on this PC |
| `VICTORY_OUTPUT=1920x1080` | The title renders to that output size itself (Series X profile): 1280x720, 1664x936, 1920x1080, 2560x1440, 3840x2160, and for wide screens 2560x1080, 3440x1440, 3840x1080, 5120x1440 (the title frames those itself, nothing is stretched). With `-Fsr4K` too. Not run on this PC |
| `VICTORY_UI_RES=2560x1440` | The size the title's interface is told, for a 16:9 interface on a wide screen while the world stays wide. Not run on this PC |
| `VICTORY_BORDERLESS=1` | The title's window without a frame, fitted to the screen and centred. Not run on this PC |
| `VICTORY_NO_VIGNETTE=1` | Without the dark corners of the title's last pass (its shader is translated again under a name of its own; the others are not). Not run on this PC |
| `VICTORY_AMBIENT_REFLECT=<0 to 1>` | With `VICTORY_AMBIENT`: a cap on the stand-in light's reflections, against surfaces that shine where no light is (set and empty: the pull request's value; unset: off). Not run on this PC |
| `VICTORY_XMA_REFILL=0` | Sound streams that ran dry are not refilled, as before 2026-11-28 |
| `VICTORY_XMA_PRIORITY=time-critical` | The sound decoder's thread at "time critical", as the title's own audio thread, in place of "highest" (the default, as before). From pull request 6: with the title's priorities as it sets them (`VICTORY_TITLE_PRIORITIES=0`) its eight job workers are at "highest" too, and in a fork whose submitting thread is also there (ReVIctory) the sound cut out with the frame rate. Not yet heard to help here, and a long decode at that level holds a processor, so it is off unless set; the log says which priority the thread got |
| `VICTORY_SIM_STEP_MAX_MS=125` | The game's longest simulation step in ms (the title's is 66.7): below 15 fps the game no longer runs in slow motion. One of 100, 125, 150, 200, 250 (floats the title's read-only data holds; one displacement of one load is changed, no code moves). Off unless set |
| `VICTORY_NO_SCREEN_OVERLAY=1` | Without the whole-screen texture the title's last pass blends over the picture (its shader translated again under a name of its own, as with `VICTORY_NO_VIGNETTE`): against a dark band at the top of the screen, gone in a run with this and `VICTORY_FG_UI_LAYER=0` together (which of the two did it is not known). Off unless set |
| `VICTORY_FORMULA_INTEGER=0` | The faces' formula pass without its whole-number translation, as before the night of 2026-11-28 (the log says once which of the two runs) |
| `VICTORY_BVH_SIZE_ANSWER=0` | With `-RayTracing`: a structure's packed size is not answered at the builder's call, as before the night of 2026-11-28 (`VICTORY_BVH_TRACE=1` writes a count of copies that landed on others every 600 frames) |
| `VICTORY_QUAD_GUARD=1` | Off. Pixel programs that read a neighbouring pixel inside a branch take their own value where the neighbour is not running, in place of a stale one. Its price: such pixels at an edge take the sharpest level of their texture. The pixel shaders are translated once more under a name of their own. One run, with its pipelines still being made: not judged |
| `VICTORY_FRAME_INTERVAL_MS=16.667` | Lets the title go above 30 fps (menus and videos reach 60; the game's clock stays right) |
| `VICTORY_HALF_VIEWS=0` | 16-bit values through tables as before 2026-11-29 (the faces' formula pass then has its own fix again); the shaders are made again once |
| `VICTORY_LIVE_QUADS=0` | A discarded pixel leaves its program at once, as before pull request 4: without the black flickering light, and without that request's fix for glass; the shaders are made again once |
| `VICTORY_KEPT_SWEEP=<frames>` | 120 with `play.ps1 -Fast`, not set without. A slot left showing another texture after its swap was lost is made again after that many frames; `0` counts such slots and leaves them |
| `VICTORY_WORK_PRIORITY=1` | Set by `play.ps1 -Fast`. The threads a frame goes through one priority step higher (the submitting thread at "highest"; landing, sending, settling and translating above normal): 44.7 ms a frame without, 42.6 with, standing in one street (2026-11-29). Not judged driving, and nobody listened to the sound in that run |
| `VICTORY_KEPT_SWEEP_SAFE=1` | Off unless set; for use with `-Fast`. The sweep above makes a slot again only when its new texture has had an upload and was not made while earlier lists may still run; otherwise the slot is left as it is and looked at again. Built 2026-11-30 after a code reading (an unfilled texture shows the leftovers of its memory block: square tiles of another texture); not yet judged in the game |
| `VICTORY_SCRATCH_BY_COMMIT=0` | On unless `0`. While Windows has little commit left (the texture pool's rule, `VICTORY_SPARE_COMMIT_MB`), the lists' idle scratch memory is kept to 128 MB instead of 1 GiB. Only memory nothing holds is let go |
| `VICTORY_SHED_RETRY=1` | Off unless set. When Windows refuses memory at the commit limit (title memory, the buffer shader writes are fetched into, a host list), the idle scratch memory and every empty texture and staging block are let go and the allocation is tried once more, before the title gets a null or the run ends. Not yet judged in the game |
| `VICTORY_SHOW_FLOOR=0` | Set to `1` by `play.ps1` (95; or a percent from 50 to 100). A frame is not shown before that share of the middle time of the last eight shows has passed since the one before, at most 30 ms held: the frames of 30 and 60 ms in turn become frames of about 47 (2026-12-01: 2-7 long frames of 120 against 51-81; mean 48.5-48.9 ms against 46.0-47.6). No frame is dropped; early frames are shown later by the held time |
| `VICTORY_FRAME_SERIES=1` | Diagnostics build. Every counter of the five-second lines read at each present; every 240 frames (or the number given, from 30) one line: how many frames were long, after how many frames the next long one came, how a frame's time goes with the next one's (-1: long and short in turn), which times and counts differ between the long frames and the rest, every frame's time, and the same for the title's own frame beginnings and present calls |
| `VICTORY_PIPELINE_URGENT=0` | On unless `0`. A pipeline worker making a pipeline that a draw waits for runs at normal priority until it is made, in place of the workers' lowest (2026-12-01: a shot's first drawing waited 505 ms for 13 pipelines; with it a single compile of about a second still held a frame, so it shortens the wait and does not remove it) |
| `VICTORY_TRIGGER_WATCH=<file>` | Every build; off unless set (`1`: `trigger-watch.txt`). A line for every press of a pad's trigger: how long each was held, the frames' times at rest before, with the left alone, the right alone, both, and after, each long frame with the pull before it, and the rumble calls' time; the stacks of the busiest threads by what was held (and while a frame is overdue) in the file. It stops 28 threads for a moment every 10 ms while a trigger is held |
| `VICTORY_DRAW_CACHES=0` | Set to `1` by `play.ps1`; off in the code unless `1`. A list keeps which shader-resource table entries its draws handled (the slot's descriptor made from the same record, what it shows brought up to date) and leaves them alone for its next draws, and what a list's draws made ready for reading stays ready when another texture is first read in the list. 2026-12-01: three in four entries left alone; the median 1.8 ms lower standing (five pairs of five), nothing that shows moving; the picture clean in that run. A texture stale, black or missing where it was not: set this to `0` first |
| `VICTORY_KEEP_ROOM=0` | Set to `1` by `play.ps1`; off in the code unless `1`. The steps and tables a host list fills, and the tables of a recording, are handed on emptied from the one before (pools of 128) in place of growing from nothing in every list. About 1.1 ms a frame (give or take 0.6; 2026-12-01). Nothing is done differently with it |
| `VICTORY_PRESIZE=0` | Set to `1` by `play.ps1`; off in the code unless `1`. What a submission's steps do, and a range of the write watch's journal, are sized once in place of growing an element at a time. About 1 ms a frame (give or take 0.6; 2026-12-01) |
| `VICTORY_LIST_HOLDS=0` | Set to `1` by `play.ps1`; off in the code unless `1`. A list holds one reference to each resource its fresh tables show until it has run, in place of every dynamic slot keeping its own; the slots are made null views before they are given back. 2026-12-01 (four switches in turns, 35 phases): 1.1 ms a frame less (standard error 0.4). A lost device after this became a default: set it to `0` first |
| `VICTORY_LIST_VIEWS_OWNED=1` | Off unless set. A recording's views stay with it when its thread turns to another. 2026-12-01: taken up again 531 times of 547,860, the frame 0.5 ms longer if anything (standard error 0.4): not worth its 20 MiB |
| `VICTORY_TABLE_CENSUS=1` | Off unless set; changes nothing. One line counting the tables made afresh for draws. 2026-12-01: about 29,500 asked for a frame, 12,300 the list had made already, 5,000 new but for their constant buffers, 11,500 new altogether, 8 slots and 1.5 constant buffers each: a table made in one copy from an earlier one would serve 28 % of the new ones, and was not built |
| `VICTORY_FSR_PC=1` | `play.ps1 -FsrPC`; off unless set. The PC's FidelityFX takes the title's own upscaling calls at the title's own sizes, on either console profile (not with `VICTORY_FSR_4K`). With `-SeriesS`: 1280x720 brought to 1920x1080, a lower picture than the default; here it gave no frame (2026-12-01) |
| `VICTORY_PORT_CENSUS=1` | Off unless set; changes nothing. One line counting the title buffers and windows at or over 4 GiB that get a host copy: how many are one stretch of a section and could be used in place if renderer port 1 took all title memory. 2026-12-01: 149 of 4,884 windows, so that was not built |
| `VICTORY_FLIGHTS_AHEAD=<n>` | Off unless set. A submission is prepared only when at most n earlier ones are still on the card or being copied back. At 4 the frames are even and 8 ms longer (54 ms where the mean was 46); at 10 and more it does next to nothing. Kept for measuring; the floor above is what `play.ps1` uses |
| `VICTORY_NOTE_BLOCKS=0` | Set to `1` by `play.ps1`; off in the code unless `1`. Whether anything new was written in a range is answered by an index of 1 MiB blocks before the notes are walked: the looks cost 0.8-0.9 ms a frame on the submitting thread where they cost 1.7, twice measured (2026-11-30), with the same answers by test; 0.7 ms (standard error 0.4) on 2026-12-01 in turns with three others |
| `VICTORY_DESC_BATCH=1`, `VICTORY_DESC_NULLS=1` | Off unless set. Descriptors written into the card's heap in bursts of up to 32 (18-26 ns a write on an RX 9070 XT against 148-155), and null descriptors copied from ones made once. Both work; the thread that writes them took as long per slot either way in two runs: no gain shown here |
| `VICTORY_UPLOAD_POOL_MB=<n>` | Off unless set. Up to n MB of the lists' upload buffers are kept for the next lists in place of made new. Works; only about 3 uploads a frame go this way here |
| `VICTORY_CMP64_DWORDS=1` | Off unless set; part of the shader cache's key only while set. Ordered 64-bit integer compares are made of their two halves: the card's shader compiler orders some of them wrongly (324 of 800 cases on an RX 9070 XT with operands in overlapping register pairs). None of the title's six programs with such a compare has that shape |
| `VICTORY_CARD_STEPS_LEARN=1` | Off unless set; not usable as built. Fills the title rewrites after sending are learned and done on the CPU from then on. One page learned sent three submissions a frame the slow way for the rest of the run |
| `VICTORY_TITLE_WRITES_TELL=1` | Off unless set; not usable as built. A write under a texture picked by index was to bring its next look forward; in a whole run it brought none forward |
| `VICTORY_GPU_RO_CHECK=1`, `VICTORY_GPU_RO_SKIP=1` | Off unless set. Memory the title makes read-only to the GPU is left out of the handling of shader writes; the check found nothing declared written there, so the skip removes nothing here |
| `VICTORY_D3D12_DRED=faults` | Now read by the release build too, and what `play.ps1` gives it: the card's fault records without breadcrumbs. `light` (the diagnostics build's) adds the list and command a lost device stopped at |
| `VICTORY_COPY_CLIP=0` | A texture copy larger than its destination level is passed whole, as before 2026-11-29 (still counted in the log) |
| `VICTORY_PLACE_TAKEN=0` | With `-RayTracing`: a page placed on the card at a submission is sent again at the next look, as before 2026-11-29 |
| `VICTORY_AMBIENT_TRUE_DEPTH=1` | Off. The stand-in for traced light reads the scene's depth from the resolve's depth view, not its stencil plane. Changes the picture without ray tracing; not looked at in play yet |
| `VICTORY_BAKE_BY_NAME=0` | The decoration bakes that get a texture pass ahead of them are the listed programs only, as before 2026-11-29 |

## How to run it

You need Windows 10/11 x64, a CPU with AVX2, a Direct3D 12 GPU with shader
model 6.6 and mesh shaders, Rust (the toolchain is pinned), the MSVC build
tools, and your own dump of the title.

### The launcher (UM-Launcher)

Double-click `UM-Launcher.cmd` in this folder. It opens a window with three
steps, and shows first the one that is not done yet:

1. **Your game.** Name the executable of your own copy (the folder must hold
   the whole package and be outside this one), and, if you want FSR or frame
   generation, the folder with AMD's two libraries. The window says what it
   finds there and writes `victory.toml` for you.
2. **Build.** It says whether Rust and the C++ build tools are installed
   (and, if not, installs them with winget on a click, or opens the pages to
   get them from), then builds `victory.exe` on a click, with the compiler's
   lines shown in the window. "Get the newest source" is `git pull`.
3. **Play.** The settings as buttons (standard, fast or safe; ray tracing;
   Series X or S; FSR; frame generation; which build; the warm-up; a log of
   the run; other switches as `NAME=value`), a line saying what is missing if
   something is, and **Play**. The title starts in a console window of its
   own, as below.
   **Prebuild everything** under it makes every pipeline on record without
   starting the game (about an hour on 8 cores, once for a build and a
   driver; it can be closed and goes on where it was). Without it the game
   runs all the same, and the first drawing of something new on your PC (a
   gun's first shot, an explosion) can stand still for up to a second.

The launcher is a PowerShell script (`scripts\launcher.ps1`), so there is
nothing to build or install for it, and it does nothing `scripts\play.ps1`
does not: step 3 shows the command line it runs, to copy into a report. It
keeps your choices in `launcher.json` here (not committed). Start it the
normal way, not as administrator. If Windows asks about a file from the
internet, that is because the folder came out of a downloaded archive.

### By hand

```powershell
git clone https://github.com/MTrv0/VIctory-AMD-UM
cd VIctory-AMD-UM
copy victory.example.toml victory.toml      # then set your paths, outside this folder
cargo build --locked --profile diag -p victory --features diagnostics
scripts\play.ps1 -Exe <path of your copy's executable>
```

Build with `--features diagnostics`: without it the memory lines and most of
the switches in the table above are not in the executable.

For playing, the release build is a little faster: about 4 % more frames a
second standing at one spot on an RX 9070 XT (27.3 against 26.3, one pair of
runs, 2026-11-30). It has the frame-time lines but not the memory lines or the
frame's split, so measure with the diagnostics build.

```powershell
cargo build --locked --release -p victory
scriptsplay.ps1 -Exe <path of your copy's executable> -Build release
```

`scripts\play.ps1 -Fast` adds the eleven newest settings (a shorter frame;
under "Where it stands" why they are not set without it). `-Safe` leaves out
the faster ways altogether; try it first when something is wrong. `-RayTracing` turns the title's ray-traced indirect light on. `-SeriesS`
starts the title as a Series S (under "Switches"; not with `-Fsr4K` or
`-FrameGen`).

### Taking a log of a run

The layer logs to the console. To keep a run, send it to a file as well:

```powershell
scripts\play.ps1 -Exe <path of your copy's executable> *>&1 | Tee-Object target\myrun.log
```

With switches, they go before the `*>&1`:

```powershell
scripts\play.ps1 -Exe <path> -More @{VICTORY_PANEL='1'} *>&1 | Tee-Object target\myrun.log
```

A log worth sending:

- **One thing changed at a time.** `play.ps1` drops `VICTORY_...` values left
  over in the window, so a run has the script's settings and what `-More`
  names; if it dropped any, the log's first line names them.
- **Ten minutes, of them several in the open world**, on a route you can walk
  again. The first minute in the world is loading and is left out when frame
  times are read. Close the game by its window; the last lines say how it ended.
- **What you saw and when, by the clock.** "A black wall on screen from 22:24:45
  to 22:25:45, gone on walking nearer" can be found in a log; "some black
  textures" cannot. The log's times are UTC. A screenshot helps.
- **The PC.** `play.ps1` writes it as the log's first lines since 2026-11-30:
  the processor and its cores, RAM, the page file and the commit limit, each
  card with its driver version, the Windows build, then the build of
  `victory.exe`, the commit of the source and the switches asked for. No user
  or computer name is among them. A log from before that needs them by hand.
- **Do not build or run tests while the game runs.** On 32 GB the compiler takes
  the commit the title needs, and the run ends with "The paging file is too
  small".

Windows PowerShell writes the file as UTF-16, with the console's line breaks
inside long lines. To read or search it:

```powershell
Get-Content target\myrun.log | Set-Content -Encoding utf8 target\myrun.txt
Select-String -Path target\myrun.log -Pattern ' ERROR ', 'method not implemented', 'device removed'
Select-String -Path target\myrun.log -Pattern 'ms/frame \(' | Select-Object -Last 20
```

The lines that say most, each printed every few seconds:

| Line | What to read in it |
|---|---|
| `N fps, M ms/frame (P preparing ... D draws/frame` | The frame. Compare only samples alike in draws: 9,000 draws cost more than 5,000 |
| `... MB left to commit` | How near the run is to its end: it ends when the system refuses more. Here it falls to 200-400 MB at its lowest and the run lasts |
| `textures picked by index, the queue: ...` | Textures waiting; at its end, the slots brought up to date in place of made empty |
| `the card's clock per frame` | How busy the card is, and whether it waits behind us or for the title |
| `dropped N without a host pipeline` | Draws left out. With ray tracing off, 100 to 300 a frame are the structure builder's and are meant |

A log holds the paths of your folders (your user name among them) and the
names of the title's shaders, no game data. Look through it before you post it.

### Checking a build with the game

`scripts\test-runs.ps1 -Exe <path>` goes through a set of runs one after
another, each with its settings, what to do in it and its own log in
`target\runs` (`-List` shows them; `-Run defaults,blocks` picks some).
`scripts\check-runs.ps1` then reads the logs and says of each run whether it
failed (an error, a lost device, out of commit, a crash), its frame times and
memory in the open world, and what the run was made to show. It reads any log
of a run: `scripts\check-runs.ps1 -Files target\myrun.log`.

### FSR 4 upscaling and frame generation

Both use AMD's own PC libraries, which are not in this repository. To set
them up:

1. **Download two files from AMD's GitHub**, from the folder
   [`Kits/FidelityFX/signedbin` of the FSR SDK 2.4.0](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v2.4.0/Kits/FidelityFX/signedbin):
   - `amd_fidelityfx_upscaler_dx12.dll` (57,664,272 bytes; FSR 4.1.2): for
     `-Fsr4K` and for frame generation.
   - `amd_fidelityfx_framegeneration_dx12.dll` (29,679,376 bytes): for
     `-FrameGen` only.

   Open each file's page there and use "Download raw file". Take them from
   AMD's repository, not from a DLL collection site: a file named
   `amd_fidelityfx_dx12.dll` (one file for everything, the older API) is NOT
   what is loaded here, whoever signed it.
2. **Check them** (optional, a minute): in PowerShell,
   `Get-AuthenticodeSignature <file>` must say `Valid` with the signer
   `Advanced Micro Devices`.
3. **Put both in one folder outside this repository**, for example
   `C:\victory-data\fidelityfx-2.4.0`. Do not rename them. Nothing else has to
   be in the folder; the loader library of the SDK is not needed.
4. **Name the folder** in `victory.toml`:

   ```toml
   [paths]
   fidelityfx_dir = 'C:\victory-data\fidelityfx-2.4.0'
   ```

   or set the environment variable `VICTORY_FIDELITYFX_DIR` to it (it wins
   over the file).
5. **Run:**

   ```powershell
   scripts\play.ps1 -Exe <path> -Fsr4K quality      # the upscaler alone
   scripts\play.ps1 -Exe <path> -FrameGen           # frame generation (and the upscaler at quality)
   ```

If the run ends in its first second with `no amd_fidelityfx_upscaler_dx12.dll
there`, the folder named is not the one the files are in (the message says
which folder was looked in).

**Frame generation** (`-FrameGen`; in a build without diagnostics too since
2026-11-28, with `VICTORY_FIDELITYFX_FRAMEGEN=1`) is AMD's
FidelityFX frame generation on the host: the title asks for none. It takes
the depth and the motion vectors of the title's own FSR upscale and presents
through AMD's proxy swap chain, which puts one generated frame between two
real ones. The log says `FidelityFX frame generation: ...` when it starts and
counts the generated frames every 300 presents. What to know:

- It needs `-Fsr4K` (it turns `quality` on if you name none) and an RGBA8
  swap chain, which is what this fork presents with.
- It turns `VICTORY_THIN` off, so the real frames underneath are slower than
  without it. Two runs on the machine above: 74.7 ms a real frame at 7,700
  draws and 70.3 ms at 6,300 with frame generation (so 27 to 28 frames a
  second shown), against 47 to 57 ms without. Not a comparison on one route.
  The statistics panel (`VICTORY_PANEL=1`) says "X2 FG" while frames are
  generated.
- The real rate here is far below what the technique is meant for: expect
  artefacts in fast motion and about one real frame more of delay to your
  input.
- Switches: `VICTORY_FG_UI_LAYER=0` (the title's UI layer is not handed to
  the proxy on its own: only the frame as it is before the UI),
  `VICTORY_FG_FENCE_WAIT=1` (the proxy's threads wait on fence events instead
  of spinning; not measured), `VICTORY_FG_SENT_AHEAD=1` (its presents sent
  ahead as the others are).

Frame generation was brought to this project by **hashcat**, who ported
**SlaktarnVI**'s implementation of it.

`scripts\play.ps1 -Exe <path> -Fsr4K quality` selects 2560×1440 input for
the retail 1.0.2.1 Series X 4K SDR profile. `balanced` selects 2258×1270
and `performance` selects 1920×1080. `native` renders at the output size
(FSR as anti-aliasing only: the slowest) and `ultra` at 1/1.3 of it a side
(about 2954×1662); both are from Zelbrad's pull request 2 and were not
measured on this PC. All output 3840×2160, or the size `VICTORY_OUTPUT`
names. With `victory run` directly, set `VICTORY_FSR_4K` to the preset name.
The log reports the provider at context creation and the actual input and
output sizes at the first successful temporal dispatch. The title profile
and PC FidelityFX bridge were ported from [DexNom/VIctory](https://github.com/DexNom/VIctory/commit/ab34a8b21477c94da2a6cf07249138e8bc84602e).

On a hybrid-graphics PC, the runtime and offline pipeline checks prefer a
high-performance adapter with Shader Model 6.6. The runtime logs its adapter
name, PCI vendor and device IDs, and dedicated VRAM. Set
`VICTORY_D3D12_ADAPTER` to a zero-based DXGI index or part of the adapter's
name to select it explicitly. With the launcher, pass
`-More @{VICTORY_D3D12_ADAPTER='NVIDIA'}`.

**The warm-up before the start (2026-11-30).** `scripts\play.ps1` now does
both of the following itself before the title starts, with the run's own
settings: every shader of the archives beside your executable translated
(once for a build and its settings; 25,700 shaders, minutes when none is in
the cache, seconds when they are), then the pipelines on record made in
processes of their own. Later starts skip the first step and spend under a
second on the second. `-NoWarm` starts at once as before, `-WarmOnly` warms
up and does not start, `-Shaders <files>` names the archives.
**Pipelines can only be made ahead once a run has written them down:** start
one run with `-Record` (it sets `VICTORY_PIPELINE_BOOK=1`; what that costs the
run is not measured here, and the record holds the title's own code, so it
stays in your cache folder). On the PC this fork is measured on, the start
after such a run made 4,419 pipelines in 22 s before the title's first line
(of 83,560 on record: those earlier runs drew with), and the load after it
was smoother. Without a record the title compiles its
pipelines as it loads and draws, as before, and the first sessions with a new
build or driver hitch until the driver's cache has them.

**Every pipeline on record (2026-12-01).** The start's warm-up makes only the
pipelines earlier runs drew with, so the first drawing of anything else still
waits for its compile in the middle of play. `-WarmAll` (with `-WarmOnly`: no
start) makes all that the record holds: measured here on 1,500 not made
before, 2 ms each at the median, a third of a second for one in ten, 9 to
16 s for a few; about 8 processor-hours for 83,579, an hour with 8 processes.
It prints how far it is every 1,000, can be stopped and goes on where it was;
`-WarmLimit <n>` makes at most n this time. `-WarmBehind` starts the game at
once and makes them beside it in two processes at idle priority (about 0.5 GB
each; not started with under 8 GB left to commit; not yet run with the game
here). A pipeline the title creates only in a run that was not recorded is
not in the record: one more run with `-Record` writes it down.

By hand (both can be stopped and go on later):

```powershell
target\diag\victory.exe shaders <the shader archives>   # every shader translated, minutes
target\diag\victory.exe warm --used                     # pipelines earlier runs drew with, for a new driver or build
```

Commands, debugging switches and upstream's own description:
[docs/README-fxceless.md](docs/README-fxceless.md). Every `VICTORY_...` switch is
described in a comment where it is read.

## What is different here

Against the fork this started from: the fixes and the settings under "Where it
stands", the diagnostics in the switch table, and pull requests of the upstream
project merged as they came. What that fork itself adds to VIctory, in short
(the reasons and the measurements, from its own PC, are in
[docs/findings.md](docs/findings.md)):

- **List calls are written down, not carried out, on the title's threads**
  (`VICTORY_THIN`): eight threads of ours translate them.
- **Submissions are prepared by a thread of ours and joined**
  (`VICTORY_ASYNC_SUBMIT`, `VICTORY_JOIN_PARTS`), with what can be spread over
  threads spread: refreshes, compares (AVX2), descriptor records, landings.
- **What shaders wrote comes back beside the write guards**, by the dwords that
  changed, on a thread of its own (`VICTORY_RELAY`, `VICTORY_LAND`).
- **Buffer fills that need bytes still on the card are done on the card**
  (`VICTORY_CARD_STEPS`) instead of waiting for it.
- **The title's writes are caught more cheaply**: one view opened at a fault,
  blocks that rest, places in the title's code that look before they write.
- **Textures go up on a copy queue of their own** and a slot shows one only after
  its upload ran, which also ended a device loss that came every 15 minutes or so.
- **Boats float**: textures that shaders write and the title's CPU reads go back
  to title memory (from fxceless and Geckomacabre, on by default here).
- **Frame record and replay** with per-pass times and shader variants compared
  turn by turn ([docs/replay.md](docs/replay.md)).

## Credits

This is a tree of other people's work with more on top. This copy is published
without its history; the commits and their authors are in the projects named
here.

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors: the loader, the runtime services, the Direct3D 12 back end and
  the shader recompiler.
- **[avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX)**: the fork
  this one started from: the renderer patches, the submitting thread, the
  texture queue and most of what is listed above.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**: the fork
  that one started from, and the people whose pull requests it carries.
- **[DexNom/VIctory](https://github.com/DexNom/VIctory)**: ray tracing fixes,
  cube gradients, sparse textures.
- **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**:
  the ambient light idea, pipeline workers, and work by romainhedouin.
- **[FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY)**.
- **[myokex/victory-amd](https://github.com/myokex/victory-amd)**: the guard over
  every view of a page (with Spexivus, joroyt and tightfall), and Joshua Odom's
  reads into title memory.
- **Geckomacabre** and **cxy0072019-sketch**: the texture read-back.
- **trustno1-coder/VIctory-NVIDIA**: the prelude pool, the card budget, slot
  eviction and other ports named in the commits.
- **Zelbrad** ([pull request 1](https://github.com/MTrv0/VIctory-AMD-UM/pull/1),
  with ideas credited there to **SlaktarnVI** and **RAZDA4A-XEN**): the title's
  physical memory in files, keyboard and mouse as the pad, the panel's fix for
  hybrid processors, descriptor slots given back together, tearing. Taken by
  hand, each behind its switch.
  [Pull request 2](https://github.com/MTrv0/VIctory-AMD-UM/pull/2): the sea
  bed's draws, the sound that cut out, the FSR presets `native` and `ultra`,
  wide screens, the window without a frame, the interface's size and the
  vignette switch.
- **[readmet3xt-lab/foxhound](https://github.com/readmet3xt-lab/foxhound)** and
  VIctory-NVIDIA again (2026-11-28): the fix that lets small texture blocks
  run, the sweep of unmapped texture copies, rays that miss unbuilt structures,
  two translator fixes, the ocean's read-back, and the counts that showed what
  small textures cost. And from VIctory-NVIDIA on the night of 2026-11-28, by
  the authors of its commits: **tharun-37** (a structure's size answered at
  the builder's call), **Kikoarl** (structure views' addresses, the instance
  nodes' answer), **Rafa7046** (the trace summary), **Melow-code**, **ghptc**,
  **73N1X**, **Gaussian**, **mint17**, **yumaste**, **Manley.B**,
  **trustno1-coder** and **Pedro Castro** (the translator fixes and the quad
  guard), **Nazzgy** and **mikey** (the refresh's lock, the fingerprints).
- **[crossducking/RAZDA4A-XEN](https://github.com/crossducking/RAZDA4A-XEN)**:
  the whole-number translation of the faces' formula pass (its commit names
  a pull request 12 of that project as the source).
- **[MJ26gaming/victory-rdna4-linux-rt-MJ26](https://github.com/MJ26gaming/victory-rdna4-linux-rt-MJ26)**
  (2026-11-29), and through it the VI-BR-PORT line it is built on: **edsuuu**
  (the sweep of slots whose swap was lost, the copy cut to its level, the
  warnings around decoration bakes, the depth view of the traced light's
  resolve, renderer ports 6 and 7), **tippythetaidum** (16-bit values through
  tables as whole numbers), **Taynan Piza** (placed pages keep their
  write-watch number), and its own measurements of which settings to run
  together.
- **[ReTerryDavis/ReVIctory](https://github.com/ReTerryDavis/ReVIctory)**
  (2026-11-29; zeex64's commits, and through it **VIREX**'s two planners from
  Belobug's project): the AVX2 texture unpacker, the instruction tests and the
  three translator faults they found, last words, the warm's limit and retry,
  the depth plane drawn before its use, the heap pass's order, the send stage,
  the submission merge patch, the translators' cost line and lock work, the
  checked keep of a moved texture, the stand-ins, the streaming probe, and its
  notes on the console's interface. Taken by hand, each behind its switch.
- **Zelbrad** again
  ([pull request 6](https://github.com/MTrv0/VIctory-AMD-UM/pull/6), ported by
  them from ReVIctory and their own earlier fixes): the sound decoder's
  priority as a switch, the game's longest simulation step
  (`VICTORY_SIM_STEP_MAX_MS`), the screen overlay switch; and for pointing
  this project at ReVIctory with a measured comparison.
- **jac4e** (pull request 4 here) and **Serph91P** (the same change for
  avatarmanz/VIctory-7900XTX): discarded pixels that go on with their quad.
- **hashcat**: AMD FidelityFX frame generation on the host's upscaled frames
  (`-FrameGen`), got working on this project by porting **SlaktarnVI**'s
  implementation of frame generation.
- **The Whiplash research corpus** (the project's shared notes of findings):
  **mcpeace** and **orelha** for the lists' command memory and, orelha, the
  wait with ray tracing, measured on this fork; **skygabe**, **FBF** and
  **Chief Broseph** for the save that lost a part and the `clzero` on guarded
  pages; **Wicked** for the profiler's walk past a stack's top.
- **ral-gamer**: the title's physical memory in sections, and the trace of the
  Windows worker that showed why it is needed.
- **[skornuta/victory-memory-stack](https://github.com/skornuta/victory-memory-stack)**:
  read for its memory work; what of it is here came by way of VIctory-NVIDIA.
- **astrongaimodel's "VIctory Native"** (a line from fxceless/victory-fork with
  parts of several others): the look for unchanged ranges by blocks,
  descriptor writes in bursts and cached null descriptors, the pool of upload
  buffers, card steps that learn late writes, the tell of title writes to
  textures picked by index, GPU-read-only memory left out of shader writes,
  the 64-bit compare by halves and its test, the counters of why a clamp batch
  ended, and the release build's fault records and profiler.
- **[eikkapine/jaxe](https://github.com/eikkapine/jaxe)** (GPL-3.0): read
  whole on 2026-12-01 for why it runs well for many. From it: the list's
  record of handled table entries and the epoch that a first read leaves alone
  (written here after its `draw.rs` and `host.rs`), the PC's FSR on either
  console profile, and three settings of its launcher that were tried.
- **[XCL](https://github.com/ivall/xcl)** (GPL-2.0-only) was read for how the same
  title behaves under another layer; no code of it is here.
- This fork's changes were made with [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as VIctory. See [LICENSE](LICENSE); the one file that is not
covered is named in [docs/asset-policy.md](docs/asset-policy.md).
