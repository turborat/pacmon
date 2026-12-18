#!/bin/sh
# build pacmon-<arch>.AppImage: release binary + bundled csvs + libs
# run from the project root
set -eu

arch=$(uname -m)
tools=.tools
mkdir -p "$tools"

# csvs: ~/.pacmon only (written there by pacmon -init)
if [ -z "${HOME:-}" ]; then
    echo "\$HOME not set; cannot locate ~/.pacmon" >&2
    exit 1
fi
csvdir="$HOME/.pacmon"
if [ ! -f "$csvdir/corps4" ] || [ ! -f "$csvdir/corps6" ] || [ ! -f "$csvdir/locs4" ] || [ ! -f "$csvdir/locs6" ]; then
    echo "corps4/corps6/locs4/locs6 not found in ~/.pacmon; run pacmon -init first" >&2
    exit 1
fi
echo "csvs from $csvdir"

cargo build --release
bin=${CARGO_TARGET_DIR:-target}/release/pacmon
[ -f "$bin" ] || bin=target/release/pacmon

# tools: downloaded once, cached in .tools
get_tool() {
    if [ ! -x "$tools/$1" ]; then
        echo "downloading $1"
        curl -L --fail -o "$tools/$1" "$2"
        chmod +x "$tools/$1"
    fi
}
get_tool linuxdeploy-x86_64.AppImage \
    https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20240109-1/linuxdeploy-x86_64.AppImage
get_tool appimagetool-x86_64.AppImage \
    https://github.com/AppImage/AppImageKit/releases/download/continuous/appimagetool-x86_64.AppImage
export APPIMAGE_EXTRACT_AND_RUN=1

# stage appdir on local fs (appimage needs symlinks: apprun, .diricon)
workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT
appdir=$workdir/AppDir
mkdir -p "$appdir/usr/bin" \
    "$appdir/usr/share/applications" \
    "$appdir/usr/share/icons/hicolor/256x256/apps"
cp "$bin" "$appdir/usr/bin/pacmon"
cp pacmon.png "$appdir/usr/share/icons/hicolor/256x256/apps/pacmon.png"
# hicolor icons must be square standard sizes; pacmon.png is a wide screenshot
icon_file="$appdir/usr/share/icons/hicolor/256x256/apps/pacmon.png"
if python3 -c 'import PIL' 2>/dev/null; then
    python3 - "$icon_file" <<'PYEOF'
import sys
from PIL import Image
p = sys.argv[1]
im = Image.open(p).convert("RGBA")
im.thumbnail((256, 256))
canvas = Image.new("RGBA", (256, 256), (0, 0, 0, 0))
canvas.paste(im, ((256 - im.width) // 2, (256 - im.height) // 2), im)
canvas.save(p)
PYEOF
else
    icon_file=""
fi
cp "$appdir/usr/share/icons/hicolor/256x256/apps/pacmon.png" "$appdir/pacmon.png"
cat > "$appdir/usr/share/applications/pacmon.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=pacmon
Comment=stream oriented packet monitor
Exec=pacmon
Icon=pacmon
Terminal=true
Categories=Network;Monitor;
EOF

# libs + apprun via linuxdeploy, then add csvs
icon_opt=""
[ -n "$icon_file" ] && icon_opt="--icon-file $icon_file"
# shellcheck disable=SC2086 # word splitting of $icon_opt is intended
"$tools/linuxdeploy-x86_64.AppImage" --appdir "$appdir" \
    --executable "$appdir/usr/bin/pacmon" \
    --desktop-file "$appdir/usr/share/applications/pacmon.desktop" \
    $icon_opt
mkdir -p "$appdir/usr/share/pacmon"
cp "$csvdir/corps4" "$csvdir/corps6" "$csvdir/locs4" "$csvdir/locs6" "$appdir/usr/share/pacmon/"
ln -sf usr/share/icons/hicolor/256x256/apps/pacmon.png "$appdir/.DirIcon"

out="pacmon-$arch.AppImage"
"$tools/appimagetool-x86_64.AppImage" "$appdir" "$workdir/$out"
cp "$workdir/$out" "$out"
chmod +x "$out"
echo "built $out"
