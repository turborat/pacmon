#!/bin/sh
# build pacmon-armhf.AppImage from ./pacmon-armhf (see build.sh)
# lives in armhf-x/; output goes to the project root. unlike
# ../appimage.sh there is no linuxdeploy: the armhf libs are copied
# in manually (full needed closure) and the armhf AppImage runtime
# is packed in at the end.
set -eu

cd "$(dirname "$0")/.." # project root

bin=./pacmon-armhf
[ -x "$bin" ] || { echo "$bin not found; run armhf-x/build.sh first" >&2; exit 1; }

# csvs: ~/.pacmon only (written there by pacmon -init)
if [ -z "${HOME:-}" ]; then
    echo "\$HOME not set; cannot locate ~/.pacmon" >&2
    exit 1
fi
csvdir="$HOME/.pacmon"
if [ ! -f "$csvdir/corps4" ] || [ ! -f "$csvdir/corps6" ] || [ ! -f "$csvdir/locs4" ] || [ ! -f "$csvdir/locs6" ]; then
    echo "corps4/corps6/locs4/locs6 not found in ~/.pacmon; run cargo run -- -init" >&2
    exit 1
fi
echo "csvs from $csvdir"

tools=.tools
mkdir -p "$tools"

# tools: downloaded once, cached in .tools
get_tool() {
    if [ ! -x "$tools/$1" ]; then
        echo "downloading $1"
        wget -q -O "$tools/$1" "$2"
        chmod +x "$tools/$1"
    fi
}
get_tool appimagetool-x86_64.AppImage \
    https://github.com/AppImage/AppImageKit/releases/download/continuous/appimagetool-x86_64.AppImage
# static (musl) runtime from AppImage/type2-runtime: libfuse is statically
# linked, so no system libfuse2 is dlopen()ed. the old AppImageKit runtime
# dlopens the system libfuse.so.2 and breaks on trixie (libfuse2t64's
# 64-bit-time stat ABI mismatch -> FUSE files report size 0 -> execv ENOEXEC)
get_tool runtime-armhf \
    https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-armhf
export APPIMAGE_EXTRACT_AND_RUN=1

# stage appdir on local fs (appimage needs symlinks: apprun, .diricon)
workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT
appdir=$workdir/AppDir
mkdir -p "$appdir/usr/bin" \
    "$appdir/usr/lib" \
    "$appdir/usr/share/applications" \
    "$appdir/usr/share/icons/hicolor/256x256/apps" \
    "$appdir/usr/share/pacmon"
cp "$bin" "$appdir/usr/bin/pacmon"
cp pacmon.png "$appdir/usr/share/icons/hicolor/256x256/apps/pacmon.png"
cp "$csvdir/corps4" "$csvdir/corps6" "$csvdir/locs4" "$csvdir/locs6" "$appdir/usr/share/pacmon/"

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
cp "$appdir/usr/share/applications/pacmon.desktop" "$appdir/pacmon.desktop"
ln -sf usr/share/icons/hicolor/256x256/apps/pacmon.png "$appdir/.DirIcon"

# copy the full armhf needed closure into usr/lib; glibc stays on the system
python3 - "$appdir/usr/bin/pacmon" "$appdir/usr/lib" <<'PYEOF'
import os, shutil, subprocess, sys
binpath, dest = sys.argv[1], sys.argv[2]
skip = {"libc.so.6", "libm.so.6", "libdl.so.2", "libpthread.so.0",
        "ld-linux-armhf.so.3", "ld-linux.so.3"}
dirs = ["/usr/lib/arm-linux-gnueabihf", "/lib/arm-linux-gnueabihf"]
def needed(p):
    out = subprocess.run(["readelf", "-d", p], capture_output=True, text=True).stdout
    return [l.split("[")[1].rstrip("]") for l in out.splitlines() if "NEEDED" in l]
def find(soname):
    for d in dirs:
        p = os.path.join(d, soname)
        if os.path.exists(p):
            return p
    return None
queue, seen = needed(binpath), set()
while queue:
    soname = queue.pop(0)
    if soname in seen or soname in skip:
        continue
    seen.add(soname)
    src = find(soname)
    if src is None:
        print(f"warning: {soname} not found in armhf lib dirs", file=sys.stderr)
        continue
    shutil.copyfile(os.path.realpath(src), os.path.join(dest, soname))
    queue.extend(needed(src))
    print(f"bundled {soname}")
PYEOF

cat > "$appdir/AppRun" <<'EOF'
#!/bin/sh
here=$(dirname "$(readlink -f "$0")")
exec "$here/usr/bin/pacmon" "$@"
EOF
chmod +x "$appdir/AppRun"

out=pacmon-armhf.AppImage
"$tools/appimagetool-x86_64.AppImage" --runtime-file "$tools/runtime-armhf" \
    "$appdir" "$workdir/$out"
cp "$workdir/$out" "$out"
chmod +x "$out"
echo "built $out"
