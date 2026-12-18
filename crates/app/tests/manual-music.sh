#!/bin/sh
# Writes the music library of the media control steps into the directory given: two 40 s
# tracks with distinct titles, colors as covers and one multi-artist track. Needs ffmpeg and
# metaflac.
set -eu
dir=${1:?usage: manual-music.sh <dir>}
mkdir -p "$dir"

# name, tone frequency, cover color, then tag arguments for metaflac.
track() {
    name=$1 freq=$2 color=$3
    shift 3
    ffmpeg -nostdin -loglevel error -y -f lavfi -i "color=c=$color:s=600x600" -frames:v 1 \
        "$dir/$name.png"
    ffmpeg -nostdin -loglevel error -y -f lavfi \
        -i "aevalsrc=exprs=0.2*sin(2*PI*$freq*t)|0.2*sin(2*PI*$freq*t):s=44100:d=40" \
        -c:a flac "$dir/$name.flac"
    metaflac "$@" --import-picture-from="$dir/$name.png" "$dir/$name.flac"
    rm "$dir/$name.png"
}

track one 330 red --set-tag='TITLE=第一首 One' --set-tag='ARTIST=Solo' \
    --set-tag='ALBUM=Album #雪'
track two 440 blue --set-tag='TITLE=Second Track' --set-tag='ARTIST=Alpha' \
    --set-tag='ARTIST=贝塔' --set-tag='ALBUM=Another Album'
