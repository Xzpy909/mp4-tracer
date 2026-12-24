#!/bin/sh
# Makes the test files in this directory from FFmpeg's synthetic sources, and
# for each a list of its packets as FFmpeg reads them: stream, time, decoding
# time, size, position, flags (K for a key frame) and CRC-32. The flag that
# tells to discard a packet is left out: such packets have a negative time.
set -eu
cd "$(dirname "$0")"

make() { # file, then options for the output
    file=$1
    shift
    ffmpeg -v error -y -f lavfi -i testsrc2=size=64x48:rate=10:duration=1 \
        -f lavfi -i sine=frequency=440:sample_rate=16000:duration=1 \
        -c:v libx264 -x264-params keyint=5:min-keyint=5:scenecut=0 -bf 2 \
        -pix_fmt yuv420p -bsf:v filter_units=remove_types=6 \
        -fflags +bitexact -flags:a +bitexact "$@" "$file"
    ffprobe -v error -show_data_hash crc32 -of csv=p=0 -show_entries \
        packet=stream_index,pts,dts,size,pos,flags,data_hash "$file" |
        sed 's/,$//; s/,/ /g; s/ KD_ / K__ /' | sort -s -n -k 1,1 >"$file.packets"
}

make clip.mp4 -c:a aac -b:a 24k -metadata:s:a language=fre
make clip-fragments.mp4 -c:a aac -b:a 24k -movflags frag_keyframe+default_base_moof
make clip-pcm.mov -c:a pcm_s16le -ac 1 -ar 8000 -movflags faststart
