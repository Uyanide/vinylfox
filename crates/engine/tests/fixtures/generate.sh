#!/bin/sh
# Regenerates the engine fixtures; needs ffmpeg with libopus and libvpx, mkvpropedit and python3.
set -eu
cd "$(dirname "$0")"

# Ramps rise by 0.9 per second over 0.5 s, so a sample's value tells the time it was taken from.
for rate in 44100 48000 96000 192000; do
    ffmpeg -nostdin -hide_banner -loglevel error -y \
        -f lavfi -i "aevalsrc=exprs=0.9*t|0.9*t:s=$rate:d=0.5" \
        -c:a flac -sample_fmt s16 "ramp-$rate.flac"
done

# One continuous sine cut into two tracks at a sample inside a codec frame, so a gapless join
# reproduces the uncut sine exactly. 11964 samples is 0.2713 s.
sine() {
    name=$1
    shift
    ffmpeg -nostdin -hide_banner -loglevel error -y \
        -f lavfi -i "sine=f=440:r=44100:d=0.6,volume=0.5,aformat=channel_layouts=stereo,$name" "$@"
}
sine anull -c:a flac -sample_fmt s16 sine.flac
# The uncut sine in codecs whose frames after a seek depend on earlier ones; MP3 at a
# bitrate high enough that frames start without bit reservoir data.
sine anull -c:a libmp3lame -b:a 320k sine.mp3
sine anull -c:a libvorbis -q:a 2 sine.ogg
sine anull -c:a aac -b:a 96k sine.m4a
# Above 65535 Hz, mp4a's 16.16 sample-rate field cannot hold 96 kHz; esds holds it.
ffmpeg -nostdin -hide_banner -loglevel error -y \
    -f lavfi -i "sine=f=440:r=96000:d=0.5,volume=0.5,aformat=channel_layouts=stereo" \
    -c:a aac -b:a 96k sine-96000.m4a
sine anull -c:a libopus -b:a 96k -ar 48000 sine.opus
# The same stream with an OpusHead output gain of -6 dB (Q7.8: -1536); encoders leave it 0.
python3 - sine.opus gain.opus <<'PY'
import struct, sys
data = bytearray(open(sys.argv[1], "rb").read())
head = data.index(b"OpusHead")
struct.pack_into("<h", data, head + 16, -1536)
# The first page holds only the header; its CRC covers it with the CRC field zeroed.
end = 27 + data[26] + sum(data[27:27 + data[26]])
data[22:26] = bytes(4)
crc = 0
for byte in data[:end]:
    crc ^= byte << 24
    for _ in range(8):
        crc = ((crc << 1) ^ 0x04C11DB7 if crc & 0x80000000 else crc << 1) & 0xFFFFFFFF
struct.pack_into("<I", data, 22, crc)
open(sys.argv[2], "wb").write(data)
PY
for codec in "flac -sample_fmt s16" "libmp3lame -b:a 320k"; do
    ext=${codec%% *}
    [ "$ext" = libmp3lame ] && ext=mp3
    # shellcheck disable=SC2086
    sine atrim=end_sample=11964 -c:a $codec "sine-a.$ext"
    # shellcheck disable=SC2086
    sine atrim=start_sample=11964,asetpts=N/SR/TB -c:a $codec "sine-b.$ext"
done

# Constant levels per speaker: FL, FR, FC, LFE, BL, BR (the FLAC default 5.1 order).
ffmpeg -nostdin -hide_banner -loglevel error -y \
    -f lavfi -i "aevalsrc=exprs=0.1|0.2|0.3|0.05|0.15|0.25:s=48000:d=0.5:channel_layout=5.1" \
    -c:a flac -sample_fmt s16 surround51.flac
ffmpeg -nostdin -hide_banner -loglevel error -y \
    -f lavfi -i "aevalsrc=exprs=0.4:s=48000:d=0.5" \
    -c:a flac -sample_fmt s16 mono.flac

# Uncompressed, so the bitrate is exact: 48000 Hz * 16 bit * 1 channel = 768 kbps.
ffmpeg -nostdin -hide_banner -loglevel error -y \
    -f lavfi -i "aevalsrc=exprs=0.9*t:s=48000:d=1" \
    -c:a pcm_s16le pcm768k.wav

# Probe fixtures: 0.5 s of stereo silence.
probe() {
    ffmpeg -nostdin -hide_banner -loglevel error -y \
        -f lavfi -i "anullsrc=r=48000:cl=stereo" -t 0.5 "$@"
}
probe -c:a alac -sample_fmt s16p alac.caf
# R128 gains on the stream, as an Ogg Opus file remuxed by ffmpeg carries them.
probe -c:a libopus -b:a 96k -metadata:s:a:0 R128_TRACK_GAIN=-2560 \
    -metadata:s:a:0 R128_ALBUM_GAIN=512 opus.webm
# ffmpeg's own layout: title in the segment info, the rest at album level under its names.
probe -c:a flac -sample_fmt s16 \
    -metadata title=Title -metadata artist=Artist -metadata album=Album \
    -metadata album_artist=AA -metadata disc=1 -metadata track=2/9 \
    -metadata REPLAYGAIN_TRACK_GAIN="-6.50 dB" ffmpeg.mka
# A video track switches the reader to video target names.
ffmpeg -nostdin -hide_banner -loglevel error -y \
    -f lavfi -i "color=c=black:s=16x16:d=0.5" -f lavfi -i "anullsrc=r=48000:cl=stereo" -t 0.5 \
    -c:v libvpx-vp9 -c:a libopus -metadata title=Title -metadata artist=Artist \
    -metadata album=Album -metadata track=2 video.webm
# The spec layout: TITLE per level, the album artist inherited by the track.
probe -c:a flac -sample_fmt s16 -map_metadata -1 -metadata title=Ignored spec.mka
mkvpropedit --quiet spec.mka --tags global:spec-tags.xml
# ID3v2 with the title only, then an ID3v1 block that alone names the album.
probe -c:a libmp3lame -id3v2_version 3 -write_id3v1 0 -metadata title=Title id3.mp3
printf 'TAG%-30s%-30s%-30s%-4s%-30s\377' '' '' Album '' '' >> id3.mp3

# Non-audio bytes the bitrate must leave out: an ID3 cover and a Matroska attachment, each of
# noise so it barely compresses.
ffmpeg -nostdin -hide_banner -loglevel error -y \
    -f lavfi -i "nullsrc=s=96x96,geq=random(1)*255:128:128" -frames:v 1 -q:v 2 cover.jpg
ffmpeg -nostdin -hide_banner -loglevel error -y -i sine.mp3 -i cover.jpg -map 0 -map 1 \
    -c copy -id3v2_version 3 -metadata:s:v comment="Cover (front)" cover.mp3
ffmpeg -nostdin -hide_banner -loglevel error -y -i sine.opus \
    -attach cover.jpg -metadata:s:t mimetype=image/jpeg -c copy cover.mka
rm cover.jpg
# VBR without a Xing header, loud then quiet: the first frames overstate the average size.
ffmpeg -nostdin -hide_banner -loglevel error -y \
    -f lavfi -i "anoisesrc=c=pink:a=0.5:d=1,afade=t=out:d=1" -ac 2 \
    -c:a libmp3lame -q:a 0 -write_xing 0 noxing.mp3
