#!/bin/sh
# build the appimage and upload it as a github release asset
# usage: ./publish_artifact.sh [tag]   (default tag: v0.1.0)
# requires: gh authenticated (gh auth login -h github.com)
set -eu

cd "$(dirname "$0")"

tag=${1:-v0.1.0}
artifact="pacmon-$(uname -m).AppImage"

if ! gh auth status >/dev/null 2>&1; then
    gh config set git_protocol ssh -h github.com
    gh auth login -h github.com
fi

# commit + push any tracked changes (e.g. appimage.sh) so the
# release is built from what's on main
if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
    git add -u
    git commit -m "publish: $tag"
fi
git push origin main

./appimage.sh
[ -f "$artifact" ] || { echo "error: $artifact not built" >&2; exit 1; }

if gh release view "$tag" >/dev/null 2>&1; then
    gh release upload "$tag" "$artifact" --clobber
else
    gh release create "$tag" "$artifact" \
        --title "$tag" --notes "pacmon AppImage ($(uname -m))"
fi
echo "published $artifact to release $tag"
