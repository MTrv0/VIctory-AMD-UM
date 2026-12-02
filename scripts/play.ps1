# Starts the title with the settings this fork is played with (README.md, "How to run it").
#   scripts\play.ps1 -Exe <path of your own copy's executable>
# -Safe         without the newer, faster ways (the first thing to try when something is wrong)
# -Fast         eleven newer, faster settings (about 5 to 7 ms a frame less); the default is without
#               them since 2026-11-30: a tester saw stale reflections and trailing textures with them
# -RayTracing   the title's own ray-traced indirect light: lit interiors, about a third slower
# -SeriesS      the Series S profile (1080p output, less memory asked for); not run on the PC this fork is measured on
# -FsrPC        the PC's FidelityFX 4.1.2 takes the title's own upscaling at the title's own sizes (for
#               -SeriesS: 1280x720 brought to 1920x1080; without it that profile's picture was wrong).
#               A LOWER PICTURE than the default (a quarter of the pixels drawn, the Series S detail
#               levels), for the frame rate: off unless given. Not with -Fsr4K or -FrameGen.
# -Fsr4K        PC FidelityFX 4.1.2 at 3840x2160 (native, ultra, quality, balanced or performance)
# -FrameGen     AMD FidelityFX frame generation on the host's upscaled frames (FSR 4K quality
#               unless -Fsr4K names another, and without VICTORY_THIN)
# -Build        target\diag (the default, the build all measurements are of) or target\release
# -More         other settings: -More @{VICTORY_PANEL='1'}
# Before the title starts, every shader is translated and the pipelines on record are made (below,
# "The warm-up"): minutes the first time with a build or with other settings, a second after that.
# -Shaders      the shader archives to translate (else the files named shaders* beside -Exe)
# -Record       this run writes down every pipeline the title creates, for the warm-ups after it
# -NoWarm       start at once, as before 2026-11-30    -WarmOnly   warm up and do not start
# -WarmAll      the warm-up makes EVERY pipeline on record, not only those earlier runs drew with: the first
#               use of an effect (a shot, an explosion) then finds it made. Once for a build and a driver;
#               long (it says how far it is; Ctrl+C stops it and the next -WarmAll goes on). -WarmLimit <n>:
#               at most n of them this time.
# -WarmBehind   nobody waits: while the game runs, two processes at idle priority make the pipelines on
#               record that are not made yet (about 0.5 GB of memory each; not started with under 8 GB
#               left to commit). They stop with the game and go on at the next start with -WarmBehind.
# Run it from a normal window, not as administrator: the driver then keeps its shader cache elsewhere.
param(
    [Parameter(Mandatory)][string]$Exe,
    [switch]$Safe,
    [switch]$Fast,
    [switch]$RayTracing,
    [switch]$SeriesS,
    [switch]$FsrPC,
    [ValidateSet('native', 'ultra', 'quality', 'balanced', 'performance')][string]$Fsr4K,
    [switch]$FrameGen,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [hashtable]$More = @{},
    [string[]]$Shaders = @(),
    [switch]$Record,
    [switch]$NoWarm,
    [switch]$WarmOnly,
    [switch]$WarmAll,
    [switch]$WarmBehind,
    [int]$WarmLimit = 0
)
$settings = @{
    VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_RELAY = '2'; VICTORY_WIDE_BACK = '1'; VICTORY_CARD_REHASH_RUNS = '1'
    VICTORY_JOIN_COPIES = '1'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_RELAY_COPY = '1'; VICTORY_CARD_STEPS = '2'
    VICTORY_INDIRECT_BATCH = '2'; VICTORY_MAP_THREADS = '1'; VICTORY_TITLE_PRIORITIES = '0'; VICTORY_CARD_AWAKE = '1'
    VICTORY_SHOW_AFTER = '1'; VICTORY_AMBIENT = '0.8'; VICTORY_D3D12_DRED = 'light'
}
# The release build reads the device-removed setting too now. It gets the fault records only:
# breadcrumbs cost frame time, and the release build is the one for playing
# (-More @{VICTORY_D3D12_DRED='light'} for the list and command a lost device stopped at).
if ($Build -eq 'release') { $settings.VICTORY_D3D12_DRED = 'faults' }
if ($Safe) {
    $settings.VICTORY_UNDER_WIDE = '0'; $settings.VICTORY_LAND_ECHO = '0'
} else {
    $settings.VICTORY_THIN = '1'; $settings.VICTORY_JOIN_PARTS = '8'; $settings.VICTORY_UPLOAD_AHEAD = '1'
    # Even frames (2026-12-01, run "floor", standing in one street at 7,650-8,070 draws). Left
    # alone the frames come short and long in turn, about 30 and 60 ms: 51-81 long ones of 120.
    # With this a frame is not shown before 95 % of the middle time of the last eight has passed
    # since the one before: 2-7 long of 120, the slowest tenth at 54-55 ms where it was 58-61, and
    # the mean 48.5-48.9 ms against 46.0-47.6. No frame is dropped; the frames that came early are
    # shown 5-8 ms later. To go back: -More @{VICTORY_SHOW_FLOOR='0'}
    $settings.VICTORY_SHOW_FLOOR = '1'
    # Measured on an RX 9070 XT, 32 GB (2026-11-26): 70-73 ms a frame without these, 54 with.
    # The title's 185 MB graphics heap in place, without the clamp of each indirect draw alone
    # (45 ms a frame here; not needed since the raw twins fix), and the compares of buffers
    # from 2 MiB on the card. To go back: -More @{VICTORY_PORT_CONSTANTS='0'; VICTORY_CARD_BUFFERS_MIN_MB='4'}
    $settings.VICTORY_PORT_CONSTANTS = '1'; $settings.VICTORY_PORT_CONSTANTS_ORDER = '0'
    $settings.VICTORY_CARD_BUFFERS_MIN_MB = '2'
    # Measured 2026-11-27 (ab-ports2, standing, 5,200 draws): 47.6 ms a frame without, 40.7 with.
    # What shaders write into copies of write-combined title memory of 1 MiB or more stays on the
    # card. To go back: -More @{VICTORY_WC_NO_BACK='0'}
    $settings.VICTORY_WC_NO_BACK = '1'
    # The title's physical memory in sections of 256 MB (2026-11-27; five runs, 132 samples after the
    # first minute in the world: none over 100 ms a frame, the longest 80.8; six runs without: six
    # over 100 ms, the longest 230.6). A Windows worker that rebuilds large pages walks every view of
    # a section for each page it moves, and the title's memory was one section of 6.1 GiB in about
    # 100,000 views. 256 or more: the 185 MB heap of port 1 must fit in one. To go back:
    # -More @{VICTORY_SECTION_MB='0'}
    $settings.VICTORY_SECTION_MB = '256'
    # Memory, measured 2026-11-28 (run "lean", 7 minutes; scripts\test-runs.ps1): private bytes at
    # most 26.6 GB where the run with none of these had 29.5, the textures' blocks 3.9 GB where
    # they were 6.4, no error and no lost device. Each also ran alone.
    # - Host copies of textures whose title memory is no longer mapped go after a second while
    #   the PC is short of memory (16,400 of them, 2.3 GB, in that run).
    # - Texture blocks of 8 MiB, new textures placed in the fullest: a block that empties is
    #   given back (80 were), where one of 64 MiB almost never empties.
    # - Small textures at multiples of 4 KiB in their block: 54,000 of them held 3.5 GB in
    #   pieces of 64 KiB and hold 0.9 GB so. This one was off since two lost devices on
    #   2026-11-25; 11 minutes in two runs without one since. If the card is lost
    #   ("host GPU device removed"), take it out first.
    # To go back: -More @{VICTORY_HOST_TEXTURE_SWEEP='0'; VICTORY_TEXTURE_BLOCK_MB='64';
    # VICTORY_TEXTURE_PLACE='first'; VICTORY_POOL_SMALL='0'}
    $settings.VICTORY_HOST_TEXTURE_SWEEP = '1'; $settings.VICTORY_TEXTURE_BLOCK_MB = '8'
    $settings.VICTORY_TEXTURE_PLACE = 'fullest'; $settings.VICTORY_POOL_SMALL = '1'
    # Host lists are reset 16 landed submissions after their own, not 64 (run "burylag",
    # 2026-11-28, 13 minutes): 1,000-1,100 of them alive where there were 1,550-1,720, and of their
    # command memory (blocks of 32 MB, which a reset does not give back) 4.2-4.7 GB where there
    # were 5.4; private bytes 23.3-23.8 GB where "lean" had 26.2-26.8 at the same minutes. The
    # frame the same, no lost device. Found by mcpeace on an RX 7800 XT. The wait was put in
    # against lost devices: if the card is lost, take this out with VICTORY_POOL_SMALL.
    # To go back: -More @{VICTORY_BURY_LAG='64'}
    $settings.VICTORY_BURY_LAG = '16'
    # Run "mjall" (2026-11-29, 15 minutes, all eight together, one run on a route of its own: not an
    # A/B): 47.3 ms a frame at 7,259 draws where the run before had 52.2 at 7,772, private bytes at
    # most 26.6 GB (27.4), no error. Which of them gives how much is not measured.
    # - The title's writes into guarded memory go through our own view without opening the block
    #   (7.3 million copies and 4.0 million stores so in that run; 13,034 stores not understood
    #   went the old way), and an asking of the write watch resets only the pages it found.
    # - Renderer ports 6 and 7: the guards' lock shared by faults and refreshes, the refreshes'
    #   planning beside the submitting thread, the heaps' records asked for at the title's submit.
    # - Long refreshes are cut finer for the helper threads.
    # - Picture: a texture slot left showing another texture after its swap was lost is made
    #   again from its own after 120 frames (918 in that run); the decoration bakes are known by
    #   their name too.
    # The first four came into this tree unrun; a fork that runs them all pointed at them (README,
    # credits). To go back: -More @{VICTORY_STORE_BESIDE='0'; VICTORY_COPY_BESIDE='0';
    # VICTORY_ASK_NORESET='0'; VICTORY_PORT_GUARD='0'; VICTORY_PORT_JOURNAL='0'; VICTORY_FINE_TAKE='0';
    # VICTORY_KEPT_SWEEP='0'; VICTORY_BAKE_BY_NAME='0'}
    $settings.VICTORY_STORE_BESIDE = '1'; $settings.VICTORY_COPY_BESIDE = '1'; $settings.VICTORY_ASK_NORESET = '1'
    $settings.VICTORY_PORT_GUARD = '1'; $settings.VICTORY_PORT_JOURNAL = '1'; $settings.VICTORY_FINE_TAKE = '1'
    $settings.VICTORY_KEPT_SWEEP = '120'; $settings.VICTORY_BAKE_BY_NAME = '1'
    # Two more, from another fork (README, credits), after two runs with them of 19 and 10 minutes
    # on 2026-11-29 (target\runs\reall.log; no error, "nothing wrong seen"):
    # - The end of each submission (the wait for the heaps' records, the lists sent, the landed
    #   lists reset) on a thread of its own: 0.9 ms of sending and 2.6 of that wait left the
    #   submitting thread, which waited for the new thread 0.3 ms a frame.
    # - A depth plane a later use in the same list reads is drawn from its twin before that use
    #   (about once a frame it saw the plane a frame old). No cost that shows.
    # Against the run before at like draw counts the frame is the same within the runs' noise
    # (49.1 ms against 50.8): neither is a measured gain yet.
    # To go back: -More @{VICTORY_SEND_STAGE='0'; VICTORY_PLANE_NOW='0'}
    $settings.VICTORY_SEND_STAGE = '1'; $settings.VICTORY_PLANE_NOW = '1'
    # The vehicles' missing panels and black paint (doors and hoods gone off trucks and vans, a
    # body black in full sun, a triangle to the ground). The title binds a mesh's vertex block as
    # a view without a length, its streams megabytes apart; such a view read zeros past its 4 MiB
    # line unless it began within 256 KiB of it, and zero positions and part numbers are a part
    # drawn at the model's origin. Now a view within 1 MiB of the line gets a window of 2 MiB
    # over it (a van's block of 1.1 MB measured in another fork began 128 KiB before a line; see
    # the README's credits). A run of 2026-11-29 among trucks and vans: "no panels missing"
    # (three minutes; the run of 2026-11-28 with a longer reach was right too, every run with
    # 256 KiB since has had some wrong). It costs about 0.3 GB of commit in windows; the frame's
    # cost is not measured. Streams farther than 1 MiB past the line are still cut: if a vehicle
    # is wrong again, try '2560' (more commit) before anything else. To go back: '256'.
    $settings.VICTORY_ROOT_REACH_KB = '1024'
    # Three shortcuts in how a batch of the title's drawing commands is gone through (2026-12-01,
    # each on and off in turns within a run, standing in one street at 8,000-9,000 draws):
    # - The lists and tables a batch fills are handed on, emptied, from the batch before, and two
    #   of a submission's lists are sized once: a profile had 13.5 % of the translating threads'
    #   working time and 14 % of the submitting thread's in the allocator, growing them from
    #   nothing every time. About 1 ms a frame each (give or take 0.6). Nothing is done
    #   differently with them: only where the memory comes from.
    # - A batch keeps which shader-resource table entries its draws handled and leaves them alone
    #   for its next draws (three in four of them), and what it made ready for reading stays so
    #   when another texture is first read in it: the median 1.8 ms lower standing in five pairs of
    #   five, nothing that shows while moving; the picture clean in that run. If a texture is ever
    #   stale, black or missing where it was not, take this one out first.
    # To go back: -More @{VICTORY_KEEP_ROOM='0'; VICTORY_PRESIZE='0'; VICTORY_DRAW_CACHES='0'}
    $settings.VICTORY_KEEP_ROOM = '1'; $settings.VICTORY_PRESIZE = '1'; $settings.VICTORY_DRAW_CACHES = '1'
    # Two more, by the run "tables" of 2026-12-01 (four switches on and off each by itself in
    # turns of 20 s, 35 phases standing in a street at 8,500-9,700 draws, fitted with the draws):
    # - A list holds what its tables show, one reference a resource, in place of every slot of
    #   every table taking its own (and retiring the one before): 1.1 ms a frame less (standard
    #   error 0.4). Its slots are made null before they are given back. It ran so, in turns, in two
    #   runs of 15 and 17 minutes with no lost device; if one is lost, take this out first.
    # - Whether anything new was written in a range is answered by an index of 1 MiB blocks: 0.7 ms
    #   (0.4), and 0.9 measured twice before; the same answers by test.
    # To go back: -More @{VICTORY_LIST_HOLDS='0'; VICTORY_NOTE_BLOCKS='0'}
    $settings.VICTORY_LIST_HOLDS = '1'; $settings.VICTORY_NOTE_BLOCKS = '1'
    # The threads a frame goes through one priority step higher: the submitting thread at
    # "highest", the threads that land, send, settle and translate lists above normal. Measured
    # 2026-11-29 (run cpu1, 51 pairs of 20 s phases, standing in a live street, 4,900 draws):
    # 44.7 ms a frame without, 42.6 with (-2.1, standard error 0.5); the slowest tenth of frames
    # 58.4 against 51.5 ms; 4.9 % more frames. The sound decoder is at "highest" too and nobody
    # listened in that run: if the sound crackles, go back with -More @{VICTORY_WORK_PRIORITY='0'}
    $settings.VICTORY_WORK_PRIORITY = '1'
    # Without -Fast the eleven newer settings above (the eight of "mjall", the send stage, the
    # early depth plane, the raised priorities) are NOT set: what is left is the settings of
    # 2026-11-28 (commit 724c0709) with the vehicles' reach at 1 MiB. A tester on an RX 7900 XT
    # played those for twenty hours and more, and on what came after saw screen reflections in
    # stale square tiles (puddles, wheels) and textures that trailed; here, on an RX 9070 XT, the
    # run without them was "good, panels and textures were good" (2026-11-30). Which of the
    # eleven it is has not been found, so all wait behind -Fast. What they gave, by their own
    # runs above: about 5 ms of 52 a frame for the eight (not an A/B) and 2 of 45 for the
    # priorities. Each unset is the code of that commit (read 2026-11-30). Not taken back: the
    # shader translator's changes since (versions 6 to 8; VICTORY_LIVE_QUADS='0' and
    # VICTORY_HALF_VIEWS='0' take two back, and every shader is then translated again).
    # One of them alone: -More @{VICTORY_WORK_PRIORITY='1'}
    if (-not $Fast) {
        foreach ($k in 'VICTORY_STORE_BESIDE', 'VICTORY_COPY_BESIDE', 'VICTORY_ASK_NORESET', 'VICTORY_PORT_GUARD',
            'VICTORY_PORT_JOURNAL', 'VICTORY_FINE_TAKE', 'VICTORY_KEPT_SWEEP', 'VICTORY_BAKE_BY_NAME',
            'VICTORY_SEND_STAGE', 'VICTORY_PLANE_NOW', 'VICTORY_WORK_PRIORITY') { $settings.Remove($k) }
    }
}
# Without the ray-tracing structure builder the title's rays walked structures that were never
# built, and the screen probes turned what they found into violet light: purple plants, bluish
# blotches in shade. Now such rays miss (seen 2026-11-28: "plants look good, rooms are good too").
# Not with -Safe, and it does nothing with -RayTracing. To go back: -More @{VICTORY_BVH_MISS='0'}
if (-not $RayTracing -and -not $Safe) { $settings.VICTORY_BVH_MISS = '1' }
# The host's FSR (and frame generation, which takes its depth and motion from it) is made for the
# Series X profile's 3840x2160 mode only: the layer ends the start with "FSR 4K requires Series X mode".
if ($SeriesS -and ($Fsr4K -or $FrameGen)) { Write-Host "-SeriesS does not go with -Fsr4K or -FrameGen: the host's FSR is for the Series X profile only."; exit 1 }
# The PC's FSR in place of the title's own, with nothing of the title swapped (the title's sizes
# stay): what another fork starts its Series S profile with. -Fsr4K loads the same upscaler itself.
if ($FsrPC -and ($Fsr4K -or $FrameGen)) { Write-Host "-FsrPC does not go with -Fsr4K or -FrameGen: those load the PC's FSR with the 4K mode themselves."; exit 1 }
if ($FsrPC) { $settings.VICTORY_FSR_PC = '1' }
if ($RayTracing) { $settings.VICTORY_BVH_BUILDER = '1'; $settings.VICTORY_AMBIENT_RT = '0.7,1.5' }
# With the builder on, every second frame waited 40-49 ms for one small fill of upload memory
# until the card had landed everything (run "portrt", 2026-11-28, A/B standing at 5,000 draws:
# median 118-142 ms a frame and a tenth of the frames over 144-166 without this, 83-97 and
# 93-115 with; the mean 95 and 92: the frames come evenly, there are hardly more of them).
# Found on this fork by orelha on an RX 9070 XT. To go back: -More @{VICTORY_PORT_RT='0'}
if ($RayTracing -and -not $Safe) { $settings.VICTORY_PORT_RT = '1' }
if ($Fsr4K) { $settings.VICTORY_FSR_4K = $Fsr4K.ToLowerInvariant() }
if ($FrameGen) {
    # Frame generation takes its depth and motion from the host's FSR upscale.
    $settings.VICTORY_FIDELITYFX_FRAMEGEN = '1'; $settings.VICTORY_THIN = '0'
    if (-not $Fsr4K) { $settings.VICTORY_FSR_4K = 'quality' }
}
# The title creates some 84,000 pipelines as it loads; only a run that writes them down
# (known-pipelines.bin in the cache folder; it holds the title's own code and stays there) lets
# the warm-up make them before a later start. What writing them costs a run is not measured:
# it is one run's work, not every run's.
if ($Record) { $settings.VICTORY_PIPELINE_BOOK = '1' }
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }

$victory = Join-Path $PSScriptRoot "..\target\$Build\victory.exe"
if (-not (Test-Path $victory)) { Write-Host "No $victory. Build it first (README.md)."; exit 1 }
if (-not (Test-Path $Exe)) { Write-Host "No $Exe."; exit 1 }
# (Other settings left over in this window go; where your files are stays.)
$paths = 'VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR', 'VICTORY_FIDELITYFX_DIR'
$inherited = @(Get-ChildItem Env:VICTORY_* | Where-Object { $_.Name -notin $paths })
foreach ($entry in $inherited) { Remove-Item "Env:$($entry.Name)" }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }
$discarded = $inherited | Where-Object {
    $_.Name -notin $More.Keys -and -not $_.Value.Equals([Environment]::GetEnvironmentVariable($_.Name))
} | Sort-Object Name
if ($discarded) {
    Write-Host "Discarded inherited values for $($discarded.Name -join ', '). Use -More to pass them explicitly."
}
$Exe = (Resolve-Path $Exe).Path
Push-Location (Join-Path $PSScriptRoot '..')   # victory.toml is looked for here
$console = if ($SeriesS) { 'series-s' } else { 'series-x' }
# The log's first lines: the PC, the build and the switches of the run, which a log could not
# say by itself (README.md, "A log worth sending"). The page file and the commit limit are
# there because runs end when Windows has no more to commit. No user or computer name.
try {
    $os = Get-CimInstance Win32_OperatingSystem; $cpu = @(Get-CimInstance Win32_Processor)[0]
    $ram = (Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory
    $page = (Get-CimInstance Win32_PageFileUsage | Measure-Object AllocatedBaseSize -Sum).Sum
    Write-Host ("PC: $($cpu.Name.Trim()), $($cpu.NumberOfCores) cores, $($cpu.NumberOfLogicalProcessors) threads; " +
        "$([math]::Round($ram / 1GB)) GB of RAM, $([math]::Round($os.FreePhysicalMemory / 1MB, 1)) free; " +
        "page file $([math]::Round($page / 1024, 1)) GB; commit limit $([math]::Round($os.TotalVirtualMemorySize / 1MB, 1)) GB, " +
        "$([math]::Round($os.FreeVirtualMemory / 1MB, 1)) of it free; $($os.Caption) build $($os.BuildNumber)")
    foreach ($card in Get-CimInstance Win32_VideoController) {
        Write-Host "Card: $($card.Name), driver $($card.DriverVersion)$(if ($card.DriverDate) { " of $($card.DriverDate.ToString('yyyy-MM-dd'))" })"
    }
} catch { Write-Host "PC: could not be read ($($_.Exception.Message))" }
$source = ''
if ((Get-Command git -ErrorAction SilentlyContinue) -and (Test-Path (Join-Path $PSScriptRoot '..\.git'))) {
    $short = git -C $PSScriptRoot rev-parse --short HEAD 2>$null
    if ($short) { $source = "; source $short$(if (git -C $PSScriptRoot status --porcelain -uno 2>$null) { ' with changes not committed' })" }
}
$asked = @($PSBoundParameters.Keys | Where-Object { $_ -notin 'Exe', 'More', 'Shaders' } | Sort-Object | ForEach-Object {
        if ($PSBoundParameters[$_] -is [switch]) { if ($PSBoundParameters[$_]) { "-$_" } } else { "-$_ $($PSBoundParameters[$_])" } })
$asked += @($More.Keys | Sort-Object | ForEach-Object { "$_=$($More[$_])" })
Write-Host "Build: target\$Build\victory.exe of $((Get-Item $victory).LastWriteTime.ToString('yyyy-MM-dd HH:mm'))$source; asked for: $(if ($asked) { $asked -join ' ' } else { 'nothing beyond the script''s own settings' })"
try {
    # The warm-up. Without it a start after a new build translates each shader when the title
    # first asks for it and compiles each pipeline when a draw first wants it: a long load and
    # hitches for the first sessions. Two steps, both with this run's settings (some decide the
    # form of a translation), both safe to stop with Ctrl+C (they go on where they were):
    # 1. Every shader into the cache. Done once for this executable, these settings and this
    #    cache folder (a line in play-warmed.txt beside the executable says so).
    # 2. The host pipelines of those earlier runs drew with, in processes of their own, so that
    #    the driver's cache has them. Only what is not made yet for this translator and driver.
    #    It knows the pipelines of runs started with -Record; with none on record it makes none,
    #    and the title compiles them as it goes, as before.
    if (-not $NoWarm) {
        $made = Get-Item $victory
        $said = "$($made.LastWriteTimeUtc.Ticks) $($made.Length) $env:VICTORY_CONFIG $env:VICTORY_GAME_DIR $env:VICTORY_CACHE_DIR " +
            (($settings.Keys | Sort-Object | ForEach-Object { "$_=$($settings[$_])" }) -join ';') + " $($Shaders -join ';')"
        $sha = [Security.Cryptography.SHA256]::Create()
        $stamp = -join ($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($said)) | Select-Object -First 8 | ForEach-Object { $_.ToString('x2') })
        $stamps = Join-Path (Split-Path $victory) 'play-warmed.txt'
        if (-not (Test-Path $stamps) -or $stamp -notin @(Get-Content $stamps)) {
            Write-Host "Warm-up: every shader is translated before the start (once for this build and these settings; it can take minutes. -NoWarm starts at once)."
            # (Unless -Shaders names them: the files beside the executable whose name begins
            # with "shaders"; with none such, every file of that folder under 2 GiB is read.)
            $beside = @(Get-ChildItem (Split-Path $Exe) -File -Filter 'shaders*' | ForEach-Object FullName)
            [string[]]$archives = if ($Shaders) { $Shaders | ForEach-Object { (Resolve-Path $_).Path } } elseif ($beside) { $beside } else { Split-Path $Exe }
            & $victory shaders $archives
            if ($LASTEXITCODE -eq 0) { Add-Content $stamps $stamp }
            else { Write-Host "Warm-up: the translation ended early (exit code $LASTEXITCODE); the title translates what is missing as it goes." }
        }
        # (-WarmAll: every pipeline on record; else those earlier runs drew with.)
        [string[]]$which = if ($WarmAll) { if ($WarmLimit -gt 0) { '--limit', "$WarmLimit" } else { @() } } else { '--used' }
        $warm = @(& $victory warm @which | ForEach-Object { Write-Host $_; $_ })
        if ($warm -match '^0 pipelines known') {
            Write-Host "Warm-up: no pipelines are on record, so none can be made ahead. One run with -Record writes them down; the starts after it make them here."
        }
    }
    # -WarmBehind: the rest of the pipelines on record, made beside the game (the processes are
    # the warm-up's own, at idle priority; the game's own start counts as one of the ten whose
    # compiles the driver keeps where the runs read them).
    if ($WarmBehind -and -not $WarmOnly -and -not $NoWarm) {
        $left = (Get-CimInstance Win32_OperatingSystem).FreeVirtualMemory / 1MB
        if ($left -ge 8) {
            $env:VICTORY_WARM_PROCESSES = '2'
            $behindLog = Join-Path (Split-Path $victory) 'warm-behind.log'
            $behind = Start-Process $victory -ArgumentList 'warm' -WindowStyle Hidden -PassThru -RedirectStandardOutput $behindLog
            try { $behind.PriorityClass = 'Idle' } catch { }
            Remove-Item Env:VICTORY_WARM_PROCESSES
            Write-Host "Warm-up beside the game: the pipelines not made yet, two processes at idle priority (its lines: $behindLog)."
        } else { Write-Host ("Warm-up beside the game: not started, {0:N1} GB left to commit (8 wanted)." -f $left) }
    }
    if (-not $WarmOnly) { & $victory run $Exe --execute --console $console }
} finally {
    if ($behind -and -not $behind.HasExited) { & taskkill /PID $behind.Id /T /F | Out-Null }
    Pop-Location
}
