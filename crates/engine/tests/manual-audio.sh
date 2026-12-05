#!/bin/sh
# Writes the audio files of the manual playback check into the directory given; needs ffmpeg.
set -eu
dir=${1:?usage: manual-audio.sh <dir>}
mkdir -p "$dir"

# A smooth beep every second, one semitone higher each second, for 10 s.
beeps='0.5*sin(2*PI*220*pow(2,floor(t)/12)*t)*lt(mod(t,1),0.8)*sin(PI*mod(t,1)/0.8)'
for rate in 44100 48000 96000 192000; do
    ffmpeg -nostdin -loglevel error -y -f lavfi \
        -i "aevalsrc=exprs='$beeps|$beeps':s=$rate:d=10" \
        -c:a flac -sample_fmt s32 -bits_per_raw_sample 24 "$dir/beeps-$rate.flac"
done

# 5.1, one speaker per second: front left, front right, center, LFE (60 Hz), rear left, rear right.
on() { echo "0.5*sin(2*PI*$2*t)*between(t,$1,$1+0.8)*sin(PI*(t-$1)/0.8)"; }
ffmpeg -nostdin -loglevel error -y -f lavfi \
    -i "aevalsrc=exprs='$(on 0 440)|$(on 1 440)|$(on 2 440)|$(on 3 60)|$(on 4 440)|$(on 5 440)':s=48000:d=6:channel_layout=5.1" \
    -c:a flac "$dir/speakers.flac"
