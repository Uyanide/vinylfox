#!/bin/sh
# Writes the audio files of the manual playback check into the directory given; needs ffmpeg
# with libmp3lame.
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

# A steady 440 Hz tone over 9 s, cut into three files at samples inside codec frames; at
# 44.1 kHz, so most devices resample it. Any gap or click at a cut is audible.
tone='aevalsrc=exprs=0.3*sin(2*PI*440*t)|0.3*sin(2*PI*440*t):s=44100:d=9'
cuts='0 132301 264617 396900'
for codec in flac mp3; do
    case $codec in
        flac) args='-c:a flac -sample_fmt s16' ;;
        mp3) args='-c:a libmp3lame -b:a 320k' ;;
    esac
    # The uncut tone, for playing the same parts as segments of one file.
    # shellcheck disable=SC2086
    ffmpeg -nostdin -loglevel error -y -f lavfi -i "$tone" $args "$dir/tone.$codec"
    set -- $cuts
    for part in 1 2 3; do
        # shellcheck disable=SC2086
        ffmpeg -nostdin -loglevel error -y -f lavfi -i "$tone" \
            -af "atrim=start_sample=$1:end_sample=$2,asetpts=N/SR/TB" $args \
            "$dir/tone-$part.$codec"
        shift
    done
done
