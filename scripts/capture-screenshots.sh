#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'USAGE'
Usage: scripts/capture-screenshots.sh [OUTPUT_DIR]

Builds luwe-files, runs the deterministic visual scenarios for the current
HEAD under Xvfb + Openbox + Xcompmgr, crops each rendered window and writes a
manifest.tsv with the full commit SHA, scenario, viewport, theme, capability
state, input source, explicit flags and image file name.

Environment:
  SKIP_BUILD=1   use the existing target/debug/luwe-files binary
  OUTPUT_DIR     defaults to target/screenshots

Requirements: xvfb-run, openbox, xcompmgr, xdotool, ImageMagick (magick or
convert), and a clean Git checkout for the full head SHA to identify the
captured implementation.
USAGE
}

if [[ "${1:-}" == "--help" || "${1:-}" == "-h" ]]; then
    usage
    exit 0
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if [[ "${1:-}" != "--inside-xvfb" ]]; then
    OUTPUT_DIR="${1:-$ROOT/target/screenshots}"
    mkdir -p "$OUTPUT_DIR"
    OUTPUT_DIR="$(cd "$OUTPUT_DIR" && pwd)"

    HEAD_SHA="$(git rev-parse HEAD)"
    if [[ -n "$(git status --porcelain)" ]]; then
        echo "warning: working tree is dirty; screenshots are still pinned to $HEAD_SHA" >&2
    fi

    if [[ "${SKIP_BUILD:-0}" != "1" ]]; then
        cargo build --locked
    fi
    BINARY="$ROOT/target/debug/luwe-files"
    if [[ ! -x "$BINARY" ]]; then
        echo "missing binary: $BINARY" >&2
        exit 1
    fi
    for tool in xvfb-run openbox xcompmgr xdotool import; do
        if ! command -v "$tool" >/dev/null 2>&1; then
            echo "missing required tool: $tool" >&2
            exit 1
        fi
    done
    if command -v magick >/dev/null 2>&1; then
        CROP_TOOL="$(command -v magick)"
    elif command -v convert >/dev/null 2>&1; then
        CROP_TOOL="$(command -v convert)"
    else
        echo "missing required tool: magick or convert" >&2
        exit 1
    fi

    SPECS="$OUTPUT_DIR/.specs.tsv"
    MANIFEST="$OUTPUT_DIR/manifest.tsv"
    : >"$SPECS"
    : >"$MANIFEST"
    emit() {
        printf '%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" "$5" >>"$SPECS"
    }

    # Widened page faces at 1120x700.
    emit list-properties 1120 700 light default
    emit grid 1120 700 light default
    emit address-edit 1120 700 light default
    emit network-panel 1120 700 light default
    emit network 1120 700 light default
    emit network-error 1120 700 light default
    emit context-menu 1120 700 light default
    emit drop 1120 700 light default
    emit jobs-cancelled 1120 700 light default
    emit jobs-partial 1120 700 light default
    emit conflict 1120 700 light default
    emit handoff-pending 1120 700 light default
    emit handoff-cancelled 1120 700 light default
    emit handoff-unknown 1120 700 light default
    emit handoff-directory-changed 1120 700 light default
    emit new-folder-error 1120 700 light default
    emit empty-trash 1120 700 light default
    emit empty 1120 700 light default
    emit search-no-match 1120 700 light default

    # Theme and material-recovery faces at 1120x700.
    emit list-properties 1120 700 dark default
    emit list-properties 1120 700 high-contrast default
    emit list-properties 1120 700 light reduced-transparency
    emit list-properties 1120 700 light no-compositing
    emit list-properties 1120 700 light no-blur
    emit list-properties 1120 700 light no-shadow
    emit list-properties 1120 700 light no-outer-rounding
    emit list-properties 1120 700 light material-contrast-insufficient
    emit context-menu 1120 700 high-contrast default
    emit context-menu 1120 700 light reduced-transparency

    # TC-tech-132 explicit capability fixtures. The cap:<label>:<spec> form
    # records the injected surface capability state in the manifest flags.
    emit presentation-fixture 1120 700 light cap:all-available:all=available
    emit presentation-fixture 1120 700 light cap:all-unknown:all=unknown
    emit presentation-fixture 1120 700 dark cap:all-available:all=available
    emit presentation-fixture 1120 700 light cap:titlebar-blur-unavailable:titlebar.blur=unavailable,popup.blur=available,titlebar.material_contrast=available,popup.material_contrast=available,shadow=available,outer_rounding=available
    emit presentation-fixture 1120 700 light cap:popup-blur-unavailable:titlebar.blur=available,popup.blur=unavailable,titlebar.material_contrast=available,popup.material_contrast=available,shadow=available,outer_rounding=available
    emit presentation-fixture 1120 700 light cap:titlebar-contrast-unavailable:titlebar.blur=available,popup.blur=available,titlebar.material_contrast=unavailable,popup.material_contrast=available,shadow=available,outer_rounding=available
    emit presentation-fixture 1120 700 light cap:popup-contrast-unavailable:titlebar.blur=available,popup.blur=available,titlebar.material_contrast=available,popup.material_contrast=unavailable,shadow=available,outer_rounding=available
    emit presentation-fixture 1120 700 light cap:titlebar-blur-unknown:titlebar.blur=unknown,popup.blur=available,titlebar.material_contrast=available,popup.material_contrast=available,shadow=available,outer_rounding=available
    emit presentation-fixture 1120 700 light cap:only-blur-unavailable:blur=unavailable,material_contrast=available,shadow=available,outer_rounding=available
    emit presentation-fixture 1120 700 light cap:only-shadow-unavailable:blur=available,material_contrast=available,shadow=unavailable,outer_rounding=available
    emit presentation-fixture 1120 700 light cap:only-outer-rounding-unavailable:blur=available,material_contrast=available,shadow=available,outer_rounding=unavailable
    emit presentation-fixture 1120 700 light cap:only-material-contrast-unavailable:blur=available,material_contrast=unavailable,shadow=available,outer_rounding=available
    emit presentation-fixture 1120 700 light reduced-transparency
    emit presentation-fixture 1120 700 light no-compositing
    emit presentation-fixture 1120 700 dark-high-contrast default

    # TC-tech-131 isolated primary-button fixture.
    emit primary-button-enabled 360 320 light default
    emit primary-button-disabled 360 320 light default
    emit primary-button-enabled 360 320 dark default
    emit primary-button-disabled 360 320 dark default

    # Narrow single-column faces at 360x620.
    emit narrow 360 620 light default
    emit narrow-properties 360 620 light default
    emit narrow 360 620 dark default
    emit narrow 360 620 high-contrast default
    emit narrow 360 620 light reduced-transparency
    emit network-panel 360 620 light default
    emit network-error 360 620 light default
    emit context-menu 360 620 light default
    emit drop 360 620 light default
    emit jobs-cancelled 360 620 light default
    emit handoff-pending 360 620 light default
    emit new-folder-error 360 620 light default
    emit address-edit 360 620 light default

    xvfb-run -a -s '-screen 0 1400x900x24' \
        bash "$0" --inside-xvfb "$SPECS" "$MANIFEST" "$BINARY" "$OUTPUT_DIR" "$CROP_TOOL" "$HEAD_SHA"
    rm -f "$SPECS" "$OUTPUT_DIR/.raw.png"
    echo "captured $(($(wc -l <"$MANIFEST"))) screenshots at $HEAD_SHA"
    echo "manifest: $MANIFEST"
    exit 0
fi

shift
SPECS="$1"
MANIFEST="$2"
BINARY="$3"
OUTPUT_DIR="$4"
CROP_TOOL="$5"
HEAD_SHA="$6"

openbox --sm-disable >/dev/null 2>&1 &
WM_PID=$!
xcompmgr -c >/dev/null 2>&1 &
COMPOSITOR_PID=$!
cleanup() {
    kill "$COMPOSITOR_PID" "$WM_PID" 2>/dev/null || true
    wait "$COMPOSITOR_PID" "$WM_PID" 2>/dev/null || true
}
trap cleanup EXIT
sleep 0.3
xdotool mousemove 10 10

total="$(wc -l <"$SPECS")"
index=0
while IFS=$'\t' read -r scenario width height theme materials; do
    index=$((index + 1))
    args=()
    case "$theme" in
        light) ;;
        dark) args+=(--theme dark) ;;
        high-contrast) args+=(--high-contrast) ;;
        dark-high-contrast) args+=(--theme dark --high-contrast) ;;
        *)
            echo "unknown theme: $theme" >&2
            exit 1
            ;;
    esac
    source="formal-default"
    case "$materials" in
        default) ;;
        reduced-transparency) args+=(--reduced-transparency); source="cli-flag" ;;
        no-compositing) args+=(--no-compositing); source="cli-flag" ;;
        no-blur) args+=(--no-blur); source="cli-flag" ;;
        no-shadow) args+=(--no-shadow); source="cli-flag" ;;
        no-outer-rounding) args+=(--no-outer-rounding); source="cli-flag" ;;
        material-contrast-insufficient) args+=(--material-contrast-insufficient); source="cli-flag" ;;
        cap:*)
            rest="${materials#cap:}"
            label="${rest%%:*}"
            spec="${rest#*:}"
            args+=(--fixture-capabilities "$spec")
            materials="$label"
            source="fixture-capabilities"
            ;;
        *)
            echo "unknown material fallback: $materials" >&2
            exit 1
            ;;
    esac
    variant="$theme"
    if [[ "$materials" != "default" ]]; then
        variant="$variant-$materials"
    fi
    file="$(printf '%02d-%s-%sx%s-%s.png' "$index" "$scenario" "$width" "$height" "$variant")"
    printf '[%02d/%02d] %s %sx%s %s\n' "$index" "$total" "$scenario" "$width" "$height" "$variant"

    "$BINARY" --demo "$scenario" --width "$width" --height "$height" \
        "${args[@]}" --exit-after-ms 1800 >/dev/null 2>&1 &
    app_pid=$!
    sleep 1.0

    best_window=""
    best_area=0
    for window_id in $(xdotool search --onlyvisible --pid "$app_pid" 2>/dev/null || true); do
        WIDTH=0
        HEIGHT=0
        eval "$(xdotool getwindowgeometry --shell "$window_id" 2>/dev/null || true)"
        area=$((WIDTH * HEIGHT))
        if [[ "$area" -gt "$best_area" ]]; then
            best_area="$area"
            best_window="$window_id"
        fi
    done
    if [[ -z "$best_window" ]]; then
        echo "no visible window for $scenario" >&2
        kill "$app_pid" 2>/dev/null || true
        wait "$app_pid" 2>/dev/null || true
        exit 1
    fi
    eval "$(xdotool getwindowgeometry --shell "$best_window")"
    raw="$OUTPUT_DIR/.raw.png"
    import -window root "$raw"
    "$CROP_TOOL" "$raw" -crop "${WIDTH}x${HEIGHT}+${X}+${Y}" +repage "$OUTPUT_DIR/$file"

    flags="${args[*]:-}"
    printf '%s\t%s\t%sx%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$HEAD_SHA" "$scenario" "$width" "$height" "$theme" "$materials" "$source" "$flags" "$file" >>"$MANIFEST"
    wait "$app_pid" || true
done <"$SPECS"
