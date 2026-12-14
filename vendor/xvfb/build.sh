#!/bin/bash
# Maintainer build on x86-64 Linux. Ordinary VTCode builds use the checked-in
# output. Extra arguments apply to the toolchain image build only.
set -euo pipefail
cd "$(dirname "$0")"
recipe="$PWD/build"
image=localhost/vtcode-xvfb:21.1.26
cache=${XDG_CACHE_HOME:-$HOME/.cache}/vtcode-xvfb-src
mkdir -p "$cache"/{downloads,out}
cd "$cache"

while read -r sha file url; do
    if [[ ! -f downloads/$file ]]; then
        tmp=$(mktemp downloads/source.XXXXXXXX)
        curl --fail --location --silent --show-error --retry 3 --proto '=https' \
            "$url" -o "$tmp"
        echo "$sha  $tmp" | sha256sum --check
        mv "$tmp" "downloads/$file"
    fi
    echo "$sha  downloads/$file" | sha256sum --check
done < "$recipe/sources.lock"

podman build "$@" -t "$image" -f "$recipe/Dockerfile" "$recipe"
podman run --rm --network=none \
    -v "$PWD/downloads:/sources:ro" -v "$recipe:/recipe:ro" -v "$PWD/out:/out" \
    "$image" bash /recipe/compile.sh
echo "Built Xvfb in $PWD/out"
