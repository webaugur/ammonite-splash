#!/bin/sh
# ammonite-splash-import-video: turn an MP4/WebM/GIF/APNG into an ammonite-splash theme directory.
#   ammonite-splash-import-video [options] INPUT OUTPUT_DIR
#     -r FPS      frame rate to sample at (default: keep the source rate)
#     -s WxH      shrink to fit inside WxH (keeps aspect; default: native size)
#     -t SECS     only import the first SECS seconds
#     -b #rrggbb  background colour (default #000000)
#     -f FIT      contain|center|integer|cover (default contain)
#     -m FRAC     max fraction of the screen (0..1], default 1.0
#     -l          loop the animation (default: play once, hold the last frame)
#     -L N        loop back to frame index N (implies -l)
#     -c WAV      copy WAV into the theme as chime.wav
#     -n NAME     theme name (default: OUTPUT_DIR basename)
#     -C TEXT     credits line stored in theme.json
#     -k          keep the loose PNG frames (default: pack them into frames.amsa and delete them)
#     -P OPTS     ammonite-splash pack options (default: "--threshold 16 --quantize 4"; "" = lossless)
set -eu
FPS=""; SIZE=""; SECS=""; BG="#000000"; FIT=contain; FRAC=1.0; LOOP=false; LOOP_START=0; CHIME=""; NAME=""; CREDITS=""; KEEP=false; PACK_OPTS="--threshold 16 --quantize 4"
usage() { sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-2}"; }
while getopts "r:s:t:b:f:m:lL:c:n:C:kP:h" o; do
  case $o in
    r) FPS=$OPTARG;; s) SIZE=$OPTARG;; t) SECS=$OPTARG;; b) BG=$OPTARG;; f) FIT=$OPTARG;; m) FRAC=$OPTARG;;
    l) LOOP=true;; L) LOOP=true; LOOP_START=$OPTARG;; c) CHIME=$OPTARG;; n) NAME=$OPTARG;; C) CREDITS=$OPTARG;; k) KEEP=true;; P) PACK_OPTS=$OPTARG;;
    h) usage 0;; *) usage;;
  esac
done
shift $((OPTIND - 1))
[ $# -eq 2 ] || usage
IN=$1; OUT=$2
[ -r "$IN" ] || { echo "cannot read $IN" >&2; exit 1; }
command -v ffmpeg >/dev/null || { echo "ffmpeg not installed (sudo apt install ffmpeg)" >&2; exit 1; }
[ -n "$NAME" ] || NAME=$(basename "$OUT")
if [ -z "$FPS" ]; then
  FPS=$(ffprobe -v error -select_streams v:0 -show_entries stream=avg_frame_rate -of default=nw=1:nk=1 "$IN" 2>/dev/null || true)
  case $FPS in */0|""|0/*) FPS=30;; */*) FPS=$(awk -v r="$FPS" 'BEGIN{split(r,a,"/"); printf "%g", a[1]/a[2]}');; esac
fi
VF="fps=$FPS"
if [ -n "$SIZE" ]; then VF="$VF,scale=${SIZE%x*}:${SIZE#*x}:force_original_aspect_ratio=decrease:flags=lanczos"; fi
VF="$VF,format=rgba"
mkdir -p "$OUT/frames"
rm -f "$OUT"/frames/*.png
set -- -hide_banner -loglevel error -nostdin -y -i "$IN"
[ -n "$SECS" ] && set -- "$@" -t "$SECS"
ffmpeg "$@" -vf "$VF" -start_number 1 "$OUT/frames/%04d.png"
N=$(ls "$OUT"/frames/*.png | wc -l)
[ "$N" -gt 0 ] || { echo "ffmpeg produced no frames" >&2; exit 1; }
CHIME_JSON=""
if [ -n "$CHIME" ]; then cp "$CHIME" "$OUT/chime.wav"; CHIME_JSON='  "chime": "chime.wav",'; fi
esc() { printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'; }
{
  echo "{"
  echo "  \"name\": \"$(esc "$NAME")\","
  echo "  \"fps\": $FPS,"
  echo "  \"loop\": $LOOP,"
  echo "  \"loop_start\": $LOOP_START,"
  echo "  \"background\": \"$BG\","
  echo "  \"fit\": \"$FIT\","
  echo "  \"max_fraction\": $FRAC,"
  echo "  \"progress_bar\": false,"
  [ -n "$CHIME_JSON" ] && echo "$CHIME_JSON"
  echo "  \"source\": \"$(esc "$(basename "$IN")")\","
  [ -n "$CREDITS" ] && echo "  \"credits\": \"$(esc "$CREDITS")\","
  printf '  "frames": ['
  i=1; sep=""
  while [ "$i" -le "$N" ]; do printf '%s"frames/%04d.png"' "$sep" "$i"; sep=", "; i=$((i + 1)); done
  echo "]"
  echo "}"
} > "$OUT/theme.json"
echo "wrote $OUT: $N frames @ $FPS fps (loop=$LOOP)"
SPLASH=$(command -v ammonite-splash || true)
if [ -n "$SPLASH" ]; then
  # Pack the frames into one sequential file (frames.amsa); the PNGs stay only with -k.
  STRIP=--strip; [ "$KEEP" = true ] && STRIP=""
  # shellcheck disable=SC2086
  "$SPLASH" pack "$OUT" $STRIP $PACK_OPTS
  case $OUT in /*) "$SPLASH" theme-check "$OUT" || true;; *) "$SPLASH" theme-check "$PWD/$OUT" || true;; esac
else
  echo "ammonite-splash not installed: left loose PNG frames (pack later with: ammonite-splash pack $OUT --strip)" >&2
fi
