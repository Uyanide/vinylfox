#!/bin/sh
# Regenerates the audio fixtures and the encoded CUE sheets; needs ffmpeg with libmp3lame,
# libvorbis and libopus, and iconv.
set -eu
cd "$(dirname "$0")/audio"

# gen <sample rate> <ffmpeg output args...>: 0.2 s of stereo silence.
gen() {
    rate=$1
    shift
    ffmpeg -nostdin -hide_banner -loglevel error -y -f lavfi -i "anullsrc=r=$rate:cl=stereo" \
        -t 0.2 "$@"
}

gen 44100 -c:a flac -sample_fmt s16 \
    -metadata title=Title -metadata artist="A / B" -metadata album=Album \
    -metadata album_artist=AA -metadata disc=1 -metadata track=2 \
    -metadata REPLAYGAIN_TRACK_GAIN="-6.50 dB" -metadata REPLAYGAIN_TRACK_PEAK=0.900000 \
    -metadata REPLAYGAIN_ALBUM_GAIN="-7.00 dB" flac16.flac
# The same tags in Matroska, which only the engine probe reads.
gen 44100 -c:a flac -sample_fmt s16 \
    -metadata title=Title -metadata artist="A / B" -metadata album=Album \
    -metadata album_artist=AA -metadata disc=1 -metadata track=2 \
    -metadata REPLAYGAIN_TRACK_GAIN="-6.50 dB" -metadata REPLAYGAIN_TRACK_PEAK=0.900000 \
    -metadata REPLAYGAIN_ALBUM_GAIN="-7.00 dB" tagged.mka
gen 96000 -c:a flac -sample_fmt s32 -bits_per_raw_sample 24 flac24.flac
gen 44100 -c:a libmp3lame -b:a 320k -id3v2_version 3 \
    -metadata title=Title -metadata artist=Artist -metadata track=3 cbr320.mp3
gen 44100 -c:a libvorbis vorbis.ogg
# R128 gains in Q7.8 dB: -10 and +2 relative to -23 LUFS.
gen 48000 -c:a libopus -metadata R128_TRACK_GAIN=-2560 -metadata R128_ALBUM_GAIN=512 opus.opus
gen 44100 -c:a aac aac.m4a
gen 44100 -c:a alac -sample_fmt s16p alac.m4a
gen 44100 -c:a alac -sample_fmt s16p alac.caf
gen 44100 -c:a pcm_s16le pcm.wav
gen 44100 -c:a wavpack -sample_fmt s16p wavpack.wv

# Encoded copies of the UTF-8 sheet; the GB18030 one with Windows line endings.
cd ../cue
{ printf '\357\273\277'; cat utf8.cue; } > bom.cue
sed 's/$/\r/' utf8.cue | iconv -f UTF-8 -t GB18030 > gb18030.cue
