# Generate the media fixtures and the playback test assets for Lumen.
#
#   powershell -ExecutionPolicy Bypass -File tests\media\make-media.ps1
#       -> tests/media/out/ (gitignored): 10 s progressive/moov-end files,
#          a 20 s fragmented video/audio pair, a DASH tree.
#   powershell -ExecutionPolicy Bypass -File tests\media\make-media.ps1 -Fixtures
#       -> crates/media/tests/data/ (committed, < 150 KB total): tiny clips
#          used by the unit and decode tests.
#   powershell -ExecutionPolicy Bypass -File tests\media\make-media.ps1 -Smoke
#       -> tests/media/smoke/ (committed, 1.2 MB): the streams of smoke.py.
#
# Needs ffmpeg (9.x with libx264 + aac) on PATH.

param(
    [switch]$Fixtures,
    [switch]$Smoke,
    [string]$Out = ""
)

$ErrorActionPreference = "Stop"
$ffmpeg = (Get-Command ffmpeg -ErrorAction Stop).Source

if ($Fixtures) {
    $dir = Join-Path $PSScriptRoot "../../crates/media/tests/data"
} elseif ($Out -ne "") {
    $dir = $Out
} else {
    $dir = Join-Path $PSScriptRoot "out"
}
New-Item -ItemType Directory -Force $dir | Out-Null
if (-not ($Fixtures -or $Smoke)) { New-Item -ItemType Directory -Force (Join-Path $dir "dash") | Out-Null }

function Invoke-Ffmpeg([string[]]$FfmpegArgs) {
    & $ffmpeg -y -hide_banner -loglevel error @FfmpegArgs
    if ($LASTEXITCODE -ne 0) { throw "ffmpeg failed: $($FfmpegArgs -join ' ')" }
}

if ($Smoke) {
    $dir = Join-Path $PSScriptRoot "smoke"
    New-Item -ItemType Directory -Force (Join-Path $dir "hls") | Out-Null
    $av = @('-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=30:duration=6', '-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000:duration=6')
    $aac = @('-c:a', 'aac', '-b:a', '32k', '-ac', '1')
    $x264 = @('-c:v', 'libx264', '-preset', 'veryslow', '-crf', '34', '-pix_fmt', 'yuv420p', '-g', '30', '-keyint_min', '30', '-sc_threshold', '0') + $aac
    $fragments = @('-movflags', '+frag_keyframe+empty_moov+default_base_moof')
    $cenc = @('-encryption_scheme', 'cenc-aes-ctr', '-encryption_key', '000102030405060708090a0b0c0d0e0f', '-encryption_kid', '101112131415161718191a1b1c1d1e1f')
    Invoke-Ffmpeg ($av + $x264 + $fragments + @("$dir/avc.mp4"))
    Invoke-Ffmpeg ($av + $x264 + $fragments + $cenc + @("$dir/clearkey.mp4"))
    Invoke-Ffmpeg ($av + @('-c:v', 'libvpx-vp9', '-crf', '45', '-b:v', '0', '-g', '30', '-c:a', 'libopus', '-b:a', '32k', "$dir/vp9.webm"))
    Invoke-Ffmpeg ($av + @('-c:v', 'libsvtav1', '-crf', '50', '-g', '30', '-pix_fmt', 'yuv420p') + $aac + $fragments + @("$dir/av1.mp4"))
    Invoke-Ffmpeg ($av + $x264 + @('-f', 'hls', '-hls_time', '2', '-hls_playlist_type', 'vod', '-hls_segment_filename', "$dir/hls/s%d.ts", "$dir/hls/index.m3u8"))
    Invoke-Ffmpeg (@('-f', 'lavfi', '-i', 'testsrc2=size=2560x1440:rate=30:duration=4', '-c:v', 'libx264', '-preset', 'veryslow', '-crf', '42', '-pix_fmt', 'yuv420p', '-g', '30', '-movflags', '+faststart', "$dir/large.mp4"))
} elseif ($Fixtures) {
    $src = @('-f', 'lavfi', '-i', 'testsrc2=size=160x90:rate=30')
    $sine = @('-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000')
    $x264 = @('-c:v', 'libx264', '-preset', 'veryfast', '-pix_fmt', 'yuv420p', '-g', '30', '-keyint_min', '30', '-sc_threshold', '0')
    $aac = @('-c:a', 'aac', '-b:a', '48k', '-ac', '2')

    # 1 s baseline, faststart (moov first).
    Invoke-Ffmpeg ($src + $sine + @('-t', '1') + $x264 + @('-profile:v', 'baseline') + $aac + @('-movflags', '+faststart', (Join-Path $dir 'tiny.mp4')))
    # Same content, moov at the end (the default layout).
    Invoke-Ffmpeg ($src + $sine + @('-t', '1') + $x264 + @('-profile:v', 'baseline') + $aac + @((Join-Path $dir 'tiny-moov-end.mp4')))
    # High profile with B-frames -> composition time offsets (ctts).
    Invoke-Ffmpeg ($src + $sine + @('-t', '1') + $x264 + @('-profile:v', 'high', '-bf', '2') + $aac + @('-movflags', '+faststart', (Join-Path $dir 'tiny-high.mp4')))
    # 2 s fragmented: 0.5 s fragments, default_base_moof (trun data_offset relative to moof).
    $frag = @('-movflags', '+frag_keyframe+empty_moov+default_base_moof', '-frag_duration', '500000')
    Invoke-Ffmpeg ($src + @('-t', '2') + $x264 + @('-profile:v', 'baseline') + $frag + @((Join-Path $dir 'tiny-frag-v.mp4')))
    Invoke-Ffmpeg ($sine + @('-t', '2') + $aac + $frag + @((Join-Path $dir 'tiny-frag-a.mp4')))
    # 1 s VP9 + Opus and VP8 + Vorbis WebM (WebM demux/decode tests).
    $vpx = @('-c:v', 'libvpx-vp9', '-b:v', '200k', '-g', '30', '-pix_fmt', 'yuv420p')
    $vpx8 = @('-c:v', 'libvpx', '-b:v', '200k', '-g', '30', '-pix_fmt', 'yuv420p')
    Invoke-Ffmpeg (@('-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=30', '-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000') + @('-t', '1') + $vpx + @('-c:a', 'libopus', '-b:a', '64k', (Join-Path $dir 'tiny-vp9-opus.webm')))
    Invoke-Ffmpeg (@('-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=30', '-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000') + @('-t', '1') + $vpx8 + @('-c:a', 'libvorbis', '-b:a', '64k', (Join-Path $dir 'tiny-vp8-vorbis.webm')))

    # Solid #3366CC, 64x64, BT.709 limited range (decode colour test).
    Invoke-Ffmpeg (@('-f', 'lavfi', '-i', 'color=c=0x3366CC:s=64x64:r=30') + @('-t', '1') + $x264 + @('-profile:v', 'high', '-bf', '0', '-colorspace', 'bt709', '-color_primaries', 'bt709', '-color_trc', 'bt709', '-color_range', 'tv', '-movflags', '+faststart', (Join-Path $dir 'color-64.mp4')))
} else {
    $av = @('-f', 'lavfi', '-i', 'testsrc2=size=640x360:rate=30', '-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000')
    $x264 = @('-c:v', 'libx264', '-preset', 'veryfast', '-pix_fmt', 'yuv420p', '-g', '30', '-keyint_min', '30', '-sc_threshold', '0')
    $aac = @('-c:a', 'aac', '-b:a', '128k', '-ac', '2')
    $frag = @('-movflags', '+frag_keyframe+empty_moov+default_base_moof', '-frag_duration', '1000000')

    Invoke-Ffmpeg ($av + @('-t', '10') + $x264 + @('-profile:v', 'main') + $aac + @('-movflags', '+faststart', (Join-Path $dir 'progressive.mp4')))
    # 2 s VP9 + Opus WebM for the progressive/MSE test page.
    Invoke-Ffmpeg (@('-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=30', '-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000') + @('-t', '2') + @('-c:v', 'libvpx-vp9', '-b:v', '300k', '-g', '30', '-pix_fmt', 'yuv420p') + @('-c:a', 'libopus', '-b:a', '64k', (Join-Path $dir 'webm-vp9-opus.webm')))
    Invoke-Ffmpeg ($av + @('-t', '10') + $x264 + @('-profile:v', 'main') + $aac + @((Join-Path $dir 'moov-end.mp4')))
    Invoke-Ffmpeg (@('-f', 'lavfi', '-i', 'testsrc2=size=1280x720:rate=30') + @('-t', '20', '-an') + $x264 + @('-profile:v', 'high') + $frag + @((Join-Path $dir 'video-frag.mp4')))
    # Performance clips for the dropped-frame budget (progressive).
    Invoke-Ffmpeg (@('-f', 'lavfi', '-i', 'testsrc2=size=1280x720:rate=30') + @('-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000') + @('-t', '10') + $x264 + @('-profile:v', 'main') + $aac + @('-movflags', '+faststart', (Join-Path $dir 'progressive-720.mp4')))
    Invoke-Ffmpeg (@('-f', 'lavfi', '-i', 'testsrc2=size=1920x1080:rate=30') + @('-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000') + @('-t', '10') + $x264 + @('-profile:v', 'main') + $aac + @('-movflags', '+faststart', (Join-Path $dir 'progressive-1080.mp4')))
    Invoke-Ffmpeg (@('-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000') + @('-t', '20', '-vn') + $aac + $frag + @((Join-Path $dir 'audio-frag.mp4')))
    # ffmpeg's dash muxer writes segments relative to the working directory
    # (not the manifest), so run it inside the dash directory.
    Push-Location (Join-Path $dir 'dash')
    try {
        Invoke-Ffmpeg ($av + @('-t', '20') + @('-map', '0:v', '-map', '1:a') + $x264 + @('-profile:v', 'main') + $aac + @('-f', 'dash', '-seg_duration', '2', '-use_template', '1', '-use_timeline', '0', '-init_seg_name', 'init-$RepresentationID$.m4s', '-media_seg_name', 'chunk-$RepresentationID$-$Number%05d$.m4s', 'manifest.mpd'))
    } finally {
        Pop-Location
    }
}

$files = Get-ChildItem -Recurse -File $dir | Where-Object { $_.Extension -ne '.mpd' }
$total = ($files | Measure-Object Length -Sum).Sum
Write-Host ("{0}: {1} files, {2:N0} bytes" -f $dir, $files.Count, $total)
